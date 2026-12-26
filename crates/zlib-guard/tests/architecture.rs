//! 架构约束测试：对应 Go 版本 `internal/guard/guard_test.go`。
//!
//! 重要说明（见前面架构方案第 2 点）：Go 版本 14 条规则里，相当一部分在
//! Rust 里已经被类型系统/借用检查器自动保证，不需要再写 AST 巡检：
//!
//! - "Cookie map 只能在持锁状态下访问" —— Rust 里 `Mutex<HashMap<..>>`/
//!   `RwLock<..>` 的字段私有化 + 借用检查器已经保证了这一点，不存在"裸访问"
//!   的可能性，因此 **不需要** `TestCookieMapIsOnlyTouchedUnderItsLock` 的
//!   对应实现。
//! - "数值窄化前必须做范围检查" —— 可以用 `TryFrom`/`try_into` 替代裸的 `as`
//!   转换，配合 `clippy::as_conversions` lint 在编译期拒绝未经检查的窄化，
//!   同样不需要专门的 AST 测试。
//!
//! 剩下这些规则，是 Rust 类型系统/标准 lint 覆盖不到的"语义约定"，需要继续
//! 用 AST 扫描兜底，对应关系列在每个测试函数上方。

use std::fs;
use std::path::Path;
use syn::visit::Visit;

fn all_source_files(root: &str) -> Vec<std::path::PathBuf> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map(|ext| ext == "rs").unwrap_or(false))
        .filter(|e| !e.path().to_string_lossy().contains("/target/"))
        .map(|e| e.path().to_path_buf())
        .collect()
}

/// 严谨解析一个 Cargo.toml 的 `[dependencies]` 和 `[dev-dependencies]` 表，
/// 返回它们的 key 集合（依赖包名）。不对整份文件做字符串匹配——那样会被
/// `description`/注释字段里恰好出现的包名字符串误报（例如某个 crate 的
/// `description` 里写着"never depends on zlib-cli"，这句话本身不是依赖
/// 声明，字符串 contains 分不清楚，但 TOML 解析能准确区分字段归属）。
fn declared_dependency_names(manifest_path: &str) -> Vec<String> {
    let text = fs::read_to_string(manifest_path)
        .unwrap_or_else(|e| panic!("failed to read {manifest_path}: {e}"));
    let doc: toml::Value =
        toml::from_str(&text).unwrap_or_else(|e| panic!("failed to parse {manifest_path}: {e}"));

    let mut names = Vec::new();
    for table_name in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(table) = doc.get(table_name).and_then(|v| v.as_table()) {
            names.extend(table.keys().cloned());
        }
    }
    names
}

/// 对应 Go 版本 `TestOnlyExecuteExits`："只有入口函数可以退出进程"。
/// 在 Rust 里用 AST 扫描确认 `std::process::exit` 只出现在各二进制 crate 的
/// `main.rs` 里，其它地方（包括 lib 代码、cli.rs 等）一律改用 `Result` 向上
/// 传播错误，由 main.rs 统一决定退出码。
/// 生产环境建议同时在各二进制 crate 的 clippy.toml 里配置
/// `disallowed-methods = ["std::process::exit"]`（对非 main.rs 文件生效），
/// 这里的测试是跨 crate 的兜底扫描。
#[test]
fn test_only_main_rs_exits() {
    struct ExitVisitor {
        found: bool,
    }
    impl<'ast> Visit<'ast> for ExitVisitor {
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(p) = &*call.func {
                let segs: Vec<_> = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                if segs == ["std", "process", "exit"] || segs == ["process", "exit"] {
                    self.found = true;
                }
            }
            syn::visit::visit_expr_call(self, call);
        }
    }

    for path in all_source_files("../..") {
        if path.file_name().and_then(|n| n.to_str()) == Some("main.rs") {
            continue; // main.rs 允许调用
        }
        let Ok(src) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(file) = syn::parse_file(&src) else {
            continue;
        };
        let mut visitor = ExitVisitor { found: false };
        visitor.visit_file(&file);
        assert!(
            !visitor.found,
            "{}: process::exit must only be called from a binary's main.rs; return a Result instead",
            path.display()
        );
    }
}

