//! Z-Library EAPI 客户端。
//!
//! 对应 Go 版本 `internal/zlib/client.go` + `download.go`。协议细节
//! （信封解析、ISBN 推导、认证 header）都在 `eapi.rs`；这里只负责客户端
//! 状态管理、HTTP 传输配置、以及把 `eapi.rs` 的函数组合成公开 API。
//!
//! 关键设计差异（对应前面讨论的架构修正点）：
//! - Cookie 存取用 `tokio::sync::RwLock` 包裹，访问路径在编译期就只能通过
//!   锁获取；不需要像 Go 版本那样专门写一条 `internal/guard` 测试去巡检
//!   "是否所有访问都加了锁"。
//! - 重定向策略通过 `reqwest::redirect::Policy::custom` 显式声明。
//! - 所有 I/O 都是 `async`，基于 tokio。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{Client as HttpClient, Method, redirect::Policy};
use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

use zlib_domain::{
    AllowedDomain, Book, BookRef, DomainError, DownloadHistoryResult, SearchOptions, SearchResult,
    TrustedMirrors, UserProfile, parse_allowed_domain, parse_numeric_book_id,
};

use crate::eapi::{
    self, EAPI_LOGIN_PATH, EAPI_SEARCH_PATH, EapiRequest, parse_book_feed_response,
    parse_book_response, parse_delete_response, parse_history_response, parse_login_response,
    parse_profile_response, parse_saved_books_response, parse_search_response,
};
use crate::errors::{ClientError, Result};

pub(crate) const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_REDIRECTS: usize = 10;

// 对应 Go 版本 `eapi_feed.go` 里的两个常量：推荐书单与最受欢迎书单共享
// 同一个响应解析逻辑（parse_book_feed_response），仅端点路径不同。
const RECOMMENDED_BOOKS_PATH: &str = "/eapi/user/book/recommended";
const MOST_POPULAR_BOOKS_PATH: &str = "/eapi/book/most-popular";

/// 下载失败前的默认重试次数，对应 Go 版本的 `DefaultDownloadRetries`。
pub const DEFAULT_DOWNLOAD_RETRIES: u32 = 3;
/// 下载重试的首个退避时长，之后每次翻倍，对应 `downloadRetryBase`。
const DOWNLOAD_RETRY_BASE: Duration = Duration::from_secs(1);
/// 下载过程中允许"收不到新数据"的最长时间，对应 `downloadStallTimeout`。
const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct SharedState {
    cookies: HashMap<String, String>,
    logged_in: bool,
}

pub struct Client {
    http: HttpClient,
    /// 封面专用：没有 Cookie 存储、校验重定向、拦截内网地址。见 `cover.rs`。
    cover_http: HttpClient,
    domain: AllowedDomain,
    state: Arc<RwLock<SharedState>>,
    download_retries: u32,
}

