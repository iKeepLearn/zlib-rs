//! `zlib-mcp`：通过 stdio 提供 MCP 服务，给 Claude Code、Codex 这类 agent 用。
//!
//! 只依赖 `zlib-app`（和领域类型 `zlib-core`），**不依赖** `zlib-cli` / `zlib-tui`
//! ——三个前端是兄弟关系，这由 `zlib-guard` 的架构测试强制。Go 版本里 MCP 直接复用
//! CLI 包的内部函数，这里通过 `zlib-app` 的用例层把这层耦合切断了。

mod args;
mod output;
mod policy;
mod protocol;
mod tools;

use std::process::ExitCode;

use clap::Parser;
use tracing::level_filters::LevelFilter;

use crate::policy::{Policy, resolve_allowed_dir};

/// 命令行参数。每个都可以用 `ZLIB_MCP_<参数名大写，横线换下划线>` 环境变量设置
/// （例如 `ZLIB_MCP_READ_ONLY=1`），给只能配置环境变量、不能配置参数的客户端用。
#[derive(Parser, Debug)]
#[command(name = "zlib-mcp", version = zlib_core::VERSION, about = "Run a Model Context Protocol server over stdio for Z-Library")]
struct Cli {
    /// Expose only read-only tools (disable download, history delete and WeRead import).
    #[arg(long)]
    read_only: bool,
    /// Disable book downloads.
    #[arg(long)]
    disable_download: bool,
    /// Disable remote history deletion.
    #[arg(long)]
    disable_history_delete: bool,
    /// Disable WeRead import, including import after a download.
    #[arg(long)]
    disable_weread: bool,
    /// Confine downloads and WeRead imports to this directory.
    #[arg(long, value_name = "DIR")]
    allowed_dir: Option<String>,
    /// Log level for stderr: off, error, warn, info or debug (default: warn).
    #[arg(long, value_name = "LEVEL")]
    log_level: Option<String>,

    // 下面两个对应 Go 版本里还没迁移的功能（Kindle 投递、元数据写入）。接受它们但什么也不做：
    // 这些功能在这个版本里本来就不存在，等同于"已禁用"；接受下来是为了让按 Go 版本写好的
    // 客户端配置（带着这两个参数）换成这个二进制后不会因为"未知参数"而启动失败。
    #[arg(long = "disable-kindle", hide = true)]
    _disable_kindle: bool,
    #[arg(long = "disable-metadata-edit", hide = true)]
    _disable_metadata_edit: bool,
}

/// 命令行和环境变量合并之后的最终设置。
#[derive(Debug, PartialEq)]
struct Settings {
    read_only: bool,
    disable_download: bool,
    disable_history_delete: bool,
    disable_weread: bool,
    allowed_dir: String,
    log_level: String,
}