/// 架构分层检查：整个工作区只有启动器的 `main.rs` 可以读进程环境。
///
/// 环境变量是进程级的全局输入：谁都能读，意味着同一个变量会被不同的人用不同的规则解释
///（有的 trim、有的不 trim；有的把空串当未设置、有的不当），库的构造函数会偷偷依赖开发机的环境，
/// 测试要靠 `unsafe { set_var(..) }` 去改全局状态、互相污染。现在的约定是：启动器读一次，做成
/// `EnvSnapshot`，放进 `AppContext`，其余代码只认这一份。
///
/// `clippy.toml` 里的 `disallowed-methods` 已经禁了 `std::env::*`；这条 AST 规则是兜底：
/// 它同时覆盖 `use std::env::var` 这种导入写法，以及通过别的库间接读环境的写法
///（`tracing_subscriber::EnvFilter::from_default_env()` 这类 clippy 的路径配置不容易稳定列出的）。
///
/// 唯一的例外是 `crates/zlib/src/main.rs`。
#[test]
fn test_only_the_launcher_main_reads_the_process_environment() {
    /// `std::env` 里读写进程环境的函数。（`std::env::args` 是命令行参数，不在此列。）
    const ENV_FNS: [&str; 6] = ["var", "var_os", "vars", "vars_os", "set_var", "remove_var"];
    /// `tracing_subscriber::EnvFilter` 里从环境构造过滤器的函数。
    const FILTER_FROM_ENV: [&str; 4] = [
        "from_default_env",
        "try_from_default_env",
        "from_env",
        "try_from_env",
    ];

    #[derive(Default)]
    struct EnvVisitor {
        found: Vec<String>,
    }

    impl EnvVisitor {
        fn check(&mut self, segs: &[String]) {
            let [.., parent, last] = segs else {
                return;
            };
            let reads_env = parent == "env" && ENV_FNS.contains(&last.as_str());
            let filter_from_env = parent == "EnvFilter" && FILTER_FROM_ENV.contains(&last.as_str());
            if reads_env || filter_from_env {
                self.found.push(segs.join("::"));
            }
        }

        /// `use` 树要展开成完整路径再检查：`use std::env::{var, vars};` 里单独的 `var` 看不出来源。
        fn walk_use(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>) {
            match tree {
                syn::UseTree::Path(p) => {
                    prefix.push(p.ident.to_string());
                    self.walk_use(&p.tree, prefix);
                    prefix.pop();
                }
                syn::UseTree::Name(n) => {
                    prefix.push(n.ident.to_string());
                    self.check(prefix);
                    prefix.pop();
                }
                syn::UseTree::Rename(r) => {
                    prefix.push(r.ident.to_string());
                    self.check(prefix);
                    prefix.pop();
                }
                syn::UseTree::Glob(_) => {}
                syn::UseTree::Group(g) => {
                    for item in &g.items {
                        self.walk_use(item, prefix);
                    }
                }
            }
        }
    }

    impl<'ast> Visit<'ast> for EnvVisitor {
        fn visit_path(&mut self, path: &'ast syn::Path) {
            let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
            self.check(&segs);
            syn::visit::visit_path(self, path);
        }

        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            self.walk_use(&item.tree, &mut Vec::new());
        }
    }

    let mut scanned = 0;
    for path in all_source_files("../..") {
        if path.ends_with("crates/zlib/src/main.rs") {
            continue; // 唯一的例外：启动器读一次环境
        }
        let Ok(src) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(file) = syn::parse_file(&src) else {
            continue;
        };
        let mut visitor = EnvVisitor::default();
        visitor.visit_file(&file);
        assert!(
            visitor.found.is_empty(),
            "{}: only the launcher's main.rs may read the process environment, found {:?}; \
             take the value from AppContext::env() instead",
            path.display(),
            visitor.found
        );
        scanned += 1;
    }
    // 防止目录结构变了之后这个测试什么都没扫到却一直是绿的。
    assert!(
        scanned > 20,
        "expected to scan the whole workspace, only scanned {scanned} files"
    );
}

