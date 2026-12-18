//! 工具注册表与各工具的实现。
//!
//! 对应 Go 版本 `mcp.go` 里的 `newMCPServer` + `handleMCP*`。
//!
//! 结构上的两点取舍：
//! - **工具是否对外可见由策略决定**（[`enabled_tools`]）。被禁用的工具既不出现在
//!   `tools/list` 里，也不能按名字调用——`call` 找不到它时按"未知工具"处理，
//!   而不是"找到了但拒绝"，所以不存在"策略检查被某条代码路径漏掉"的可能。
//! - **所有参数检查都发生在碰网络之前**。非法参数、越界目录、被禁用的功能，
//!   都不应该白白发一次请求才发现。

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use zlib_app::{AppContext, AppError, DeliveryTargets, Session};
use zlib_domain::{DomainCheck, Extension, Language, OrderOption, SearchOptions};

use crate::args::{ArgSpec, Args, input_schema};
use crate::output::{
    clean_error_text, compact_book_details, compact_book_page, compact_books, compact_history_page,
    format_error,
};
use crate::policy::{Policy, confine_to_dir, expand_tilde, resolve_download_dir};

/// `search_books` 的默认每页条数。比命令行的 50 小得多：agent 的上下文很贵，
/// 需要更多时让它翻页或加筛选条件。
pub const DEFAULT_SEARCH_COUNT: i64 = 10;

/// 没有总大小时，每多下载这么多字节汇报一次进度。
const PROGRESS_CHUNK: u64 = 1 << 20;

// ---------------------------------------------------------------------------
// 工具定义
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    SearchBooks,
    GetBook,
    GetRecommendedBooks,
    GetMostPopularBooks,
    GetSavedBooks,
    GetDownloadHistory,
    GetProfile,
    CheckDomains,
    DownloadBook,
    DeleteDownloadHistory,
    ImportToWeRead,
}

/// MCP 的工具注解，帮客户端决定要不要弹确认框。
#[derive(Debug, Clone, Copy)]
struct Hints {
    read_only: bool,
    destructive: bool,
    idempotent: bool,
}

impl Hints {
    /// 只读且可重复调用。
    const READ_ONLY: Hints = Hints {
        read_only: true,
        destructive: false,
        idempotent: true,
    };

    fn write(destructive: bool, idempotent: bool) -> Hints {
        Hints {
            read_only: false,
            destructive,
            idempotent,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: &'static str,
    title: &'static str,
    description: String,
    pub args: Vec<ArgSpec>,
    hints: Hints,
    pub kind: ToolKind,
}

impl ToolDef {
    fn new(
        kind: ToolKind,
        name: &'static str,
        title: &'static str,
        description: impl Into<String>,
        args: Vec<ArgSpec>,
        hints: Hints,
    ) -> Self {
        Self {
            name,
            title,
            description: description.into(),
            args,
            hints,
            kind,
        }
    }

    /// `tools/list` 里这个工具的样子。
    pub fn to_json(&self) -> Value {
        let mut annotations = json!({
            "title": self.title,
            "readOnlyHint": self.hints.read_only,
            "idempotentHint": self.hints.idempotent,
            // 所有工具都会访问外部服务（Z-Library / WeRead / 探测域名）。
            "openWorldHint": true,
        });
        // destructiveHint 只在非只读工具上有意义。
        if !self.hints.read_only {
            annotations["destructiveHint"] = json!(self.hints.destructive);
        }
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": input_schema(&self.args),
            "annotations": annotations,
        })
    }
}

fn list_of<T: Copy>(all: &[T], name: impl Fn(T) -> &'static str) -> String {
    all.iter()
        .map(|item| name(*item))
        .collect::<Vec<_>>()
        .join(", ")
}

fn id_arg() -> ArgSpec {
    ArgSpec::required_str(
        "id",
        "Book reference in id:hash format from search, saved, feed, or history results.",
    )
}

fn page_arg() -> ArgSpec {
    ArgSpec::optional_int(
        "page",
        1,
        i64::MAX,
        "Page number starting at 1 (default 1).",
    )
    .with_default(1)
}

fn search_args() -> Vec<ArgSpec> {
    let orders = OrderOption::ALL
        .iter()
        .map(|o| o.as_query_str().to_string())
        .collect();
    vec![
        ArgSpec::required_str("query", "Search keywords (title, author, ISBN, or topic)."),
        page_arg(),
        ArgSpec::optional_int("count", 1, 50, "Results per page, 1 to 50 (default 10).")
            .with_default(DEFAULT_SEARCH_COUNT),
        ArgSpec::optional_str_list(
            "extensions",
            format!(
                "Filter by file format: {}.",
                list_of(&Extension::ALL, |e| e.as_query_str())
            ),
        ),
        ArgSpec::optional_str_list(
            "languages",
            format!(
                "Filter by language name: {}.",
                list_of(&Language::ALL, |l| l.as_query_str())
            ),
        ),
        ArgSpec::optional_year(
            "from_year",
            "Earliest publication year (4-digit year, 1000-9999; 0 or omitted for no limit).",
        ),
        ArgSpec::optional_year(
            "to_year",
            "Latest publication year (4-digit year, 1000-9999; 0 or omitted for no limit).",
        ),
        ArgSpec::optional_bool("exact", "Match the search query exactly."),
        ArgSpec::optional_str("order", "Sort order (default: best match).").with_choices(orders),
    ]
}