/// 构造 [`Client`] 的 builder。**这个 crate 不读任何环境变量**：代理、重试次数都由调用方显式给出
///（通常来自 `zlib-config` 解析出来的设置，见 `zlib-app` 的 `AppContext::client_builder`）。
///
/// 以前默认构造会偷偷读 `ZLIB_PROXY`、`ZLIB_DOWNLOAD_RETRIES` 和标准代理变量：调用方看不出来，
/// 测试也会被开发机的环境污染，同一个"有没有代理"的问题还在几个地方各回答一次。
pub struct ClientBuilder {
    domain: Option<AllowedDomain>,
    proxy: Option<String>,
    /// 环境里是否配置了标准代理变量（调用方告知，见 [`ClientBuilder::ambient_proxy`]）。
    ambient_proxy: bool,
    download_retries: u32,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientBuilder {
    /// 所有选项都取内置默认值，**不读任何环境变量**。需要代理、重试次数时由调用方显式设置
    ///（通常来自 `zlib-config` 解析出来的设置）。
    ///
    /// 注意：reqwest 自己仍然会读标准代理变量（`HTTP_PROXY` 等）来决定主请求是否走代理，
    /// 这一点这里没有接管（重新实现一遍 `NO_PROXY` 的匹配规则和大小写优先级，风险比收益大）；
    /// [`ClientBuilder::ambient_proxy`] 只是让调用方**告知**这些变量是否存在，
    /// 用来决定封面客户端要不要装 DNS 拦截。这是工作区里唯一一处"库内部读环境"的例外。
    pub fn new() -> Self {
        Self {
            domain: None,
            proxy: None,
            ambient_proxy: false,
            download_retries: DEFAULT_DOWNLOAD_RETRIES,
        }
    }

    pub fn domain(mut self, domain: AllowedDomain) -> Self {
        self.domain = Some(domain);
        self
    }

    /// 告知环境里是否配置了标准代理变量（`ALL_PROXY` / `HTTPS_PROXY` / `HTTP_PROXY`，含小写）。
    /// 只影响封面客户端：有代理时不装 DNS 拦截（见 `cover::dns_guard_needed`）。
    pub fn ambient_proxy(mut self, present: bool) -> Self {
        self.ambient_proxy = present;
        self
    }

    pub fn proxy(mut self, proxy_url: impl Into<String>) -> Self {
        self.proxy = Some(proxy_url.into());
        self
    }

    pub fn download_retries(mut self, n: u32) -> Self {
        self.download_retries = n;
        self
    }

    pub fn build(self) -> Result<Client> {
        let domain = self.domain.unwrap_or_else(|| {
            parse_allowed_domain("https://z-lib.gd", &TrustedMirrors::new())
                .expect("built-in domain must parse")
        });

        let mut builder = HttpClient::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .timeout(DEFAULT_TIMEOUT)
            .cookie_store(true)
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    attempt.error("too many redirects")
                } else {
                    attempt.follow()
                }
            }));

        if let Some(proxy_url) = &self.proxy {
            let proxy = reqwest::Proxy::all(proxy_url).map_err(ClientError::network_from)?;
            builder = builder.proxy(proxy);
        }

        let http = builder.build().map_err(ClientError::network_from)?;

        // 请求最终会不会走代理：显式配置了，或调用方告知环境里有标准代理变量。
        let proxy_in_effect = self.proxy.is_some() || self.ambient_proxy;
        let cover_http = crate::cover::build_cover_http(self.proxy.as_deref(), proxy_in_effect)
            .map_err(ClientError::network_from)?;

        Ok(Client {
            http,
            cover_http,
            domain,
            state: Arc::new(RwLock::new(SharedState::default())),
            download_retries: self.download_retries,
        })
    }
}

impl Client {
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub fn domain(&self) -> &str {
        self.domain.as_str()
    }

    pub(crate) fn cover_http(&self) -> &HttpClient {
        &self.cover_http
    }

    pub async fn set_cookies(&self, cookies: HashMap<String, String>) {
        let mut state = self.state.write().await;
        state.cookies = cookies;
        state.logged_in = true;
    }

    pub async fn cookies(&self) -> HashMap<String, String> {
        self.state.read().await.cookies.clone()
    }

    pub async fn is_logged_in(&self) -> bool {
        self.state.read().await.logged_in
    }

    pub async fn logout(&self) {
        let mut state = self.state.write().await;
        state.cookies.clear();
        state.logged_in = false;
    }

    fn eapi<'a>(&'a self, cookies: &'a HashMap<String, String>) -> EapiRequest<'a> {
        EapiRequest {
            http: &self.http,
            domain: self.domain.as_str(),
            cookies,
        }
    }

    /// 登录。对应 Go 版本的 `LoginEAPIContext`：POST `/eapi/user/login`，
    /// 从响应里取出 `remix_userid`/`remix_userkey`，作为后续认证凭证落地
    /// 到 Cookie 状态。
    pub async fn login(&self, email: &str, password: &str) -> Result<()> {
        let empty_cookies = HashMap::new();
        let form: Vec<(&str, String)> = vec![
            ("email", email.to_string()),
            ("password", password.to_string()),
        ];

        let body = self
            .eapi(&empty_cookies)
            .call(Method::POST, EAPI_LOGIN_PATH, Some(&form))
            .await?;

        let (user_id, user_key) = parse_login_response(&body)?;
        let mut cookies = HashMap::new();
        cookies.insert("remix_userid".to_string(), user_id);
        cookies.insert("remix_userkey".to_string(), user_key);
        self.set_cookies(cookies).await;
        Ok(())
    }