/// `.env` 只允许由启动器的 `main.rs` 加载，而且必须在 `Cli::parse()` 之后：
/// `--help` / `--version` / 用法错误不应该读取当前目录的 `.env`。
///
/// 其余 crate 不得依赖 `dotenvy` / `dotenv`，也不得在源码里引用它们；环境变量只能从
/// `AppContext::env()` 取得。
#[test]
fn test_only_the_launcher_main_loads_dotenv_after_parsing_args() {
    #[derive(Default)]
    struct DotenvVisitor {
        found: Vec<String>,
    }

    impl<'ast> Visit<'ast> for DotenvVisitor {
        fn visit_path(&mut self, path: &'ast syn::Path) {
            let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
            if segs.iter().any(|s| s == "dotenv" || s == "dotenvy") {
                self.found.push(segs.join("::"));
            }
            syn::visit::visit_path(self, path);
        }
    }

    let mut scanned = 0;
    for path in all_source_files("../../crates") {
        if path.ends_with("crates/zlib/src/main.rs") {
            continue;
        }
        let Ok(src) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(file) = syn::parse_file(&src) else {
            continue;
        };
        let mut visitor = DotenvVisitor::default();
        visitor.visit_file(&file);
        assert!(
            visitor.found.is_empty(),
            "{}: only the launcher's main.rs may load .env, found {:?}; \
             take environment values from AppContext::env() instead",
            path.display(),
            visitor.found
        );
        scanned += 1;
    }
    assert!(
        scanned > 20,
        "expected to scan the whole workspace, only scanned {scanned} files"
    );

    // 只有启动器可以声明 dotenvy / dotenv 依赖。
    for entry in fs::read_dir("../../crates").expect("read crates directory") {
        let dir = entry.expect("read crate entry").path();
        let manifest = dir.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let declared = declared_dependency_names(manifest.to_str().unwrap());
        let dotenv_deps: Vec<&String> = declared
            .iter()
            .filter(|d| *d == "dotenvy" || *d == "dotenv")
            .collect();
        if manifest.ends_with("crates/zlib/Cargo.toml") {
            assert!(
                !dotenv_deps.is_empty(),
                "the launcher crate should declare its dotenvy dependency"
            );
        } else {
            assert!(
                dotenv_deps.is_empty(),
                "{}: only the launcher crate may depend on .env loading, found {:?}",
                manifest.display(),
                dotenv_deps
            );
        }
    }

    // 启动器的 main 必须先解析参数，再加载 .env。
    let main_src = fs::read_to_string("../zlib/src/main.rs").expect("read launcher main.rs");
    let parse_line = main_src
        .lines()
        .position(|line| line.trim() == "let cli = Cli::parse();")
        .expect("launcher main.rs should call Cli::parse()");
    let dotenv_line = main_src
        .lines()
        .position(|line| line.trim_start().starts_with("dotenvy::"))
        .expect("launcher main.rs should load dotenv");
    assert!(
        parse_line < dotenv_line,
        "launcher main.rs must call Cli::parse() before loading .env \
         (parse at line {}, dotenv at line {})",
        parse_line + 1,
        dotenv_line + 1
    );
}

/// 对应 Go 版本 `TestThirdPartyPackagesCannotSeeTheSession`：会话/凭证相关的
/// 类型不应被暴露给非 zlib-config/zlib-app/zlib-eapi 的 crate 直接构造。
/// 在 Cargo workspace 里，这件事的大部分工作应该由模块可见性
/// （不给 `Session` 字段 `pub`，只通过 `zlib-app::LoginApi` 访问）来保证；
/// 这里的测试作为兜底，检查没有 crate 在自己代码里重新定义同名的会话结构体
/// 绕过统一入口。
#[test]
fn test_no_crate_redefines_session_struct_outside_config() {
    for path in all_source_files("../../crates") {
        if path.to_string_lossy().contains("zlib-config") {
            continue;
        }
        // 唯一的例外：`zlib-app` 的前端会话句柄（包着传输层客户端，不含 cookie 和凭证）。
        // 它和落盘的 `zlib_config::Session` 是两回事，只是同名；只放行这一个文件，
        // 其它任何文件再定义 `Session` 仍然报错。
        if path.ends_with("zlib-app/src/session.rs") {
            continue;
        }
        let Ok(src) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(file) = syn::parse_file(&src) else {
            continue;
        };
        for item in &file.items {
            if let syn::Item::Struct(s) = item {
                assert_ne!(
                    s.ident.to_string(),
                    "Session",
                    "{}: only zlib-config may define the Session type; import it instead",
                    path.display()
                );
            }
        }
    }
}

