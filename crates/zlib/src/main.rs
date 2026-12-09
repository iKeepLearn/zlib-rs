//! `zlib`：唯一的可执行文件。
//!
//! 它是整个项目的**组装点**，自己不含任何业务逻辑：
//!
//! ```text
//! zlib search dune     命令行前端（zlib-cli）：一次性、可脚本化的命令
//! zlib tui             终端界面前端（zlib-tui）
//! zlib mcp             MCP 服务器前端（zlib-mcp）：给 Claude Code、Codex 这类 agent 用
//! ```
//!
//! 三个前端各自是一个库，彼此不能依赖（共享的逻辑只放在 `zlib-app`）；只有这个 crate
//! 把它们接到同一棵命令树上，所以依赖方向仍然是单向的：`zlib` → 前端 → `zlib-app` → `zlib-core`。
//!
//! # 入口里的几个顺序约束
//!
//! 1. **先解析参数，再做别的**。`--help`、`--version`、用法错误由 clap 处理并退出，
//!    不会碰终端、日志、网络。
//! 2. **日志按子命令分别初始化**，不能在进程一启动就初始化：全局日志订阅者只能装一次，
//!    而 `zlib mcp` 的 stdout 是协议通道（日志必须写 stderr 且级别由它自己的参数决定）、
//!    `zlib tui` 占着终端。
//! 3. **运行时在这里创建、在这里用 `shutdown_timeout` 收尾**：被中止的域名探测里 DNS 解析
//!    线程无法取消，tokio 默认在运行时 drop 时无限等待它们——DNS 慢时按 Ctrl+C 之后进程会"卡住"。
//!
//! 对应 Go 版本"只有入口可以退出进程"的规则：整个项目里只有这个文件决定退出码。

use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(
    name = "zlib",
    version = zlib_core::VERSION,
    about = "Search, download, and send Z-Library books to Kindle or WeRead; look up and edit e-book metadata. \
             `zlib tui` opens the interactive interface; `zlib mcp` serves AI agents over MCP."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 命令行前端的全部命令（login、search、download……），原样展开成顶层子命令。
    #[command(flatten)]
    Cli(zlib_cli::Command),
    /// Open the interactive terminal interface.
    ///
    /// Search, browse your favorites and download history, and download books. The saved
    /// session from `zlib login` is used; without one a login form is shown.
    /// Covers are shown beside the selected book; set ZLIB_COVERS=off to turn them off.
    Tui,
    /// Run a Model Context Protocol (MCP) server over stdio.
    ///
    /// For Claude Code, Codex and other agents. Uses the session saved by `zlib login`
    /// (never ask the agent for your password). Use --read-only / --allowed-dir to limit
    /// what the agent can do. Every flag can also be set with a ZLIB_MCP_* environment variable.
    Mcp(zlib_mcp::McpArgs),
}

fn main() -> ExitCode {
    // 先解析：--help / --version / 用法错误在这里处理并退出（退出码 0 或 2），
    // 此时还没有碰终端、日志或网络。
    let cli = Cli::parse();

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("zlib: cannot start the async runtime: {err}");
            return ExitCode::from(1);
        }
    };
    let code = runtime.block_on(dispatch(cli.command));
    // 不等仍在进行的阻塞任务（见文件头第 3 条）。
    runtime.shutdown_timeout(Duration::from_millis(250));
    code
}

/// 把子命令交给对应的前端，并把它的结果翻译成退出码。
async fn dispatch(command: Command) -> ExitCode {
    match command {
        Command::Cli(command) => {
            zlib_cli::init_tracing();
            match zlib_cli::run_command(command).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("✗ Error: {}", zlib_cli::format_cli_error(&err));
                    ExitCode::from(1)
                }
            }
        }
        // 终端界面不初始化日志：它占着终端，stderr 上的日志会画花界面。
        Command::Tui => match zlib_tui::run().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("zlib tui: {err:#}");
                ExitCode::from(1)
            }
        },
        // MCP 自己按 `--log-level` 初始化日志（只写 stderr）。
        Command::Mcp(args) => match zlib_mcp::run(args).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("zlib mcp: {err}");
                ExitCode::from(err.exit_code())
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("zlib").chain(args.iter().copied()))
    }

    #[test]
    fn the_merged_command_tree_is_well_formed() {
        // clap 自带的一致性检查：子命令重名、参数冲突、快捷键重复等会在这里 panic。
        // 把三个前端的命令合到一起时，最容易出的就是 `tui` / `mcp` 和某个已有命令重名。
        Cli::command().debug_assert();
    }

    #[test]
    fn tui_and_mcp_are_top_level_subcommands() {
        assert!(matches!(parse(&["tui"]).unwrap().command, Command::Tui));
        assert!(matches!(parse(&["mcp"]).unwrap().command, Command::Mcp(_)));
    }

    #[test]
    fn existing_cli_commands_still_parse_at_the_top_level() {
        // 合并之前 `zlib search dune` 是怎么写的，现在还是怎么写。
        assert!(matches!(
            parse(&["search", "dune"]).unwrap().command,
            Command::Cli(zlib_cli::Command::Search { .. })
        ));
        assert!(matches!(
            parse(&["logout"]).unwrap().command,
            Command::Cli(zlib_cli::Command::Logout)
        ));
    }

    #[test]
    fn mcp_flags_are_parsed_by_the_mcp_frontend() {
        assert!(
            parse(&[
                "mcp",
                "--read-only",
                "--allowed-dir",
                "/srv/books",
                "--log-level",
                "debug"
            ])
            .is_ok()
        );
        // 为按 Go 版本写的客户端配置保留的两个无效果参数。
        assert!(parse(&["mcp", "--disable-kindle", "--disable-metadata-edit"]).is_ok());
        assert!(parse(&["mcp", "--no-such-flag"]).is_err());
    }

    #[test]
    fn flags_do_not_leak_between_frontends() {
        // `--read-only` 是 mcp 的参数，不是 search / tui 的。
        assert!(parse(&["search", "dune", "--read-only"]).is_err());
        assert!(parse(&["tui", "--read-only"]).is_err());
    }

    #[test]
    fn a_bare_zlib_still_asks_for_a_subcommand() {
        let err = parse(&[])
            .err()
            .expect("must not start anything without a subcommand");
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    #[test]
    fn help_lists_every_frontend_in_one_place() {
        let help = Cli::command().render_long_help().to_string();
        for expected in [
            "login", "search", "download", "doctor", "weread", "meta", "tui", "mcp",
        ] {
            assert!(
                help.contains(expected),
                "`{expected}` is missing from `zlib --help`:\n{help}"
            );
        }
    }
}
