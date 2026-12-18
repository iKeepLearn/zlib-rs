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

/// 初始化日志：级别由 `filter`（即 `RUST_LOG` 的值）决定，只写 stderr（stdout 留给命令的正常输出和 `--json`）。
///
/// `filter` 由调用方从环境快照里取（`ctx.env().get("RUST_LOG")`）：这个 crate 不再自己读环境变量，
/// 整个工作区只有启动器的 `main` 读进程环境。没设置（`None`）时与以前一致：默认只显示错误；
/// 写错的指令被忽略（宽松解析），不会让程序启动失败。
///
/// 必须在**确定要执行命令行子命令之后**才调用，而不是进程一启动就调用：`zlib mcp` 的
/// stdout 是协议通道、`zlib tui` 占着终端，它们有自己的日志设置，全局日志订阅者只能装一次。
pub fn init_tracing(filter: Option<&str>) {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder().parse_lossy(filter.unwrap_or_default()),
        )
        .with_writer(std::io::stderr)
        .init();
}

/// 把顶层错误翻译成人性化文案。对应 Go 版本的 `formatCLIError`：一个
/// `RemoteError::BotProtection` / `DomainNotAllowed` 值得额外提示"运行
/// `zlib doctor` 换一个可用镜像"，微信读书的几类错误值得提示下一步该做什么，
/// 而不是只打印原始错误消息。
///
/// **"这个错误意味着该做什么"不在这里判断**，由 `zlib-app` 的 [`zlib_app::Advice`] 统一给出；
/// 这里只负责把它写成命令行的一句话。`cli_hint` 对 `Advice` 做穷尽的 `match`：
/// 以后 app 层新增一种建议，这里会编译失败，直到补上说法，不会悄悄漏掉。
///
/// 以前这里要写两个 `downcast` 分支（裸 `ClientError` 和 `AppError`），因为两类调用点
/// 包进 `anyhow::Error` 的真实类型不同。现在沿 `anyhow` 的错误链逐层交给
/// [`zlib_app::advice_of`]，它同时认得这两种类型，也不怕中间被 `.context()` 包过一层。
pub fn format_cli_error(err: &anyhow::Error) -> String {
    let hit = err
        .chain()
        .find_map(|layer| zlib_app::advice_of(layer).map(|advice| (layer, advice)));
    if let Some((layer, advice)) = hit
        && let Some(hint) = cli_hint(advice)
    {
        // 展示的是产生建议的那一层自己的文案（未被 context 包装的原始错误），
        // 和以前"打印 client_err / err"的行为一致。
        return format!("{layer}. {hint}");
    }
    err.to_string()
}

/// 命令行对每条建议的说法。`None` 表示不额外提示，原样显示错误本身。
fn cli_hint(advice: zlib_app::Advice) -> Option<&'static str> {
    use zlib_app::Advice;
    match advice {
        Advice::SwitchDomain | Advice::UseAllowedDomain => {
            Some("Run `zlib doctor` to find a reachable domain.")
        }
        // 这几类错误本身的文案已经说明了下一步（"run `zlib login` first"），或者没有通用建议：
        // 命令行保持原样，不额外追加。
        Advice::SignIn | Advice::SignInAgain | Advice::CheckConnection => None,
        Advice::WeReadSignIn => Some("Run `zlib weread login` and scan the QR code with WeChat."),
        Advice::WeReadSignInAgain => Some(
            "WeRead no longer accepts the saved login. Run `zlib weread login` to sign in again, then repeat the import.",
        ),
        Advice::WeReadVerifyOnPhone => {
            Some("Open WeRead on your phone, complete any prompt there, then retry later.")
        }
        Advice::WeReadCheckShelf => Some(
            "Check the WeRead shelf on your phone before importing again; a retry can count as another import.",
        ),
        Advice::WeReadFreeShelfSpace => Some(
            "Without a paid membership WeRead keeps at most 200 imported books; remove some from the shelf, or wait if the message names a time limit.",
        ),
        Advice::WeReadWait => Some("Wait a while before importing again."),
        Advice::WeReadCheckFile => {
            Some("Check that the file opens in an ebook reader, or convert it to EPUB.")
        }
        Advice::WeReadShrinkFile => {
            Some("Convert a large TXT file to EPUB, or compress or split the book.")
        }
    }
}

#[cfg(test)]
mod tests {
    use zlib_app::AppError;
    use zlib_domain::{DomainError, RemoteError, UnreachableKind};

    use super::*;

    #[test]
    fn adds_doctor_hint_when_the_mirror_is_blocked() {
        let err = anyhow::Error::new(AppError::Remote(RemoteError::BotProtection {
            status_code: 513,
            url: "https://z-lib.gd/eapi/book/search".to_string(),
        }));
        assert!(format_cli_error(&err).contains("zlib doctor"));
    }

    #[test]
    fn adds_doctor_hint_when_the_domain_is_not_allowed() {
        let err = anyhow::Error::new(AppError::Remote(RemoteError::Domain(
            DomainError::DomainNotAllowed("evil.example".to_string()),
        )));
        assert!(format_cli_error(&err).contains("zlib doctor"));
    }

    #[test]
    fn a_connection_failure_gets_no_extra_hint_whatever_its_kind() {
        // 命令行对连接失败不追加提示（错误本身的文案已经带着主机和原因）；
        // 不能因为连接失败的原因不同，就有的有提示、有的没有。
        for kind in [
            UnreachableKind::Timeout,
            UnreachableKind::HandshakeTimeout,
            UnreachableKind::Dns,
            UnreachableKind::Other,
        ] {
            let err = anyhow::Error::new(AppError::Remote(RemoteError::Unreachable {
                host: "z-lib.gd".to_string(),
                kind,
                message: "error sending request".to_string(),
                detail: "connection refused".to_string(),
            }));
            assert_eq!(format_cli_error(&err), err.to_string(), "{kind:?}");
        }
    }

    #[test]
    fn leaves_unrelated_errors_unchanged() {
        let err = anyhow::Error::new(AppError::Remote(RemoteError::NotLoggedIn));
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
    fn still_finds_the_advice_when_the_error_was_wrapped_with_context() {
        // 调用点用 `.context("…")` 给错误加了一层说明：建议必须照样能被找到，
        // 并且提示前面展示的是产生建议的那一层（原始错误）的文案，而不是这句 context。
        let err = anyhow::Error::new(AppError::Remote(RemoteError::BotProtection {
            status_code: 513,
            url: "https://z-lib.gd/eapi/book/search".to_string(),
        }))
        .context("while searching");
        let formatted = format_cli_error(&err);
        assert!(formatted.contains("zlib doctor"), "{formatted}");
        assert!(formatted.contains("anti-bot protection"), "{formatted}");
    }

    #[test]
    fn errors_whose_advice_has_no_cli_hint_are_printed_unchanged() {
        // 会话过期：错误自己的文案已经说了要重新登录，命令行不再追加一句。
        let err = anyhow::Error::new(AppError::Remote(RemoteError::SessionExpired));
        assert_eq!(format_cli_error(&err), err.to_string());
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