/// 对应 Go 版本 `TestGitignoreAnchorsTheBinary`：确认构建产物路径被 .gitignore 覆盖，
/// 防止二进制被意外提交。
#[test]
fn test_gitignore_covers_target_dir() {
    let gitignore =
        fs::read_to_string("../../.gitignore").expect(".gitignore must exist at workspace root");
    assert!(
        gitignore
            .lines()
            .any(|l| l.trim() == "/target" || l.trim() == "target/"),
        ".gitignore must exclude the build output directory"
    );
}

/// 架构分层检查：zlib-eapi 是适配器层，不应该依赖任何前端 crate（cli/tui/mcp）或
/// zlib-app，防止"底层反向依赖应用层"这种循环倾向。
///
/// 注意它**不是**最内层了：纯规则与类型已经拆到 `zlib-domain`，最内层是那里
/// （见下面的 `test_zlib_domain_*`）。
#[test]
fn test_zlib_eapi_has_no_forbidden_dependencies() {
    let declared = declared_dependency_names("../zlib-eapi/Cargo.toml");
    for forbidden in ["zlib-app", "zlib-cli", "zlib-tui", "zlib-mcp"] {
        assert!(
            !declared.iter().any(|d| d == forbidden),
            "zlib-eapi must not depend on {forbidden}; it is an adapter below the application layer"
        );
    }
}

/// `zlib-domain` 允许声明的依赖白名单：序列化、错误类型、纯 URL 解析。
/// 往这里加 tokio / reqwest / 任何带 I/O 的库，都说明有代码放错了层。
const DOMAIN_ALLOWED_DEPENDENCIES: [&str; 3] = ["serde", "thiserror", "url"];

/// 架构分层检查：`zlib-domain` 是最内层，只能依赖白名单里的纯库，
/// 不能依赖任何内部 crate（包括 zlib-eapi / zlib-config）。
///
/// 这是"领域层可以脱离 HTTP 独立编译和测试"这件事的底线：只要这条成立，
/// `cargo test -p zlib-domain` 就不需要网络栈、异步运行时或文件系统。
#[test]
fn test_zlib_domain_declares_only_whitelisted_dependencies() {
    let declared = declared_dependency_names("../zlib-domain/Cargo.toml");
    assert!(
        !declared.is_empty(),
        "zlib-domain's manifest should declare its dependencies; is the path right?"
    );
    for dep in &declared {
        assert!(
            DOMAIN_ALLOWED_DEPENDENCIES.contains(&dep.as_str()),
            "zlib-domain must not depend on {dep}: it is the innermost, pure layer \
             (allowed: {DOMAIN_ALLOWED_DEPENDENCIES:?})"
        );
    }
}