/// 当前策略下对外开放的全部工具。
pub fn enabled_tools(policy: &Policy) -> Vec<ToolDef> {
    let mut tools = vec![
        ToolDef::new(
            ToolKind::SearchBooks,
            "search_books",
            "Search Books",
            "Search Z-Library books by keyword with optional filters for file format, language, year range, \
             exact match, and sort order. Returns books with id in id:hash format.",
            search_args(),
            Hints::READ_ONLY,
        ),
        ToolDef::new(
            ToolKind::GetBook,
            "get_book",
            "Get Book Details",
            "Fetch full metadata and description for a single Z-Library book by its id:hash reference.",
            vec![id_arg()],
            Hints::READ_ONLY,
        ),
        ToolDef::new(
            ToolKind::GetRecommendedBooks,
            "get_recommended_books",
            "Get Recommended Books",
            "List personalized book recommendations for the signed-in Z-Library account.",
            vec![],
            Hints::READ_ONLY,
        ),
        ToolDef::new(
            ToolKind::GetMostPopularBooks,
            "get_most_popular_books",
            "Get Most Popular Books",
            "List the most popular books on Z-Library.",
            vec![],
            Hints::READ_ONLY,
        ),
        ToolDef::new(
            ToolKind::GetSavedBooks,
            "get_saved_books",
            "Get Saved Books",
            "List favorite (saved) books in the signed-in Z-Library account with pagination.",
            vec![page_arg()],
            Hints::READ_ONLY,
        ),
        ToolDef::new(
            ToolKind::GetDownloadHistory,
            "get_download_history",
            "Get Download History",
            "List the signed-in user's Z-Library download history with pagination and optional format filter.",
            vec![
                page_arg(),
                ArgSpec::optional_str("format", "Optional file format filter, e.g. epub or pdf."),
            ],
            Hints::READ_ONLY,
        ),
        ToolDef::new(
            ToolKind::GetProfile,
            "get_profile",
            "Get Account Profile and Quota",
            "Get the signed-in Z-Library account profile and daily download quota.",
            vec![],
            Hints::READ_ONLY,
        ),
        ToolDef::new(
            ToolKind::CheckDomains,
            "check_domains",
            "Check Available Domains",
            // 刻意不接受 proxy 参数：被提示注入的 agent 不应该能让探测流量走它指定的代理。
            // 用户自己设置的 ZLIB_PROXY 仍然生效。
            "Probe known Z-Library domains to find healthy, reachable mirrors without logging in or changing \
             settings. Uses ZLIB_PROXY when set.",
            vec![],
            Hints::READ_ONLY,
        ),
    ];

    if policy.download_enabled() {
        let weread = policy.weread_enabled();
        let description = if weread {
            "Download a Z-Library book by its id:hash reference to a local directory, and optionally import it \
             into WeRead. Overwrites an existing file with the same name."
        } else {
            "Download a Z-Library book by its id:hash reference to a local directory. \
             Overwrites an existing file with the same name."
        };
        tools.push(ToolDef::new(
            ToolKind::DownloadBook,
            "download_book",
            "Download Book",
            description,
            vec![
                id_arg(),
                ArgSpec::optional_str(
                    "dir",
                    "Destination directory (supports leading ~). Defaults to the configured download directory \
                     (ZLIB_DOWNLOAD_DIR) or the current directory.",
                ),
                ArgSpec::optional_bool(
                    "send_to_weread",
                    "Import the downloaded file into the user's WeRead shelf after saving. \
                     Counts toward WeRead's import limits.",
                )
                .hidden_unless(weread),
            ],
            // 下载完成时会 rename 覆盖同名文件，所以是破坏性的；重复调用不等价（会再下一次、再扣额度）。
            Hints::write(true, false),
        ));
    }

    if policy.history_delete_enabled() {
        tools.push(ToolDef::new(
            ToolKind::DeleteDownloadHistory,
            "delete_download_history",
            "Delete Download History Entry",
            "Remove a book entry from the user's remote Z-Library download history by ID or id:hash. \
             Local files are kept.",
            vec![ArgSpec::required_str("id", "Book ID or composite id:hash reference to delete from remote download history.")],
            Hints::write(true, true),
        ));
    }

    if policy.weread_enabled() {
        tools.push(ToolDef::new(
            ToolKind::ImportToWeRead,
            "import_to_weread",
            "Import File to WeRead",
            "Upload a local ebook (EPUB, PDF, MOBI, AZW3 or TXT, up to 20 MiB for TXT, 300 MiB for other formats) \
             to the user's WeRead shelf. Requires a WeRead login made with `zlib weread login`. Each call counts \
             toward WeRead's import limits, so never retry after an error that says the import is unconfirmed.",
            vec![ArgSpec::required_str("file_path", "Local path to an EPUB, PDF, MOBI, AZW3 or TXT file to import (supports leading ~).")],
            Hints::write(false, false),
        ));
    }

    tools
}

