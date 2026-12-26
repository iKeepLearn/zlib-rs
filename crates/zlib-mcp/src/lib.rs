//! MCP 服务器（库）：通过 stdio 提供 MCP 服务，给 Claude Code、Codex 这类 agent 用。
//! 可执行文件是 `crates/zlib` 里的 `zlib`，用 `zlib mcp` 启动。
//!
//! 只依赖 `zlib-app` 和纯领域层 `zlib-domain`（不依赖 HTTP 适配器 `zlib-eapi`），**不依赖**
//! `zlib-cli` / `zlib-tui` ——三个前端是兄弟关系，这由 `zlib-guard` 的架构测试强制。Go 版本里 MCP 直接复用
//! CLI 包的内部函数，这里通过 `zlib-app` 的用例层把这层耦合切断了。
//!
//! **stdout 是协议通道**：从启动器进入这个库之前，进程不能向 stdout 写任何东西
//! （所以启动器要先解析参数、再决定初始化哪套日志，见 `crates/zlib/src/main.rs`）。

mod args;
mod output;
mod policy;
mod protocol;
mod tools;

use std::fmt;

use tracing::level_filters::LevelFilter;
use zlib_app::AppContext;

use crate::policy::{Policy, resolve_allowed_dir};

/// `zlib mcp` 的命令行参数。每个都可以用 `ZLIB_MCP_<参数名大写，横线换下划线>` 环境变量设置
/// （例如 `ZLIB_MCP_READ_ONLY=1`），给只能配置环境变量、不能配置参数的客户端用。
///
/// 用 `clap::Args` 而不是 `Parser`：它是被嵌进启动器命令树里的一个子命令，自己不解析 argv。
#[derive(clap::Args, Debug)]
pub struct McpArgs {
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
    fn resolve(cli: &McpArgs, env: impl Fn(&str) -> Option<String>) -> Result<Settings, String> {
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

/// 为什么失败。启动器据此决定退出码：用法错误是 2（和 clap 的参数错误一致），运行期错误是 1。
#[derive(Debug)]
pub enum RunError {
    /// 启动前就发现用户给错了：环境变量写错、`--allowed-dir` 不存在、日志级别拼错……
    Usage(String),
    /// 服务过程中 stdio 读写失败。
    Io(std::io::Error),
}

impl RunError {
    /// 建议的进程退出码。
    pub fn exit_code(&self) -> u8 {
        match self {
            RunError::Usage(_) => 2,
            RunError::Io(_) => 1,
        }
    }
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Usage(message) => f.write_str(message),
            RunError::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RunError {}

/// 启动前的所有"用户给错了"类问题，并初始化日志。
///
/// 环境变量取自应用上下文里的环境快照（启动器读一次，见 `zlib-config::EnvSnapshot`），
/// 家目录（`--allowed-dir ~/books` 里的 `~`）也取自上下文：这个 crate 不再自己读进程环境。
fn prepare(ctx: &AppContext, args: &McpArgs) -> Result<Policy, String> {
    let settings = Settings::resolve(args, |name| ctx.env().get(name).map(str::to_string))?;
    let level = parse_log_level(&settings.log_level)?;
    let allowed_dir = resolve_allowed_dir(ctx.home_dir(), &settings.allowed_dir)?;

    // 日志只能写 stderr：stdout 是协议通道，多一个字节客户端就可能解析失败。
    // `try_init`：已经有全局订阅者时（例如被别的程序嵌入）不 panic，沿用它。
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(level)
        .try_init();

    Ok(Policy {
        read_only: settings.read_only,
        disable_download: settings.disable_download,
        disable_history_delete: settings.disable_history_delete,
        disable_weread: settings.disable_weread,
        allowed_dir,
    })
}

/// 在 stdin / stdout 上提供 MCP 服务，直到客户端关闭输入或收到 Ctrl-C。
pub async fn run(ctx: &AppContext, args: McpArgs) -> Result<(), RunError> {
    let policy = prepare(ctx, &args).map_err(RunError::Usage)?;

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "starting MCP server on stdio"
    );
    tokio::select! {
        result = protocol::serve(tokio::io::stdin(), tokio::io::stdout(), policy, ctx.clone()) => result.map_err(RunError::Io),
        // Ctrl-C / 终止信号：立刻退出，不等宽限期。
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::collections::HashMap;

    /// `McpArgs` 自己不能解析 argv（它是嵌进启动器命令树的 `Args`），测试里套一层 `Parser`。
    #[derive(Parser)]
    #[command(name = "zlib mcp")]
    struct Wrapper {
        #[command(flatten)]
        args: McpArgs,
    }

    fn parse(args: &[&str]) -> Result<McpArgs, clap::Error> {
        Wrapper::try_parse_from(std::iter::once("zlib mcp").chain(args.iter().copied()))
            .map(|w| w.args)
    }

    fn cli(args: &[&str]) -> McpArgs {
        parse(args).unwrap()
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
        assert!(parse(&["--disable-kindle", "--disable-metadata-edit"]).is_ok());
    }

    #[test]
    fn unknown_flags_are_still_rejected() {
        assert!(parse(&["--no-such-flag"]).is_err());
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

    #[test]
    fn usage_errors_exit_with_2_and_runtime_errors_with_1() {
        // 和 clap 自己的参数错误同一个退出码（2），脚本可以统一按"用法错误"处理。
        assert_eq!(RunError::Usage("bad".into()).exit_code(), 2);
        assert_eq!(
            RunError::Io(std::io::Error::other("pipe closed")).exit_code(),
            1
        );
        assert_eq!(RunError::Usage("bad flag".into()).to_string(), "bad flag");
    }

    #[test]
    fn a_bad_log_level_is_a_usage_error_before_anything_starts() {
        // 参数本身就能触发用法错误，且发生在日志初始化和读 stdin 之前。
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(root.path());
        let err = prepare(&ctx, &cli(&["--log-level", "loud"])).unwrap_err();
        assert!(err.contains("--log-level"), "{err}");
    }

    // ---- prepare：环境和家目录取自应用上下文，而不是进程 ---------------------------

    #[test]
    fn prepare_takes_the_environment_and_home_from_the_context_not_the_process() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("home").join("books")).unwrap();
        let ctx = AppContext::for_tests_with_env(
            root.path(),
            [
                ("ZLIB_MCP_READ_ONLY", "true"),
                ("ZLIB_MCP_ALLOWED_DIR", "~/books"),
            ],
        );

        let policy = prepare(&ctx, &cli(&[])).unwrap();

        assert!(policy.read_only);
        // `~` 展开成上下文里的家目录，并解开符号链接成真实路径。
        let expected = std::fs::canonicalize(root.path().join("home").join("books")).unwrap();
        assert_eq!(policy.allowed_dir, Some(expected));
    }

    #[test]
    fn prepare_reports_an_invalid_environment_value_by_name() {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests_with_env(root.path(), [("ZLIB_MCP_READ_ONLY", "maybe")]);
        let err = prepare(&ctx, &cli(&[])).unwrap_err();
        assert!(
            err.contains("ZLIB_MCP_READ_ONLY") && err.contains("maybe"),
            "{err}"
        );
    }

    #[test]
    fn prepare_ignores_variables_the_context_does_not_carry() {
        // 上下文里的环境快照只带 `ZLIB_*` 和代理变量；一个没有设置的开关就是默认值。
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(root.path());
        let policy = prepare(&ctx, &cli(&[])).unwrap();
        assert!(!policy.read_only && policy.allowed_dir.is_none());
    }
}