/// 架构分层检查：`zlib-domain` 的源码里不得出现 I/O、进程、线程、环境变量的访问，
/// 也不得有 `static` 项（全局状态）。
///
/// 依赖白名单拦得住"引入了不该有的库"，拦不住"标准库里的副作用"
/// （`std::env::var`、`std::fs::read`、`static X: RwLock<..>`），所以要再扫一遍 AST。
/// 这条规则对应的正是旧实现里 `domain_policy.rs` 的问题：规则函数偷偷读进程全局表，
/// 同一个输入的结果取决于"之前有没有人调用过旧的 install_user_mirrors"。
#[test]
fn test_zlib_domain_source_is_pure() {
    #[derive(Default)]
    struct PurityVisitor {
        violations: Vec<String>,
    }

    impl PurityVisitor {
        fn check_segments(&mut self, segs: &[String]) {
            let head = segs.first().map(String::as_str);
            let second = segs.get(1).map(String::as_str);
            let forbidden_std =
                head == Some("std") && matches!(second, Some("env" | "fs" | "process" | "thread"));
            let forbidden_crate = matches!(head, Some("tokio" | "reqwest" | "futures"));
            if forbidden_std || forbidden_crate {
                self.violations.push(segs.join("::"));
            }
        }

        /// `use` 树要展开成完整路径再检查：`use std::{env, fs};` 里单独的 `env` 看不出来源。
        fn walk_use(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>) {
            match tree {
                syn::UseTree::Path(p) => {
                    prefix.push(p.ident.to_string());
                    self.walk_use(&p.tree, prefix);
                    prefix.pop();
                }
                syn::UseTree::Name(n) => {
                    prefix.push(n.ident.to_string());
                    self.check_segments(prefix);
                    prefix.pop();
                }
                syn::UseTree::Rename(r) => {
                    prefix.push(r.ident.to_string());
                    self.check_segments(prefix);
                    prefix.pop();
                }
                syn::UseTree::Glob(_) => self.check_segments(prefix),
                syn::UseTree::Group(g) => {
                    for item in &g.items {
                        self.walk_use(item, prefix);
                    }
                }
            }
        }
    }

    impl<'ast> Visit<'ast> for PurityVisitor {
        fn visit_path(&mut self, path: &'ast syn::Path) {
            let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
            self.check_segments(&segs);
            syn::visit::visit_path(self, path);
        }

        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            self.walk_use(&item.tree, &mut Vec::new());
        }

        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            self.violations.push(format!("static {}", item.ident));
            syn::visit::visit_item_static(self, item);
        }
    }

    let mut scanned = 0;
    for path in all_source_files("../zlib-domain/src") {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let file = syn::parse_file(&src)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
        let mut visitor = PurityVisitor::default();
        visitor.visit_file(&file);
        assert!(
            visitor.violations.is_empty(),
            "{}: zlib-domain must stay pure (no I/O, no env, no globals), found {:?}",
            path.display(),
            visitor.violations
        );
        scanned += 1;
    }
    // 防止目录结构变了之后这个测试什么都没扫到却一直是绿的。
    assert!(
        scanned >= 7,
        "expected to scan every zlib-domain source file, only scanned {scanned}"
    );
}

/// 前端已经迁移过、**不得再直接依赖**的底层 crate，按"前端 → 被禁止的依赖"逐条登记。
///
/// 这是一份会随迁移进度增长的清单：每当一个前端不再需要认识某个底层 crate
///（它需要的东西改由 `zlib-app` 提供），就在这里加一行，把这个收益固化下来，
/// 防止以后有人为了图方便又把依赖加回去。
///
/// - `zlib-mcp` → `zlib-weread`：微信读书错误的"下一步建议"由 `zlib_app::Advice` 统一给出，
///   MCP 只负责把它写成 agent 能照着做的话，不再按 `WeReadError` 的具体变体判断。
///   （测试里需要构造 `WeReadError` 时用 `zlib_app::WeReadError`。）
/// - `zlib-mcp` → `zlib-eapi`、`reqwest`：MCP 只通过 `zlib_app::Session` 使用 Z-Library，
///   不认识传输层。远端失败是 `zlib-domain` 的语义错误 `RemoteError`（连不上的原因已经分好类），
///   不再是 HTTP 适配器的 `ClientError`。
/// - `zlib-cli` → `zlib-eapi`、`reqwest`：命令行只通过 `zlib_app::Session` 使用 Z-Library，
///   不认识传输层；远端失败是 `zlib-domain` 的语义错误 `RemoteError`。
/// - `zlib-tui` → `zlib-eapi`、`reqwest`：TUI 只通过 `zlib_app::Session` 使用 Z-Library，
///   不认识传输层；远端失败是 `zlib-domain` 的 `RemoteError`，连接失败的原因（`UnreachableKind`）
///   由适配器判定，TUI 不再按错误文本里的关键字去猜。书籍、搜索选项等词汇类型直接取自 `zlib-domain`。
/// - `zlib-mcp` → `dirs`：家目录由应用上下文提供（启动器读一次），MCP 不再自己去问系统。
///   `--allowed-dir ~/books` 里的 `~` 通过 `ctx.home_dir()` 展开。
const FRONTEND_FORBIDDEN_DEPENDENCIES: [(&str, &str); 8] = [
    ("zlib-tui", "zlib-eapi"),
    ("zlib-tui", "reqwest"),
    ("zlib-mcp", "zlib-weread"),
    ("zlib-mcp", "dirs"),
    ("zlib-mcp", "zlib-eapi"),
    ("zlib-mcp", "reqwest"),
    ("zlib-cli", "zlib-eapi"),
    ("zlib-cli", "reqwest"),
];

