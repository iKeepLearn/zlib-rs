//! 命令行前端（库）。可执行文件是 `crates/zlib` 里的 `zlib`，它把这里的命令、`zlib-tui`、
//! `zlib-mcp` 组装成同一棵命令树：`zlib search …`、`zlib tui`、`zlib mcp`。
//!
//! 这个 crate 只负责"命令行这一个前端"：命令定义与执行（`cli.rs`）、把错误翻译成人话
//! （[`format_cli_error`]）、日志初始化（[`init_tracing`]）。**退出进程不在这里**——
//! 对应 Go 版本"只有 Execute 可以调用 os.Exit"的规则，所有 crate 里只有启动器的
//! `main.rs` 决定退出码（由 `zlib-guard` 扫描保证）。

mod cli;
mod ebookmeta;
mod filters;
mod output;
mod prompt;
mod spinner;
mod weread;

pub use cli::{Cli, Command, run, run_command};

/// 初始化日志：级别由 `RUST_LOG` 决定，只写 stderr（stdout 留给命令的正常输出和 `--json`）。
///
/// 必须在**确定要执行命令行子命令之后**才调用，而不是进程一启动就调用：`zlib mcp` 的
/// stdout 是协议通道、`zlib tui` 占着终端，它们有自己的日志设置，全局日志订阅者只能装一次。
pub fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
}

/// 把顶层错误翻译成人性化文案。对应 Go 版本的 `formatCLIError`：一个
/// `ClientError::BotProtection`/`DomainNotAllowed` 值得额外提示"运行
/// `zlib doctor` 换一个可用镜像"，而不是只打印原始错误消息。
///
/// 两个 downcast 分支对应两类调用点的真实错误类型：
/// - `client.search(...)` 等直接调用 `zlib-core` 方法的地方，`?` 包装进
///   `anyhow::Error` 的是裸 `zlib_core::ClientError`。
/// - `LoginService::login(...)`、`DownloadService::download_and_deliver(...)`
///   等调用 `zlib-app` 用例的地方，包装的是 `zlib_app::AppError`
///   （其中可能内嵌一个 `ClientError`）。
///   两者都要检查，否则一半的调用路径永远走不到"建议换镜像"这条提示。
pub fn format_cli_error(err: &anyhow::Error) -> String {
    if let Some(client_err) = err.downcast_ref::<zlib_core::ClientError>() {
        if client_err.suggests_doctor() {
            return format!("{client_err}. Run `zlib doctor` to find a reachable domain.");
        }
    }
    if let Some(zlib_app::AppError::Client(client_err)) = err.downcast_ref::<zlib_app::AppError>() {
        if client_err.suggests_doctor() {
            return format!("{client_err}. Run `zlib doctor` to find a reachable domain.");
        }
    }
    if let Some(hint) = weread_error_hint(err) {
        return format!("{err}. {hint}");
    }
    err.to_string()
}

/// 对应 Go 版本 `wereadErrorHint`：给几类 WeRead 特有的错误补充下一步
/// 该做什么的提示，而不是只打印一句底层错误消息。
fn weread_error_hint(err: &anyhow::Error) -> Option<&'static str> {
    let weread_err = err
        .downcast_ref::<zlib_app::AppError>()
        .and_then(|e| match e {
            zlib_app::AppError::WeRead(inner) => Some(inner),
            _ => None,
        })?;
    match weread_err {
        zlib_weread::WeReadError::ImportUnconfirmed(_) => Some(
            "Check the WeRead shelf on your phone before importing again; a retry can count as another import.",
        ),
        zlib_weread::WeReadError::NotLoggedIn => {
            Some("Run `zlib weread login` and scan the QR code with WeChat.")
        }
        zlib_weread::WeReadError::SessionExpired => Some(
            "WeRead no longer accepts the saved login. Run `zlib weread login` to sign in again, then repeat the import.",
        ),
        zlib_weread::WeReadError::VerificationRequired => {
            Some("Open WeRead on your phone, complete any prompt there, then retry later.")
        }
        zlib_weread::WeReadError::ImportLimit(_) => Some(
            "Without a paid membership WeRead keeps at most 200 imported books; remove some from the shelf, or wait if the message names a time limit.",
        ),
        zlib_weread::WeReadError::RateLimited(_) => Some("Wait a while before importing again."),
        zlib_weread::WeReadError::ImportParseFailed => {
            Some("Check that the file opens in an ebook reader, or convert it to EPUB.")
        }
        zlib_weread::WeReadError::FileTooLarge(_) => {
            Some("Convert a large TXT file to EPUB, or compress or split the book.")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_doctor_hint_for_bare_client_error() {
        let err = anyhow::Error::new(zlib_core::ClientError::BotProtection {
            status_code: 513,
            url: "https://z-lib.gd/eapi/book/search".to_string(),
        });
        assert!(format_cli_error(&err).contains("zlib doctor"));
    }

    #[test]
    fn adds_doctor_hint_for_app_wrapped_client_error() {
        let err = anyhow::Error::new(zlib_app::AppError::Client(
            zlib_core::ClientError::DomainNotAllowed("evil.example".to_string()),
        ));
        assert!(format_cli_error(&err).contains("zlib doctor"));
    }

    #[test]
    fn leaves_unrelated_errors_unchanged() {
        let err = anyhow::Error::new(zlib_core::ClientError::NotLoggedIn);
        let formatted = format_cli_error(&err);
        assert!(!formatted.contains("zlib doctor"));
        assert!(formatted.contains("not logged in"));
    }

    #[test]
    fn adds_login_hint_for_weread_not_logged_in() {
        let err = anyhow::Error::new(zlib_app::AppError::WeRead(
            zlib_weread::WeReadError::NotLoggedIn,
        ));
        let formatted = format_cli_error(&err);
        assert!(formatted.contains("zlib weread login"));
    }

    #[test]
    fn adds_shelf_hint_for_weread_import_unconfirmed() {
        let err = anyhow::Error::new(zlib_app::AppError::WeRead(
            zlib_weread::WeReadError::ImportUnconfirmed("lost reply".to_string()),
        ));
        let formatted = format_cli_error(&err);
        assert!(formatted.contains("Check the WeRead shelf"));
    }
}