// ---------------------------------------------------------------------------
// 调用上下文与结果
// ---------------------------------------------------------------------------

/// 已序列化的 JSON-RPC 消息（一条一行）的发送端；由唯一的写出任务写到 stdout。
pub type Outbox = UnboundedSender<String>;

/// 向客户端汇报进度（`notifications/progress`）。只有客户端在请求里带了
/// `progressToken` 才会有，没带就不发——客户端没要，发了也是噪音。
#[derive(Clone)]
pub struct ProgressReporter {
    token: Value,
    out: Outbox,
}

impl ProgressReporter {
    pub fn new(token: Value, out: Outbox) -> Self {
        Self { token, out }
    }

    fn notify(&self, progress: u64, total: Option<u64>, message: String) {
        let mut params =
            json!({ "progressToken": self.token, "progress": progress, "message": message });
        if let Some(total) = total {
            params["total"] = json!(total);
        }
        let note =
            json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": params });
        // 发送失败只可能是写出任务已经退出（客户端走了），没有必要为它报错。
        let _ = self.out.send(note.to_string());
    }
}

pub struct ToolContext {
    pub policy: Arc<Policy>,
    pub progress: Option<ProgressReporter>,
    /// 应用上下文：配置目录、环境、家目录都从它来。工具通过它使用各个服务，
    /// 而不是通过任何全局的"默认上下文"。
    pub app: AppContext,
}

/// 工具成功执行的结果。`is_error` 为真表示"主体成功了但某个后续步骤失败"
/// （下载成功、WeRead 导入失败）：结果照样返回，让 agent 看到文件已经落盘。
#[derive(Debug)]
pub struct ToolOutput {
    pub value: Value,
    pub is_error: bool,
}

impl ToolOutput {
    fn ok(value: Value) -> Self {
        Self {
            value,
            is_error: false,
        }
    }
}

type ToolResult = Result<ToolOutput, String>;

/// 把任何能转成 [`AppError`] 的错误写成给 agent 看的文字。
fn fail<E: Into<AppError>>(err: E) -> String {
    format_error(&err.into())
}

async fn load_session(ctx: &ToolContext) -> Result<Session, String> {
    // 每次调用都重新读会话：用户可能刚在终端里登录或登出，不能用进程启动时的旧状态。
    ctx.app
        .login()
        .load_session()
        .await
        .map_err(|e| format_error(&e))
}

/// 执行一个工具。参数必须已经按 `tool.args` 校验过。
pub async fn run(tool: &ToolDef, ctx: &ToolContext, args: &Args) -> ToolResult {
    match tool.kind {
        ToolKind::SearchBooks => search_books(ctx, args).await,
        ToolKind::GetBook => get_book(ctx, args).await,
        ToolKind::GetRecommendedBooks => get_recommended_books(ctx).await,
        ToolKind::GetMostPopularBooks => get_most_popular_books(ctx).await,
        ToolKind::GetSavedBooks => get_saved_books(ctx, args).await,
        ToolKind::GetDownloadHistory => get_download_history(ctx, args).await,
        ToolKind::GetProfile => get_profile(ctx).await,
        ToolKind::CheckDomains => check_domains(ctx).await,
        ToolKind::DownloadBook => download_book(ctx, args).await,
        ToolKind::DeleteDownloadHistory => delete_download_history(ctx, args).await,
        ToolKind::ImportToWeRead => import_to_weread(ctx, args).await,
    }
}

// ---------------------------------------------------------------------------
// 只读工具
// ---------------------------------------------------------------------------

fn to_u32(value: i64, name: &str) -> Result<u32, String> {
    u32::try_from(value).map_err(|_| format!("invalid argument {name:?}: too large"))
}