    /// 搜索书籍。对应 `searchEAPIContext`：POST `/eapi/book/search`，支持
    /// 精确匹配、年份范围、语言/格式过滤、排序。
    pub async fn search(
        &self,
        query: &str,
        page: u32,
        limit: u32,
        opts: Option<&SearchOptions>,
    ) -> Result<SearchResult> {
        if query.trim().is_empty() {
            return Err(DomainError::EmptyQuery.into());
        }
        let cookies = self.cookies().await;
        let form = build_search_form(query, page, limit, opts);

        let body = self
            .eapi(&cookies)
            .call(Method::POST, EAPI_SEARCH_PATH, Some(&form))
            .await?;
        parse_search_response(self.domain.as_str(), &body, page)
    }

    /// 取书籍详情。对应 `fetchBookEAPIContext`：GET `/eapi/book/{id}/{hash}`。
    /// `ref_` 必须是 `id:hash` 形式（搜索/历史/收藏结果里的 id 字段已经是
    /// 这个形式，见 `Book::composite_id`）。
    pub async fn fetch_book(&self, ref_: &str) -> Result<Book> {
        if !self.is_logged_in().await {
            return Err(ClientError::NotLoggedIn);
        }
        let book_ref = BookRef::parse(ref_)?;
        let (id, hash) = (book_ref.id(), book_ref.hash());
        let path = format!("/eapi/book/{id}/{hash}");
        let cookies = self.cookies().await;
        let body = self.eapi(&cookies).call(Method::GET, &path, None).await?;
        parse_book_response(self.domain.as_str(), &body, id, hash)
    }

    /// 取账户资料与每日下载配额。对应 `getProfileEAPIContext`：
    /// GET `/eapi/user/profile`。
    pub async fn profile(&self) -> Result<UserProfile> {
        if !self.is_logged_in().await {
            return Err(ClientError::NotLoggedIn);
        }
        let cookies = self.cookies().await;
        let body = self
            .eapi(&cookies)
            .call(Method::GET, "/eapi/user/profile", None)
            .await?;
        parse_profile_response(&body)
    }

    /// 取下载历史。对应 `downloadHistoryEAPIContext`：
    /// GET `/eapi/user/book/downloaded`。
    pub async fn download_history(&self, page: u32) -> Result<DownloadHistoryResult> {
        if !self.is_logged_in().await {
            return Err(ClientError::NotLoggedIn);
        }
        let cookies = self.cookies().await;
        let form: Vec<(&str, String)> =
            vec![("page", page.to_string()), ("limit", "50".to_string())];
        let body = self
            .eapi(&cookies)
            .call(Method::GET, "/eapi/user/book/downloaded", Some(&form))
            .await?;
        parse_history_response(self.domain.as_str(), &body, page)
    }

    /// 取账户的推荐书单。对应 `RecommendedBooksContext`：
    /// GET `/eapi/user/book/recommended`。
    pub async fn recommended_books(&self) -> Result<Vec<Book>> {
        self.book_feed(RECOMMENDED_BOOKS_PATH).await
    }

    /// 取最受欢迎书单。对应 `MostPopularBooksContext`：
    /// GET `/eapi/book/most-popular`。
    pub async fn most_popular_books(&self) -> Result<Vec<Book>> {
        self.book_feed(MOST_POPULAR_BOOKS_PATH).await
    }

    /// 推荐书单与最受欢迎书单共享的底层实现，对应 Go 版本的
    /// `bookFeedContext`：两者响应形状完全一致
    /// （`{"success","error","books":[...]}`，不带分页），只有端点路径
    /// 不同。
    async fn book_feed(&self, path: &str) -> Result<Vec<Book>> {
        if !self.is_logged_in().await {
            return Err(ClientError::NotLoggedIn);
        }
        let cookies = self.cookies().await;
        let body = self.eapi(&cookies).call(Method::GET, path, None).await?;
        parse_book_feed_response(self.domain.as_str(), &body)
    }