/// 解析布尔环境变量。和 Go 版本的 pflag 一样接受 `1/t/true`、`0/f/false`，
/// 另外也接受 `yes/no/on/off`，因为客户端配置里这样写很常见。
fn parse_bool(raw: &str) -> Option<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "t" | "true" | "y" | "yes" | "on" => Some(true),
        "0" | "f" | "false" | "n" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl Settings {
    /// 合并规则（与 Go 版本 `applyMCPEnv` 一致）：
    /// - 命令行给了就用命令行的；
    /// - 否则看环境变量，**空值视为没设置**（客户端会为用户留空的配置项传一个空变量）；
    /// - 都没有就用默认。
    ///
    /// `env` 作为参数传入而不是直接读 `std::env`：测试不用去改进程环境
    /// （edition 2024 里 `set_var` 是 unsafe，而且会和并行测试互相干扰）。
    fn resolve(cli: &Cli, env: impl Fn(&str) -> Option<String>) -> Result<Settings, String> {
        let var = |flag: &str| -> Option<(String, String)> {
            let name = format!("ZLIB_MCP_{}", flag.to_ascii_uppercase().replace('-', "_"));
            let value = env(&name)?;
            let value = value.trim().to_string();
            (!value.is_empty()).then_some((name, value))
        };
        let flag = |on_cli: bool, name: &str| -> Result<bool, String> {
            if on_cli {
                return Ok(true);
            }
            match var(name) {
                None => Ok(false),
                Some((env_name, raw)) => parse_bool(&raw)
                    .ok_or_else(|| format!("{env_name}={raw:?}: expected true or false")),
            }
        };
        let text = |on_cli: &Option<String>, name: &str| -> Option<String> {
            on_cli.clone().or_else(|| var(name).map(|(_, value)| value))
        };

        Ok(Settings {
            read_only: flag(cli.read_only, "read-only")?,
            disable_download: flag(cli.disable_download, "disable-download")?,
            disable_history_delete: flag(cli.disable_history_delete, "disable-history-delete")?,
            disable_weread: flag(cli.disable_weread, "disable-weread")?,
            allowed_dir: text(&cli.allowed_dir, "allowed-dir").unwrap_or_default(),
            log_level: text(&cli.log_level, "log-level").unwrap_or_else(|| "warn".to_string()),
        })
    }
}

fn parse_log_level(raw: &str) -> Result<LevelFilter, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Ok(LevelFilter::OFF),
        "error" => Ok(LevelFilter::ERROR),
        "warn" | "" => Ok(LevelFilter::WARN),
        "info" => Ok(LevelFilter::INFO),
        "debug" => Ok(LevelFilter::DEBUG),
        other => Err(format!(
            "invalid --log-level {other:?} (use off, error, warn, info or debug)"
        )),
    }
}

