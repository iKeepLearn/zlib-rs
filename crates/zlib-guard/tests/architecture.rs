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

/// 对应 Go 版本 `TestThirdPartyPackagesCannotSeeTheSession`：会话/凭证相关的
/// 类型不应被暴露给非 zlib-config/zlib-app/zlib-core 的 crate 直接构造。
/// 在 Cargo workspace 里，这件事的大部分工作应该由模块可见性
/// （不给 `Session` 字段 `pub`，只通过 `zlib-app::LoginService` 访问）来保证；
/// 这里的测试作为兜底，检查没有 crate 在自己代码里重新定义同名的会话结构体
/// 绕过统一入口。
#[test]
fn test_no_crate_redefines_session_struct_outside_config() {
    for path in all_source_files("../../crates") {
        if path.to_string_lossy().contains("zlib-config") {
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

/// 架构分层检查：zlib-core 不应该依赖任何前端 crate（cli/tui/mcp）或
/// zlib-app，防止"领域层反向依赖应用层"这种循环倾向。
#[test]
fn test_zlib_core_has_no_forbidden_dependencies() {
    let declared = declared_dependency_names("../zlib-core/Cargo.toml");
    for forbidden in ["zlib-app", "zlib-cli", "zlib-tui", "zlib-mcp"] {
        assert!(
            !declared.iter().any(|d| d == forbidden),
            "zlib-core must not depend on {forbidden}; it is the innermost domain layer"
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
///   正在漏进入口里。唯一允许的非前端内部依赖是 `zlib-core`（只为了拿版本常量）。
#[test]
fn test_the_launcher_assembles_all_frontends_and_holds_no_business_logic() {
    let declared = declared_dependency_names("../zlib/Cargo.toml");
    for frontend in FRONTENDS {
        assert!(
            declared.iter().any(|d| d == frontend),
            "the launcher must depend on {frontend}, otherwise its subcommand is missing from the binary"
        );
    }
    let allowed: Vec<&str> = FRONTENDS.iter().copied().chain(["zlib-core"]).collect();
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