    /// 取账户收藏的书籍列表。对应 `SavedBooksContext`：
    /// GET `/eapi/user/book/saved`。`page` 小于 1 时回退到第 1 页
    /// （与 Go 版本一致：收藏列表没有"第 0 页"的概念）。
    pub async fn saved_books(&self, page: u32) -> Result<SearchResult> {
        if !self.is_logged_in().await {
            return Err(ClientError::NotLoggedIn);
        }
        let page = page.max(1);
        let cookies = self.cookies().await;
        let form: Vec<(&str, String)> =
            vec![("page", page.to_string()), ("limit", "50".to_string())];
        let body = self
            .eapi(&cookies)
            .call(Method::GET, "/eapi/user/book/saved", Some(&form))
            .await?;
        parse_saved_books_response(self.domain.as_str(), &body, page)
    }

    /// 删除一条远程下载历史记录，不影响本地已下载的文件。对应
    /// `DeleteDownloadHistoryContext`：GET `/eapi/user/book/{id}/delete`。
    /// `ref_` 接受裸数字 ID 或 `id:hash` 形式；hash 部分（如果有）会被
    /// 忽略，因为这个端点只按数字 ID 删除。
    pub async fn delete_download_history(&self, ref_: &str) -> Result<()> {
        if !self.is_logged_in().await {
            return Err(ClientError::NotLoggedIn);
        }
        let id = parse_numeric_book_id(ref_)?;
        let path = format!("/eapi/user/book/{id}/delete");
        let cookies = self.cookies().await;
        let body = self.eapi(&cookies).call(Method::GET, &path, None).await?;
        parse_delete_response(&body)
    }

    /// 当 `raw_url` 是 EAPI 的 `/eapi/book/{id}/{hash}/file` 占位链接时，
    /// 向它发一次请求换取真正的 CDN 直链；其它 URL 原样返回。
    /// 对应 Go 版本的 `resolveEAPIFileURL`。
    async fn resolve_file_url(&self, raw_url: &str) -> Result<String> {
        let target = reqwest::Url::parse(raw_url)
            .map_err(|_| ClientError::DownloadFailed(format!("invalid download URL: {raw_url}")))?;
        let base = reqwest::Url::parse(self.domain.as_str())
            .map_err(|_| DomainError::InvalidDomainOrigin)?;

        let is_eapi_file_link = target.scheme() == base.scheme()
            && target
                .host_str()
                .map(|h| h.eq_ignore_ascii_case(base.host_str().unwrap_or("")))
                .unwrap_or(false)
            && target.path().starts_with("/eapi/book/")
            && target.path().ends_with("/file");

        if !is_eapi_file_link {
            return Ok(raw_url.to_string());
        }

        let cookies = self.cookies().await;
        let body = self
            .eapi(&cookies)
            .call(Method::GET, target.path(), None)
            .await?;

        let resolved = eapi::parse_file_link_response(&body)?;
        Ok(eapi::absolutize_url(self.domain.as_str(), &resolved))
    }