/// 启动前的所有"用户给错了"类问题。和运行期错误分开，退出码不同（2 / 1）。
fn prepare() -> Result<Policy, String> {
    let cli = Cli::parse();
    let settings = Settings::resolve(&cli, |name| std::env::var(name).ok())?;
    let level = parse_log_level(&settings.log_level)?;
    let allowed_dir = resolve_allowed_dir(&settings.allowed_dir)?;

    // 日志只能写 stderr：stdout 是协议通道，多一个字节客户端就可能解析失败。
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(level)
        .init();

    Ok(Policy {
        read_only: settings.read_only,
        disable_download: settings.disable_download,
        disable_history_delete: settings.disable_history_delete,
        disable_weread: settings.disable_weread,
        allowed_dir,
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    let policy = match prepare() {
        Ok(policy) => policy,
        Err(message) => {
            eprintln!("zlib-mcp: {message}");
            return ExitCode::from(2);
        }
    };

    tracing::info!(version = zlib_core::VERSION, "starting MCP server on stdio");
    let served = tokio::select! {
        result = protocol::serve(tokio::io::stdin(), tokio::io::stdout(), policy) => result,
        // Ctrl-C / 终止信号：立刻退出，不等宽限期。
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("zlib-mcp: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cli(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("zlib-mcp").chain(args.iter().copied())).unwrap()
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn defaults_are_a_fully_open_server_that_logs_warnings() {
        let s = Settings::resolve(&cli(&[]), env(&[])).unwrap();
        assert_eq!(
            s,
            Settings {
                read_only: false,
                disable_download: false,
                disable_history_delete: false,
                disable_weread: false,
                allowed_dir: String::new(),
                log_level: "warn".into(),
            }
        );
    }

    #[test]
    fn environment_variables_set_flags_for_clients_that_cannot_pass_arguments() {
        let s = Settings::resolve(
            &cli(&[]),
            env(&[
                ("ZLIB_MCP_READ_ONLY", "1"),
                ("ZLIB_MCP_DISABLE_HISTORY_DELETE", "true"),
                ("ZLIB_MCP_ALLOWED_DIR", "/srv/books"),
                ("ZLIB_MCP_LOG_LEVEL", "debug"),
            ]),
        )
        .unwrap();
        assert!(s.read_only && s.disable_history_delete);
        assert!(!s.disable_download);
        assert_eq!(s.allowed_dir, "/srv/books");
        assert_eq!(s.log_level, "debug");
    }

    #[test]
    fn a_command_line_value_wins_over_the_environment() {
        let s = Settings::resolve(
            &cli(&["--allowed-dir", "/from/cli", "--log-level", "info"]),
            env(&[
                ("ZLIB_MCP_ALLOWED_DIR", "/from/env"),
                ("ZLIB_MCP_LOG_LEVEL", "debug"),
            ]),
        )
        .unwrap();
        assert_eq!(s.allowed_dir, "/from/cli");
        assert_eq!(s.log_level, "info");
    }

    #[test]
    fn an_empty_variable_counts_as_unset_because_clients_pass_one_for_blank_settings() {
        let s = Settings::resolve(
            &cli(&[]),
            env(&[
                ("ZLIB_MCP_READ_ONLY", ""),
                ("ZLIB_MCP_ALLOWED_DIR", "  "),
                ("ZLIB_MCP_LOG_LEVEL", ""),
            ]),
        )
        .unwrap();
        assert!(!s.read_only);
        assert_eq!(s.allowed_dir, "");
        assert_eq!(s.log_level, "warn");
    }

    #[test]
    fn a_false_environment_value_does_not_turn_a_switch_on() {
        let s = Settings::resolve(&cli(&[]), env(&[("ZLIB_MCP_READ_ONLY", "false")])).unwrap();
        assert!(!s.read_only);
    }

    #[test]
    fn a_garbled_boolean_is_a_startup_error_that_names_the_variable() {
        let err =
            Settings::resolve(&cli(&[]), env(&[("ZLIB_MCP_READ_ONLY", "maybe")])).unwrap_err();
        assert!(
            err.contains("ZLIB_MCP_READ_ONLY") && err.contains("maybe"),
            "{err}"
        );
    }

    #[test]
    fn a_flag_given_on_the_command_line_cannot_be_turned_off_by_the_environment() {
        // 命令行优先：安全开关一旦在参数里打开，环境里写 false 也关不掉。
        let s = Settings::resolve(
            &cli(&["--read-only"]),
            env(&[("ZLIB_MCP_READ_ONLY", "false")]),
        )
        .unwrap();
        assert!(s.read_only);
    }

    #[test]
    fn go_era_flags_for_unmigrated_features_are_still_accepted() {
        // 按 Go 版本写的客户端配置不能因为这两个参数而启动失败。
        assert!(
            Cli::try_parse_from(["zlib-mcp", "--disable-kindle", "--disable-metadata-edit"])
                .is_ok()
        );
    }

    #[test]
    fn unknown_flags_are_still_rejected() {
        assert!(Cli::try_parse_from(["zlib-mcp", "--no-such-flag"]).is_err());
    }

    #[test]
    fn log_levels_parse_and_reject_typos() {
        assert_eq!(parse_log_level("OFF").unwrap(), LevelFilter::OFF);
        assert_eq!(parse_log_level("Debug").unwrap(), LevelFilter::DEBUG);
        assert_eq!(parse_log_level("").unwrap(), LevelFilter::WARN);
        let err = parse_log_level("verbose").unwrap_err();
        assert!(
            err.contains("verbose") && err.contains("off, error, warn, info or debug"),
            "{err}"
        );
    }

    #[test]
    fn booleans_accept_the_usual_spellings() {
        for yes in ["1", "t", "TRUE", "yes", "On"] {
            assert_eq!(parse_bool(yes), Some(true), "{yes}");
        }
        for no in ["0", "f", "False", "no", "OFF"] {
            assert_eq!(parse_bool(no), Some(false), "{no}");
        }
        assert_eq!(parse_bool("2"), None);
    }
}
