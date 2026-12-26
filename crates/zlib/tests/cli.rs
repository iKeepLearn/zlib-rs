//! 进程级测试：合并之后的 `zlib` 命令树作为一个整体是否正常。
//!
//! 只验证"接线"——每个前端内部的行为各自的 crate 里有测试。这里关心的是：三个前端真的
//! 被接到了同一个二进制上，`--help` / `--version` / 退出码符合预期，`zlib tui` 不会在
//! 没有终端时把东西写得到处都是。
//!
//! 子进程的环境被清空，`HOME` 指向临时目录（会话文件在 `$HOME/.config/zlib`），
//! 所以永远是"未登录"，不联网，不碰本机的真实会话。
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_zlib");

fn run(args: &[&str]) -> Output {
    let cwd = tempfile::tempdir().unwrap();
    run_in(cwd.path(), args, &[])
}

/// 在指定工作目录、额外环境变量下运行 `zlib`；`HOME` 永远指向一个新的临时目录。
fn run_in(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(BIN);
    command
        .current_dir(cwd)
        .args(args)
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("xdg"))
        // stdin 给 null：任何意外地想读输入的子命令都会立刻读到 EOF，而不是让测试挂住。
        .stdin(Stdio::null());
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().expect("failed to start zlib")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn help_lists_the_command_line_commands_together_with_tui_and_mcp() {
    let out = run(&["--help"]);
    assert!(out.status.success());
    let help = text(&out.stdout);
    for expected in [
        "login", "search", "download", "doctor", "update", "tui", "mcp",
    ] {
        assert!(
            help.contains(expected),
            "`{expected}` missing from --help:\n{help}"
        );
    }
}

#[test]
fn subcommand_help_describes_the_flags_of_the_right_frontend() {
    let mcp = text(&run(&["mcp", "--help"]).stdout);
    for flag in [
        "--read-only",
        "--allowed-dir",
        "--disable-download",
        "--log-level",
    ] {
        assert!(
            mcp.contains(flag),
            "{flag} missing from `zlib mcp --help`:\n{mcp}"
        );
    }
    // 无效果的兼容参数不应该出现在帮助里。
    assert!(!mcp.contains("--disable-kindle"), "{mcp}");

    let search = text(&run(&["search", "--help"]).stdout);
    assert!(search.contains("--json"), "{search}");
    assert!(
        !search.contains("--read-only"),
        "mcp flags must not leak into search:\n{search}"
    );

    let update = text(&run(&["update", "--help"]).stdout);
    assert!(update.contains("--check"), "{update}");
    assert!(
        update.contains("SHA256SUMS.txt"),
        "update --help should explain integrity checking:\n{update}"
    );
}

#[test]
fn version_is_reported_once_for_the_whole_binary() {
    let out = run(&["--version"]);
    assert!(out.status.success());
    assert_eq!(
        text(&out.stdout).trim(),
        format!("zlib {}", env!("CARGO_PKG_VERSION"))
    );
    // 子命令没有自己的 --version：合并之后只有一个版本。
    assert!(!run(&["mcp", "--version"]).status.success());
}

#[test]
fn a_bare_zlib_prints_usage_and_exits_with_2_without_starting_anything() {
    let out = run(&[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty(), "usage goes to stderr, not stdout");
    let err = text(&out.stderr);
    assert!(
        err.contains("Usage") && err.contains("tui") && err.contains("mcp"),
        "{err}"
    );
}

#[test]
fn unknown_subcommands_are_rejected_with_a_usage_error() {
    let out = run(&["nonsense"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("nonsense"));
}

#[test]
fn the_old_standalone_names_are_not_subcommand_aliases_of_each_other() {
    // `zlib-tui` / `zlib-mcp` 作为独立二进制已经不存在；`zlib zlib-tui` 不应该意外地能用。
    assert_eq!(run(&["zlib-tui"]).status.code(), Some(2));
    assert_eq!(run(&["zlib-mcp"]).status.code(), Some(2));
}

#[test]
fn dotenv_file_supplies_settings_and_real_environment_variables_take_precedence() {
    let cwd = tempfile::tempdir().unwrap();
    std::fs::write(cwd.path().join(".env"), "ZLIB_DOWNLOAD_DIR=/from-dotenv\n").unwrap();

    // `.env` 里的值进入了环境快照，`config show` 能看到它来自 ZLIB_DOWNLOAD_DIR。
    let out = run_in(cwd.path(), &["config", "show"], &[]);
    assert!(
        out.status.success(),
        "config show failed: {}",
        text(&out.stderr)
    );
    let shown = text(&out.stdout);
    assert!(
        shown.contains("/from-dotenv (from ZLIB_DOWNLOAD_DIR)"),
        "{shown}"
    );

    // 进程环境里已经设置的同名变量优先，`.env` 不覆盖它。
    let out = run_in(
        cwd.path(),
        &["config", "show"],
        &[("ZLIB_DOWNLOAD_DIR", "/from-env")],
    );
    assert!(
        out.status.success(),
        "config show failed: {}",
        text(&out.stderr)
    );
    let shown = text(&out.stdout);
    assert!(
        shown.contains("/from-env (from ZLIB_DOWNLOAD_DIR)"),
        "{shown}"
    );
    assert!(!shown.contains("/from-dotenv"), "{shown}");
}

#[test]
fn command_line_commands_still_report_errors_the_way_they_used_to() {
    // 没有会话：命令行前端的错误格式（"✗ Error: …"）和退出码 1 没有变。
    let out = run(&["profile"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.starts_with("✗ Error: "), "{err}");
    assert!(err.to_lowercase().contains("not logged in"), "{err}");
}