    /// 下载一本书到目标目录，带 stall 超时、指数退避重试、原子落盘
    /// （先写 `.part` 文件再 rename）。对应 Go 版本的
    /// `DownloadWithContext` + `openDownload` + `saveDownload`。
    ///
    /// `on_progress(written_bytes, total_bytes)` 由调用方传入，供 TUI/CLI
    /// 渲染进度条；`total_bytes` 为 `None` 表示服务端没有提供
    /// `Content-Length`。
    pub async fn download(
        &self,
        download_url: &str,
        dest_dir: &Path,
        mut on_progress: impl FnMut(u64, Option<u64>) + Send,
    ) -> Result<DownloadResult> {
        if !self.is_logged_in().await {
            return Err(ClientError::NotLoggedIn);
        }

        let resolved_url = self.resolve_file_url(download_url).await?;

        tokio::fs::create_dir_all(dest_dir).await?;

        let mut delay = DOWNLOAD_RETRY_BASE;
        let mut last_err: Option<ClientError> = None;

        for attempt in 0..=self.download_retries {
            if attempt > 0 {
                tokio::time::sleep(delay).await;
                delay *= 2;
            }

            match self
                .try_download_once(&resolved_url, dest_dir, &mut on_progress)
                .await
            {
                Ok(result) => return Ok(result),
                Err(e) if attempt < self.download_retries && is_retryable(&e) => {
                    tracing::warn!(attempt, error = %e, "download attempt failed, retrying");
                    last_err = Some(e);
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or(ClientError::DownloadFailed("retries exhausted".to_string())))
    }

    async fn try_download_once(
        &self,
        download_url: &str,
        dest_dir: &Path,
        on_progress: &mut (impl FnMut(u64, Option<u64>) + Send),
    ) -> Result<DownloadResult> {
        use futures::StreamExt;

        let resp = tokio::time::timeout(DOWNLOAD_STALL_TIMEOUT, self.http.get(download_url).send())
            .await
            .map_err(|_| ClientError::DownloadStalled(DOWNLOAD_STALL_TIMEOUT))?
            .map_err(ClientError::network_from)?;

        let status = resp.status();
        if status.as_u16() != 200 {
            return Err(ClientError::DownloadFailed(format!("HTTP {status}")));
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let total = resp.content_length();

        let file_name = filename_from_response(&resp, download_url);

        // 服务端在反爬拦截/错误页上也会回 200，若其 Content-Type 声明为网页
        // 而目标文件名的扩展名不是网页类型，判定为"把网页当文件发回"，
        // 拒绝保存——否则用户会得到一个打不开的"书"。
        if is_html_content_type(&content_type) && !has_web_page_extension(&file_name) {
            return Err(ClientError::DownloadFailed(
                "the server sent a web page instead of the book".to_string(),
            ));
        }

        let final_path = dest_dir.join(sanitize_filename(&file_name));
        let part_path = dest_dir.join(format!(".{}.part", sanitize_filename(&file_name)));

        let mut file = tokio::fs::File::create(&part_path).await?;
        let mut stream = resp.bytes_stream();
        let mut downloaded: u64 = 0;

        loop {
            let chunk = tokio::time::timeout(DOWNLOAD_STALL_TIMEOUT, stream.next())
                .await
                .map_err(|_| ClientError::DownloadStalled(DOWNLOAD_STALL_TIMEOUT))?;
            let Some(chunk) = chunk else { break };
            let chunk = chunk.map_err(ClientError::network_from)?;
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            on_progress(downloaded, total);
        }
        file.flush().await?;
        drop(file);

        tokio::fs::rename(&part_path, &final_path).await?;

        Ok(DownloadResult {
            file_path: final_path,
            size: downloaded,
        })
    }
}

fn is_retryable(err: &ClientError) -> bool {
    matches!(
        err,
        ClientError::Network { .. } | ClientError::DownloadStalled(_)
    ) || matches!(err, ClientError::DownloadFailed(msg) if msg.contains("HTTP 502") || msg.contains("HTTP 503") || msg.contains("HTTP 504"))
}

/// 构造搜索请求的表单字段。抽成独立的纯函数（不涉及网络/锁），这样
/// `languages[]`/`extensions[]` 多值编码是否正确可以直接用单元测试验证，
/// 不需要真实发请求。
fn build_search_form(
    query: &str,
    page: u32,
    limit: u32,
    opts: Option<&SearchOptions>,
) -> Vec<(&'static str, String)> {
    let mut form: Vec<(&'static str, String)> = vec![
        ("message", query.to_string()),
        ("page", page.to_string()),
        ("limit", limit.to_string()),
    ];

    if let Some(opts) = opts {
        if opts.exact {
            form.push(("e", "1".to_string()));
        }
        if let Some(from_year) = opts.from_year {
            form.push(("yearFrom", from_year.to_string()));
        }
        if let Some(to_year) = opts.to_year {
            form.push(("yearTo", to_year.to_string()));
        }
        // 真实的 EAPI 多值参数：languages[]/extensions[] 在
        // application/x-www-form-urlencoded 里需要同一个 key 重复出现
        // 多次（HTML 表单里多选 checkbox 的标准编码方式），不是逗号
        // 分隔的单个字段。`form` 是 Vec<(&str, String)> 而不是 HashMap，
        // 天然支持同一个 key push 多次；serde_urlencoded 序列化时会按
        // 顺序原样输出每一对，不会去重合并。
        for language in &opts.languages {
            form.push(("languages[]", language.as_query_str().to_string()));
        }
        for extension in &opts.extensions {
            form.push(("extensions[]", extension.as_query_str().to_string()));
        }
        if let Some(order) = opts.order {
            form.push(("order", order.as_query_str().to_string()));
        }
    }
    form
}

fn is_html_content_type(content_type: &str) -> bool {
    content_type.contains("text/html") || content_type.contains("application/xhtml+xml")
}

fn has_web_page_extension(file_name: &str) -> bool {
    let lower = file_name.to_lowercase();
    lower.ends_with(".html") || lower.ends_with(".htm") || lower.ends_with(".xhtml")
}

/// 从响应头 `Content-Disposition` 或 URL 路径猜测文件名，对应 Go 版本的
/// `filenameFromResponse`。真实实现需要解析 RFC 6266 的
/// `filename*=UTF-8''...` 扩展语法；这里只处理常见的 `filename="..."` 形式。
fn filename_from_response(resp: &reqwest::Response, fallback_url: &str) -> String {
    if let Some(cd) = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
    {
        if let Some(start) = cd.find("filename=") {
            let rest = &cd[start + "filename=".len()..];
            let trimmed = rest
                .trim_matches('"')
                .split(';')
                .next()
                .unwrap_or("")
                .trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    reqwest::Url::parse(fallback_url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next_back().map(|s| s.to_string()))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "download".to_string())
}

/// 去除路径分隔符与控制字符，对应 Go 版本 `sanitizeFilename` 的意图。
fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    cleaned.trim().to_string()
}

pub struct DownloadResult {
    pub file_path: PathBuf,
    pub size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn builder_defaults_to_builtin_domain() {
        let client = Client::builder().build().unwrap();
        assert_eq!(client.domain(), "https://z-lib.gd");
    }

    // ---- 显式构造：ClientBuilder::new() ------------------------------------

    #[test]
    fn new_starts_from_constant_defaults_and_assumes_no_ambient_proxy() {
        // `new()` 的每个初始值都是常量，不来自环境变量：这是它和旧 `Default` 的全部区别。
        let b = ClientBuilder::new();
        assert!(b.domain.is_none());
        assert_eq!(b.proxy, None);
        assert!(!b.ambient_proxy);
        assert_eq!(b.download_retries, DEFAULT_DOWNLOAD_RETRIES);
    }

    #[tokio::test]
    async fn new_builds_a_client_with_the_builtin_domain_and_default_retries() {
        let client = ClientBuilder::new().build().unwrap();
        assert_eq!(client.domain(), "https://z-lib.gd");
        assert_eq!(client.download_retries, DEFAULT_DOWNLOAD_RETRIES);
    }

    #[tokio::test]
    async fn explicit_options_are_applied_to_the_client() {
        let client = ClientBuilder::new()
            .proxy("http://127.0.0.1:7890")
            .ambient_proxy(true)
            .download_retries(7)
            .build()
            .unwrap();
        assert_eq!(client.download_retries, 7);
    }

    #[test]
    fn a_malformed_explicit_proxy_fails_at_build_time_not_at_first_use() {
        let err = ClientBuilder::new()
            .proxy("not a proxy url")
            .build()
            .err()
            .expect("a malformed proxy must be rejected when the client is built");
        assert!(matches!(err, ClientError::Network { .. }), "{err:?}");
    }

    #[test]
    fn zero_retries_is_a_valid_explicit_choice() {
        // 0 表示"失败就失败，不重试"，不能被当成"未设置"而悄悄换成默认的 3 次。
        let b = ClientBuilder::new().download_retries(0);
        assert_eq!(b.download_retries, 0);
    }

    #[tokio::test]
    async fn cookies_roundtrip_through_lock() {
        let client = Client::builder().build().unwrap();
        let mut cookies = HashMap::new();
        cookies.insert("remix_userkey".to_string(), "abc123".to_string());
        client.set_cookies(cookies.clone()).await;
        assert!(client.is_logged_in().await);
        assert_eq!(client.cookies().await, cookies);
    }

    #[tokio::test]
    async fn logout_clears_state() {
        let client = Client::builder().build().unwrap();
        let mut cookies = HashMap::new();
        cookies.insert("a".to_string(), "b".to_string());
        client.set_cookies(cookies).await;
        client.logout().await;
        assert!(!client.is_logged_in().await);
        assert!(client.cookies().await.is_empty());
    }

    #[tokio::test]
    async fn search_rejects_empty_query() {
        let client = Client::builder().build().unwrap();
        let err = client.search("", 1, 10, None).await.unwrap_err();
        assert!(matches!(err, ClientError::Domain(DomainError::EmptyQuery)));
    }

    #[tokio::test]
    async fn fetch_book_requires_login() {
        let client = Client::builder().build().unwrap();
        let err = client.fetch_book("123:abc").await.unwrap_err();
        assert!(matches!(err, ClientError::NotLoggedIn));
    }

    #[test]
    fn sanitize_filename_strips_separators() {
        assert_eq!(sanitize_filename("a/b\\c.epub"), "a_b_c.epub");
    }

    #[test]
    fn web_page_extension_detection() {
        assert!(has_web_page_extension("index.html"));
        assert!(!has_web_page_extension("book.epub"));
    }

    /// 回归测试：之前的实现把多个语言/格式拼成逗号分隔的单个字段
    /// （一个不正确的占位实现），真实 EAPI 协议要求同一个 key 重复出现
    /// 多次。这个测试锁定修复后的行为——确认 `languages[]`/`extensions[]`
    /// 在表单里各自出现了与输入数量相等的独立键值对，而不是一个拼接后的
    /// 字符串。
    #[test]
    fn search_form_encodes_multi_value_params_as_repeated_keys() {
        let opts = SearchOptions {
            exact: false,
            from_year: None,
            to_year: None,
            languages: vec![
                zlib_domain::Language::English,
                zlib_domain::Language::Chinese,
            ],
            extensions: vec![
                zlib_domain::Extension::Epub,
                zlib_domain::Extension::Pdf,
            ],
            order: None,
        };
        let form = build_search_form("dune", 1, 10, Some(&opts));

        let language_values: Vec<&str> = form
            .iter()
            .filter(|(k, _)| *k == "languages[]")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(language_values, vec!["english", "chinese"]);

        let extension_values: Vec<&str> = form
            .iter()
            .filter(|(k, _)| *k == "extensions[]")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(extension_values, vec!["epub", "pdf"]);

        // 两个键各自必须出现两次（输入两个值），不是合并成一条逗号分隔的记录。
        assert_eq!(form.iter().filter(|(k, _)| *k == "languages[]").count(), 2);
        assert_eq!(form.iter().filter(|(k, _)| *k == "extensions[]").count(), 2);
    }

    #[test]
    fn search_form_without_options_has_only_base_fields() {
        let form = build_search_form("dune", 1, 10, None);
        let keys: Vec<&str> = form.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, vec!["message", "page", "limit"]);
    }

    #[tokio::test]
    async fn recommended_books_requires_login() {
        let client = Client::builder().build().unwrap();
        let err = client.recommended_books().await.unwrap_err();
        assert!(matches!(err, ClientError::NotLoggedIn));
    }

    #[tokio::test]
    async fn most_popular_books_requires_login() {
        let client = Client::builder().build().unwrap();
        let err = client.most_popular_books().await.unwrap_err();
        assert!(matches!(err, ClientError::NotLoggedIn));
    }

    #[tokio::test]
    async fn saved_books_requires_login() {
        let client = Client::builder().build().unwrap();
        let err = client.saved_books(1).await.unwrap_err();
        assert!(matches!(err, ClientError::NotLoggedIn));
    }

    #[tokio::test]
    async fn delete_download_history_requires_login() {
        let client = Client::builder().build().unwrap();
        let err = client.delete_download_history("12345").await.unwrap_err();
        assert!(matches!(err, ClientError::NotLoggedIn));
    }
}