/// `0` 表示"不设置"（与 Go 版本一致），其余已由参数校验保证是四位年份。
fn year_arg(args: &Args, name: &str) -> Result<Option<u32>, String> {
    match args.int(name).filter(|y| *y != 0) {
        Some(y) => Ok(Some(to_u32(y, name)?)),
        None => Ok(None),
    }
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// 把搜索参数解析成领域类型。没有任何筛选条件时返回 `None`（不向服务端发筛选参数）。
/// 取值不合法时错误里列出所有合法取值，agent 一次就能改对。
fn search_options(args: &Args) -> Result<Option<SearchOptions>, String> {
    let mut opts = SearchOptions {
        exact: args.bool("exact"),
        from_year: year_arg(args, "from_year")?,
        to_year: year_arg(args, "to_year")?,
        ..Default::default()
    };
    opts.validate()?;

    for raw in args
        .str_list("extensions")
        .iter()
        .filter(|r| !r.trim().is_empty())
    {
        match Extension::parse(raw) {
            Some(ext) => push_unique(&mut opts.extensions, ext),
            None => {
                return Err(format!(
                    "unknown format {raw:?}; valid formats: {}",
                    list_of(&Extension::ALL, |e| e.as_query_str())
                ));
            }
        }
    }
    for raw in args
        .str_list("languages")
        .iter()
        .filter(|r| !r.trim().is_empty())
    {
        match Language::parse(raw) {
            Some(lang) => push_unique(&mut opts.languages, lang),
            None => {
                return Err(format!(
                    "unknown language {raw:?}; valid languages: {}",
                    list_of(&Language::ALL, |l| l.as_query_str())
                ));
            }
        }
    }
    if let Some(raw) = args.str("order") {
        match OrderOption::parse(raw) {
            Some(order) => opts.order = Some(order),
            None => {
                return Err(format!(
                    "unknown order {raw:?}; valid orders: {} (also: newest, recent)",
                    list_of(&OrderOption::ALL, |o| o.as_query_str())
                ));
            }
        }
    }
    Ok((!opts.is_empty()).then_some(opts))
}

async fn search_books(ctx: &ToolContext, args: &Args) -> ToolResult {
    let query = args.required_str("query");
    let opts = search_options(args)?;
    let page = to_u32(args.int("page").unwrap_or(1), "page")?;
    let count = to_u32(args.int("count").unwrap_or(DEFAULT_SEARCH_COUNT), "count")?;

    let session = load_session(ctx).await?;
    let result = session
        .search(query, page, count, opts.as_ref())
        .await
        .map_err(fail)?;
    Ok(ToolOutput::ok(compact_book_page(&result)))
}

async fn get_book(ctx: &ToolContext, args: &Args) -> ToolResult {
    let session = load_session(ctx).await?;
    let book = session
        .fetch_book(args.required_str("id"))
        .await
        .map_err(fail)?;
    Ok(ToolOutput::ok(compact_book_details(&book)))
}

async fn get_recommended_books(ctx: &ToolContext) -> ToolResult {
    let session = load_session(ctx).await?;
    let books = session.recommended_books().await.map_err(fail)?;
    Ok(ToolOutput::ok(compact_books(&books)))
}

async fn get_most_popular_books(ctx: &ToolContext) -> ToolResult {
    let session = load_session(ctx).await?;
    let books = session.most_popular_books().await.map_err(fail)?;
    Ok(ToolOutput::ok(compact_books(&books)))
}

async fn get_saved_books(ctx: &ToolContext, args: &Args) -> ToolResult {
    let page = to_u32(args.int("page").unwrap_or(1), "page")?;
    let session = load_session(ctx).await?;
    let result = session.saved_books(page).await.map_err(fail)?;
    Ok(ToolOutput::ok(compact_book_page(&result)))
}

async fn get_download_history(ctx: &ToolContext, args: &Args) -> ToolResult {
    let page = to_u32(args.int("page").unwrap_or(1), "page")?;
    let session = load_session(ctx).await?;
    let result = session.download_history(page).await.map_err(fail)?;
    compact_history_page(&result, args.str("format")).map(ToolOutput::ok)
}

async fn get_profile(ctx: &ToolContext) -> ToolResult {
    let session = load_session(ctx).await?;
    let profile = session.profile().await.map_err(fail)?;
    // `UserProfile` 刻意不含任何认证凭据字段，可以整体返回。
    serde_json::to_value(&profile)
        .map(ToolOutput::ok)
        .map_err(|e| e.to_string())
}

/// 没有任何可用域名时的报错：附上每个域名失败的原因，agent 才知道是网络问题还是被拦截。
fn no_domain_message(checks: &[DomainCheck]) -> String {
    let mut message = String::from("no working domain found");
    for check in checks {
        let detail = clean_error_text(&check.detail);
        let reason = if detail.is_empty() {
            format!("{:?}", check.status)
        } else {
            format!("{:?}: {detail}", check.status)
        };
        message.push_str(&format!(
            "\n  {}  {reason}",
            clean_error_text(&check.domain)
        ));
    }
    message
        .push_str("\nCheck the network, or ask the user to set ZLIB_PROXY if a proxy is needed.");
    message
}

async fn check_domains(ctx: &ToolContext) -> ToolResult {
    let checks = ctx
        .app
        .domains()
        .probe_all(ctx.app.domains().known_domains(), true)
        .await;
    // 只列出确认可用的：拿到了 Z-Library 自己的应答，而不是"某个返回 200 的主机"。
    let usable: Vec<&DomainCheck> = checks.iter().filter(|c| c.is_usable()).collect();
    if usable.is_empty() {
        return Err(no_domain_message(&checks));
    }
    let domains = serde_json::to_value(&usable).map_err(|e| e.to_string())?;
    Ok(ToolOutput::ok(
        json!({ "current_domain": ctx.app.domains().current_domain(), "domains": domains }),
    ))
}

// ---------------------------------------------------------------------------
// 写入类工具
// ---------------------------------------------------------------------------

/// 下载进度的节流。纯状态机，不碰 IO，方便单独测试。
///
/// 有总大小时每 10% 汇报一次（避免几百 MB 的下载刷出成千上万条通知）；
/// 没有总大小时每多 1 MiB 汇报一次。
#[derive(Default)]
struct ProgressThrottle {
    last: Option<u64>,
}

impl ProgressThrottle {
    /// 这次更新要不要汇报；要的话返回进度文字。
    fn step(&mut self, written: u64, total: Option<u64>) -> Option<String> {
        match total.filter(|t| *t > 0) {
            Some(total) => {
                let percent = (written.saturating_mul(100) / total / 10 * 10).min(100);
                if self.last.is_some_and(|last| percent <= last) {
                    return None;
                }
                self.last = Some(percent);
                Some(format!("Downloading ({percent}%)"))
            }
            None => {
                if self
                    .last
                    .is_some_and(|last| written.saturating_sub(last) < PROGRESS_CHUNK)
                {
                    return None;
                }
                self.last = Some(written);
                Some("Downloading".to_string())
            }
        }
    }
}

fn absolute_text(path: &std::path::Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

/// 把 `file_path` 展开 `~`，并在设置了 `--allowed-dir` 时限制在其中。
fn resolve_input_file(ctx: &ToolContext, raw: &str) -> Result<PathBuf, String> {
    let expanded = expand_tilde(ctx.app.home_dir(), raw)?;
    match ctx.policy.allowed_dir.as_deref() {
        Some(root) => confine_to_dir(root, &expanded),
        None => Ok(expanded),
    }
}

async fn download_book(ctx: &ToolContext, args: &Args) -> ToolResult {
    let id = args.required_str("id");
    let send_to_weread = args.bool("send_to_weread");
    // 这个参数被策略关掉时不在 Schema 里，但调用方硬传的话要得到一句明确的话。
    if send_to_weread && !ctx.policy.weread_enabled() {
        return Err("WeRead import is disabled for this MCP server".to_string());
    }

    // 先解析并检查目录，再碰网络：被拒绝的目录不该白白发一次请求。
    // 目录本身由下载在确认书存在之后才创建，写错的 ID 不会留下空目录。
    let configured = ctx.app.settings().download_dir();
    let dir = resolve_download_dir(
        ctx.app.home_dir(),
        args.str("dir"),
        configured.as_deref(),
        ctx.policy.allowed_dir.as_deref(),
    )?;

    let session = load_session(ctx).await?;

    let mut throttle = ProgressThrottle::default();
    let reporter = ctx.progress.clone();
    let on_progress = move |written: u64, total: Option<u64>| {
        if let Some(reporter) = &reporter
            && let Some(message) = throttle.step(written, total)
        {
            reporter.notify(written, total, message);
        }
    };

    // Kindle 投递还没有迁移，所以这里不提供，也不在 Schema 里声明。
    let targets = DeliveryTargets {
        kindle: false,
        weread: send_to_weread,
    };
    let outcome = ctx
        .app
        .downloads()
        .download_and_deliver(&session, id, &dir, targets, on_progress)
        .await
        .map_err(|e| format_error(&e))?;

    let mut result = json!({
        "id": id,
        "name": outcome.book_name,
        "path": absolute_text(&outcome.file_path),
        "size": outcome.size_bytes,
    });
    let mut is_error = false;
    for delivery in &outcome.deliveries {
        if delivery.target != "weread" {
            continue;
        }
        let mut weread = json!({ "imported": delivery.sent });
        if let Some(detail) = &delivery.detail {
            weread["detail"] = json!(clean_error_text(detail));
        }
        if let Some(error) = &delivery.error {
            weread["error"] = json!(clean_error_text(error));
            // 文件已经落盘，只是导入失败：照样返回结果，但标成错误，让 agent 知道要告诉用户。
            is_error = true;
        }
        result["weread"] = weread;
    }
    Ok(ToolOutput {
        value: result,
        is_error,
    })
}

async fn delete_download_history(ctx: &ToolContext, args: &Args) -> ToolResult {
    let id = args.required_str("id");
    let session = load_session(ctx).await?;
    session.delete_download_history(id).await.map_err(fail)?;
    Ok(ToolOutput::ok(json!({ "success": true, "id": id })))
}

async fn import_to_weread(ctx: &ToolContext, args: &Args) -> ToolResult {
    let path = resolve_input_file(ctx, args.required_str("file_path"))?;
    // 导入进度这里不转发：WeRead 的阶段（准备 / 上传 / 处理）和字节进度
    // 与下载的 progressToken 语义不同，需要时再单独设计。
    let result = ctx
        .app
        .weread()
        .import_book(&path, |_progress| {})
        .await
        .map_err(|e| format_error(&e))?;
    Ok(ToolOutput::ok(json!({
        "path": absolute_text(&path),
        "name": result.name,
        "book_id": result.book_id,
        "already_existed": result.already_existed,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::validate;

    fn names(policy: &Policy) -> Vec<&'static str> {
        enabled_tools(policy).iter().map(|t| t.name).collect()
    }

    fn tool(policy: &Policy, name: &str) -> ToolDef {
        enabled_tools(policy)
            .into_iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
    }

    /// 一个与真实 ~/.config 完全隔离的应用上下文。临时目录故意泄漏（`forget`）：
    /// 工具上下文会被传来传去，不值得为测试给它再加一个生命周期。
    fn scratch_app() -> AppContext {
        let dir = tempfile::tempdir().unwrap();
        let app = AppContext::for_tests(dir.path());
        std::mem::forget(dir);
        app
    }

    fn ctx(policy: Policy) -> ToolContext {
        ToolContext {
            policy: Arc::new(policy),
            progress: None,
            app: scratch_app(),
        }
    }

    #[test]
    fn default_policy_exposes_every_tool_the_rust_version_can_back() {
        assert_eq!(
            names(&Policy::default()),
            [
                "search_books",
                "get_book",
                "get_recommended_books",
                "get_most_popular_books",
                "get_saved_books",
                "get_download_history",
                "get_profile",
                "check_domains",
                "download_book",
                "delete_download_history",
                "import_to_weread",
            ]
        );
    }

    #[test]
    fn read_only_hides_every_tool_that_writes_anything() {
        let tools = names(&Policy {
            read_only: true,
            ..Policy::default()
        });
        assert_eq!(tools.len(), 8);
        for writer in [
            "download_book",
            "delete_download_history",
            "import_to_weread",
        ] {
            assert!(
                !tools.contains(&writer),
                "{writer} must not be listed in read-only mode"
            );
        }
    }

    #[test]
    fn individual_switches_hide_only_their_own_tool() {
        let no_dl = names(&Policy {
            disable_download: true,
            ..Policy::default()
        });
        assert!(!no_dl.contains(&"download_book"));
        assert!(no_dl.contains(&"delete_download_history") && no_dl.contains(&"import_to_weread"));

        let no_del = names(&Policy {
            disable_history_delete: true,
            ..Policy::default()
        });
        assert!(!no_del.contains(&"delete_download_history") && no_del.contains(&"download_book"));

        let no_wr = names(&Policy {
            disable_weread: true,
            ..Policy::default()
        });
        assert!(!no_wr.contains(&"import_to_weread") && no_wr.contains(&"download_book"));
    }

    #[test]
    fn disabling_weread_also_removes_it_from_the_download_tool() {
        let open = tool(&Policy::default(), "download_book").to_json();
        assert!(
            open["inputSchema"]["properties"]
                .get("send_to_weread")
                .is_some()
        );
        assert!(open["description"].as_str().unwrap().contains("WeRead"));

        let closed = tool(
            &Policy {
                disable_weread: true,
                ..Policy::default()
            },
            "download_book",
        )
        .to_json();
        assert!(
            closed["inputSchema"]["properties"]
                .get("send_to_weread")
                .is_none()
        );
        // 描述也不能再提 WeRead，否则 agent 会去找一个不存在的选项。
        assert!(!closed["description"].as_str().unwrap().contains("WeRead"));
    }

    #[test]
    fn read_only_tools_are_annotated_as_such_and_writers_declare_their_risk() {
        let search = tool(&Policy::default(), "search_books").to_json();
        assert_eq!(search["annotations"]["readOnlyHint"], true);
        assert_eq!(search["annotations"]["idempotentHint"], true);
        assert!(search["annotations"].get("destructiveHint").is_none());

        // 下载会覆盖同名文件，必须声明为破坏性、且不是幂等的。
        let download = tool(&Policy::default(), "download_book").to_json();
        assert_eq!(download["annotations"]["readOnlyHint"], false);
        assert_eq!(download["annotations"]["destructiveHint"], true);
        assert_eq!(download["annotations"]["idempotentHint"], false);

        // WeRead 导入不破坏本地东西，但每次都消耗额度，所以不是幂等的。
        let import = tool(&Policy::default(), "import_to_weread").to_json();
        assert_eq!(import["annotations"]["destructiveHint"], false);
        assert_eq!(import["annotations"]["idempotentHint"], false);
    }

    #[test]
    fn every_tool_has_a_complete_listing_entry() {
        for t in enabled_tools(&Policy::default()) {
            let j = t.to_json();
            assert_eq!(j["name"], t.name);
            assert!(!j["title"].as_str().unwrap().is_empty(), "{}", t.name);
            assert!(!j["description"].as_str().unwrap().is_empty(), "{}", t.name);
            assert_eq!(j["inputSchema"]["type"], "object", "{}", t.name);
            assert!(j["inputSchema"]["properties"].is_object(), "{}", t.name);
        }
    }

    #[test]
    fn search_schema_advertises_the_real_formats_orders_and_limits() {
        let schema = tool(&Policy::default(), "search_books").to_json()["inputSchema"].clone();
        let props = &schema["properties"];
        assert_eq!(schema["required"], json!(["query"]));
        assert_eq!(props["count"]["maximum"], 50);
        assert_eq!(props["count"]["default"], DEFAULT_SEARCH_COUNT);
        // 排序可选值直接来自领域类型，新增选项不用回来改这里。
        let orders: Vec<&str> = props["order"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(orders.contains(&"popular") && orders.contains(&"bestmatch"));
        assert!(
            props["extensions"]["description"]
                .as_str()
                .unwrap()
                .contains("epub")
        );
    }

    // ---- 搜索参数解析 ----

    fn parsed(v: Value) -> Args {
        validate(&search_args(), Some(v)).expect("args should validate")
    }

    #[test]
    fn no_filters_means_no_search_options_so_no_params_are_sent() {
        assert!(
            search_options(&parsed(json!({ "query": "dune" })))
                .unwrap()
                .is_none()
        );
        // 0 年份、空数组都等同于没给。
        let none = parsed(json!({ "query": "x", "from_year": 0, "to_year": 0, "extensions": [] }));
        assert!(search_options(&none).unwrap().is_none());
    }

    #[test]
    fn filters_are_parsed_case_insensitively_and_deduplicated_in_order() {
        let args = parsed(json!({
            "query": "x", "extensions": ["EPUB", ".pdf", "epub"], "languages": ["Chinese", "english", "CHINESE"],
            "from_year": 1990, "to_year": 2020, "exact": true, "order": "year"
        }));
        let opts = search_options(&args).unwrap().unwrap();
        assert_eq!(opts.extensions.len(), 2);
        assert_eq!(
            opts.extensions[0].as_query_str(),
            "EPUB".to_ascii_lowercase()
        );
        assert_eq!(opts.languages.len(), 2);
        assert_eq!((opts.from_year, opts.to_year), (Some(1990), Some(2020)));
        assert!(opts.exact);
        assert!(opts.order.is_some());
    }

    #[test]
    fn unknown_filter_values_list_every_valid_choice() {
        let err =
            search_options(&parsed(json!({ "query": "x", "extensions": ["epbu"] }))).unwrap_err();
        assert!(
            err.contains(r#"unknown format "epbu""#) && err.contains("epub"),
            "{err}"
        );

        let err =
            search_options(&parsed(json!({ "query": "x", "languages": ["klingon"] }))).unwrap_err();
        assert!(
            err.contains("unknown language") && err.contains("english"),
            "{err}"
        );

        let err =
            search_options(&parsed(json!({ "query": "x", "order": "sideways" }))).unwrap_err();
        assert!(
            err.contains("unknown order") && err.contains("popular"),
            "{err}"
        );
    }

    #[test]
    fn a_backwards_year_range_is_rejected_before_any_request() {
        let err = search_options(&parsed(
            json!({ "query": "x", "from_year": 2020, "to_year": 1990 }),
        ))
        .unwrap_err();
        assert!(err.contains("invalid year range"), "{err}");
    }

    // ---- 进度节流 ----

    #[test]
    fn progress_with_a_known_total_reports_once_per_ten_percent() {
        let mut t = ProgressThrottle::default();
        let total = Some(1000);
        assert_eq!(t.step(0, total).as_deref(), Some("Downloading (0%)"));
        // 同一个 10% 档位内不重复汇报。
        assert_eq!(t.step(50, total), None);
        assert_eq!(t.step(99, total), None);
        assert_eq!(t.step(100, total).as_deref(), Some("Downloading (10%)"));
        assert_eq!(t.step(199, total), None);
        // 一次跨过多个档位只汇报一次，且取当前档位。
        assert_eq!(t.step(550, total).as_deref(), Some("Downloading (50%)"));
        assert_eq!(t.step(1000, total).as_deref(), Some("Downloading (100%)"));
        assert_eq!(t.step(1000, total), None);
    }

    #[test]
    fn progress_without_a_total_reports_every_mebibyte() {
        let mut t = ProgressThrottle::default();
        assert_eq!(t.step(10, None).as_deref(), Some("Downloading"));
        assert_eq!(t.step(10 + PROGRESS_CHUNK - 1, None), None);
        assert_eq!(
            t.step(10 + PROGRESS_CHUNK, None).as_deref(),
            Some("Downloading")
        );
        assert_eq!(t.step(10 + PROGRESS_CHUNK + 5, None), None);
    }

    #[test]
    fn a_zero_total_is_treated_as_unknown_instead_of_dividing_by_zero() {
        let mut t = ProgressThrottle::default();
        assert_eq!(t.step(100, Some(0)).as_deref(), Some("Downloading"));
    }

    #[test]
    fn progress_never_exceeds_one_hundred_percent() {
        let mut t = ProgressThrottle::default();
        // 服务端 Content-Length 偏小、实际收到更多时，不能报出 120%。
        assert_eq!(
            t.step(1200, Some(1000)).as_deref(),
            Some("Downloading (100%)")
        );
    }

    #[test]
    fn progress_notifications_echo_the_clients_token_and_carry_the_byte_counts() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        // 令牌可以是字符串也可以是数字，必须原样带回，客户端靠它对应是哪个请求的进度。
        let reporter = ProgressReporter::new(json!("tok-1"), tx);
        reporter.notify(512, Some(1024), "Downloading (50%)".into());
        reporter.notify(2048, None, "Downloading".into());

        let first: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(first["jsonrpc"], "2.0");
        assert_eq!(first["method"], "notifications/progress");
        // 通知没有 id：有 id 就成了请求，客户端会以为要回复。
        assert!(first.get("id").is_none());
        assert_eq!(first["params"]["progressToken"], "tok-1");
        assert_eq!(first["params"]["progress"], 512);
        assert_eq!(first["params"]["total"], 1024);
        assert_eq!(first["params"]["message"], "Downloading (50%)");

        // 服务端没给 Content-Length 时不能编一个 total。
        let second: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert!(second["params"].get("total").is_none());
    }

    // ---- 在碰网络之前就该失败的路径（这些测试不需要网络和登录态）----

    #[tokio::test]
    async fn download_rejects_a_directory_outside_the_allowed_dir_before_any_request() {
        let allowed = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let policy = Policy {
            allowed_dir: Some(std::fs::canonicalize(allowed.path()).unwrap()),
            ..Policy::default()
        };
        let t = tool(&policy, "download_book");
        let args = validate(
            &t.args,
            Some(json!({ "id": "1:abc", "dir": outside.path().to_str().unwrap() })),
        )
        .unwrap();

        let err = run(&t, &ctx(policy), &args).await.unwrap_err();
        assert!(err.contains("outside the allowed directory"), "{err}");
        // 目录被拒绝时不能留下任何痕迹。
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn download_refuses_weread_when_the_server_disabled_it_even_if_the_agent_insists() {
        let policy = Policy {
            disable_weread: true,
            ..Policy::default()
        };
        let t = tool(&policy, "download_book");
        // 参数在 Schema 里不可见，但被接受：这样得到的是明确的"已禁用"，而不是"未知参数"。
        let args = validate(
            &t.args,
            Some(json!({ "id": "1:abc", "send_to_weread": true })),
        )
        .unwrap();
        let err = run(&t, &ctx(policy), &args).await.unwrap_err();
        assert_eq!(err, "WeRead import is disabled for this MCP server");
    }

    #[tokio::test]
    async fn weread_import_rejects_a_file_outside_the_allowed_dir() {
        let allowed = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let file = outside.path().join("book.epub");
        std::fs::write(&file, b"not really an epub").unwrap();

        let policy = Policy {
            allowed_dir: Some(std::fs::canonicalize(allowed.path()).unwrap()),
            ..Policy::default()
        };
        let t = tool(&policy, "import_to_weread");
        let args = validate(
            &t.args,
            Some(json!({ "file_path": file.to_str().unwrap() })),
        )
        .unwrap();
        let err = run(&t, &ctx(policy), &args).await.unwrap_err();
        assert!(err.contains("outside the allowed directory"), "{err}");
    }

    #[test]
    fn no_domain_message_lists_each_failure_and_hints_at_the_proxy() {
        let check = DomainCheck {
            domain: "https://z-lib.example".into(),
            status: zlib_domain::DomainStatus::NetworkError,
            http_status: None,
            final_url: String::new(),
            detail: "connection refused at https://z-lib.example/eapi/x?k=SECRET".into(),
            zlib_eapi: false,
        };
        let text = no_domain_message(&[check]);
        assert!(text.starts_with("no working domain found"), "{text}");
        assert!(text.contains("NetworkError"), "{text}");
        assert!(text.contains("ZLIB_PROXY"), "{text}");
        // 详情里的 URL 也要缩成 origin。
        assert!(!text.contains("SECRET"), "{text}");
    }

    // ---- 工具只使用传进来的应用上下文 ---------------------------------------------
    //
    // 工具只能通过 `ToolContext` 里的 `AppContext` 使用配置：没有任何全局入口可以绕过它，
    // 所以下面这些测试是确定的，不会读到开发机上真实的会话。

    #[tokio::test]
    async fn read_tools_ask_for_a_login_when_the_given_context_has_no_session() {
        // 以前这条路径读的是开发机上真实的会话，本机登录过结果就不一样。
        // 现在读的是传进来的上下文：一份全新的临时配置里没有会话，结果是确定的。
        let policy = Policy::default();
        let t = tool(&policy, "get_profile");
        let args = validate(&t.args, Some(json!({}))).unwrap();
        let err = run(&t, &ctx(policy), &args).await.unwrap_err();
        assert!(err.contains("not logged in"), "{err}");
    }

    #[test]
    fn a_tilde_in_a_file_path_expands_to_the_context_home_not_the_real_one() {
        let c = ctx(Policy::default());
        let home = c
            .app
            .home_dir()
            .expect("test contexts have a home")
            .to_path_buf();
        assert_eq!(
            resolve_input_file(&c, "~/books/a.epub").unwrap(),
            home.join("books").join("a.epub")
        );
    }
}