#[test]
fn test_frontends_do_not_depend_on_crates_they_were_migrated_off() {
    for (frontend, forbidden) in FRONTEND_FORBIDDEN_DEPENDENCIES {
        let declared = declared_dependency_names(&format!("../{frontend}/Cargo.toml"));
        assert!(
            !declared.is_empty(),
            "{frontend}'s manifest should declare its dependencies; is the path right?"
        );
        assert!(
            !declared.iter().any(|d| d == forbidden),
            "{frontend} must not depend on {forbidden} directly; \
             go through zlib-app instead (see FRONTEND_FORBIDDEN_DEPENDENCIES)"
        );
    }
}

/// 架构分层检查：zlib-tui 和 zlib-mcp 不应该互相依赖，也不应该依赖 zlib-cli——
/// 三个前端是兄弟关系，只共享 zlib-app。对应前面方案里强调的依赖图切断。
///
/// 三个前端现在都是库，由启动器 crate `zlib` 组装成同一个二进制（`zlib tui` / `zlib mcp`）；
/// 启动器是它们唯一的使用者，规则见下面的 `test_only_the_launcher_depends_on_frontends`。
///
/// 用 TOML 解析而不是整文件字符串匹配：每个前端 crate 的 `description`
/// 字段里都写着类似"never on zlib-cli"的说明文字，如果直接对文件文本做
/// `contains`，这句解释性文字本身就会把测试拖垮——这是本测试早期版本
/// 踩过的真实陷阱，用 TOML 结构化解析后就不会再发生。
#[test]
fn test_frontends_do_not_depend_on_each_other() {
    let pairs = [
        ("../zlib-tui/Cargo.toml", ["zlib-cli", "zlib-mcp"]),
        ("../zlib-mcp/Cargo.toml", ["zlib-cli", "zlib-tui"]),
        ("../zlib-cli/Cargo.toml", ["zlib-tui", "zlib-mcp"]),
    ];
    for (manifest_path, forbidden_list) in pairs {
        let declared = declared_dependency_names(manifest_path);
        for forbidden in forbidden_list {
            assert!(
                !declared.iter().any(|d| d == forbidden),
                "{manifest_path} must not depend on {forbidden}; frontends must stay siblings"
            );
        }
    }
}

/// 三个前端 crate（库）。只有启动器 `zlib` 可以依赖它们。
const FRONTENDS: [&str; 3] = ["zlib-cli", "zlib-tui", "zlib-mcp"];

/// 启动器规则之一：**除了启动器，没有任何 crate 可以依赖前端**。
///
/// 否则"前端之间互不依赖"可以被绕过去——比如 `zlib-app` 依赖 `zlib-tui` 来复用某个函数，
/// 或者某个新 crate 依赖 `zlib-cli`，依赖方向就从"前端 → zlib-app"悄悄变成了环。
/// 这条规则对 `crates/` 下**所有**其它 crate 逐个检查，新增 crate 时不需要回来改这个测试。
#[test]
fn test_only_the_launcher_depends_on_frontends() {
    let mut checked = 0;
    for entry in fs::read_dir("..").expect("crates directory must be readable") {
        let dir = entry.expect("readable directory entry").path();
        let manifest = dir.join("Cargo.toml");
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        if !manifest.is_file() || name == "zlib" {
            continue;
        }
        let declared = declared_dependency_names(manifest.to_str().unwrap());
        for frontend in FRONTENDS {
            assert!(
                !declared.iter().any(|d| d == frontend),
                "{name} must not depend on {frontend}; only the `zlib` launcher crate may depend on a frontend"
            );
        }
        checked += 1;
    }
    // 防止目录结构变了之后这个测试什么都没检查却一直是绿的。
    assert!(
        checked >= 8,
        "expected to check every crate under crates/, only checked {checked}"
    );
}

/// 启动器规则之二：启动器**必须**依赖全部三个前端，且**不能**依赖业务层。
///
/// - 少了任何一个前端，对应的子命令就悄悄从二进制里消失了，而编译照样通过；
/// - 启动器只是组装点：它依赖 `zlib-app` / `zlib-config` / `zlib-weread` 之类，说明业务逻辑
///   正在漏进入口里。允许的非前端内部依赖只有 `zlib-eapi`（版本常量）和 `zlib-app`（构造应用上下文）。
#[test]
fn test_the_launcher_assembles_all_frontends_and_holds_no_business_logic() {
    let declared = declared_dependency_names("../zlib/Cargo.toml");
    for frontend in FRONTENDS {
        assert!(
            declared.iter().any(|d| d == frontend),
            "the launcher must depend on {frontend}, otherwise its subcommand is missing from the binary"
        );
    }
    // 启动器是组装点：除了前端，它还需要 `zlib-eapi`（版本常量）和 `zlib-app`
    // （构造应用上下文：读一次环境、打开配置目录）。构造上下文是"接线"，不是业务逻辑——
    // 业务用例仍然全在 `zlib-app` 里，启动器只调用 `AppContext::bootstrap`。
    let allowed: Vec<&str> = FRONTENDS
        .iter()
        .copied()
        .chain(["zlib-eapi", "zlib-app"])
        .collect();
    for dep in declared.iter().filter(|d| d.starts_with("zlib")) {
        assert!(
            allowed.contains(&dep.as_str()),
            "the launcher must not depend on {dep}: it only assembles frontends and contains no business logic"
        );
    }
}

/// 整个项目只有一个可执行文件 `zlib`，由启动器产生。
///
/// 前端 crate 如果又悄悄加回 `[[bin]]`（比如为了本地调试顺手加一个），发布流程里的
/// `BINS`、README 里的"解压后只有一个 zlib"就会和实际产物对不上。
#[test]
fn test_zlib_is_the_only_binary() {
    for entry in fs::read_dir("..").expect("crates directory must be readable") {
        let dir = entry.expect("readable directory entry").path();
        let manifest = dir.join("Cargo.toml");
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        if !manifest.is_file() {
            continue;
        }
        let text = fs::read_to_string(&manifest).expect("manifest readable");
        let doc: toml::Value = toml::from_str(&text).expect("manifest parses");
        let bins: Vec<String> = doc
            .get("bin")
            .and_then(|b| b.as_array())
            .map(|bins| {
                bins.iter()
                    .filter_map(|b| b.get("name").and_then(|n| n.as_str()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let has_main = dir.join("src/main.rs").is_file();
        if name == "zlib" {
            assert_eq!(
                bins,
                ["zlib"],
                "the launcher must declare exactly the `zlib` binary"
            );
        } else {
            assert!(
                bins.is_empty(),
                "{name} declares binaries {bins:?}; only the launcher builds executables"
            );
            assert!(
                !has_main,
                "{name} has a src/main.rs; library crates must use src/lib.rs"
            );
        }
    }
}

#[allow(dead_code)]
fn _unused(_p: &Path) {}

#[cfg(test)]
mod self_tests {
    use super::*;

    #[test]
    fn declared_dependency_names_ignores_description_field() {
        // 这是对 declared_dependency_names 本身的回归测试：确保它不会把
        // description 字段里的包名字符串误判为依赖声明。
        let tmp = std::env::temp_dir().join("zlib_guard_self_test_manifest.toml");
        std::fs::write(
            &tmp,
            r#"
[package]
name = "fake"
description = "never depends on zlib-cli, not even a little"

[dependencies]
zlib-app = { path = "../zlib-app" }
"#,
        )
        .unwrap();
        let names = declared_dependency_names(tmp.to_str().unwrap());
        assert!(names.contains(&"zlib-app".to_string()));
        assert!(!names.contains(&"zlib-cli".to_string()));
        let _ = std::fs::remove_file(&tmp);
    }
}
