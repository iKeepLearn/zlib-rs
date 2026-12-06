//! cargo-xtask：对应 Go 版本 `Makefile` + `scripts/check.sh` 的职责。
//! Rust 生态惯例是不依赖 make/shell，用一个普通的 `cargo run -p xtask -- <cmd>`
//! 承担本地与 CI 共用的检查流程，天然跨平台（不需要 sh 脚本在 Windows 上的
//! 兼容处理）。
//!
//! 用法：
//!   cargo xtask check      # 等价于 Go 版本的 `make check` / pre-commit 钩子
//!   cargo xtask fmt        # gofmt 等价物 -> cargo fmt
//!
//! 需要在 workspace 根 `.cargo/config.toml` 里设置别名：
//!   [alias]
//!   xtask = "run -p xtask --"

use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check") => run_check(),
        Some("fmt") => run(&["fmt", "--", "--check"]),
        _ => {
            eprintln!("usage: cargo xtask <check|fmt>");
            ExitCode::FAILURE
        }
    }
}

fn run_check() -> ExitCode {
    // 对应 scripts/check.sh 的流水线：fmt -> clippy -> test -> audit。
    let steps: &[(&str, &[&str])] = &[
        ("cargo fmt --check", &["fmt", "--", "--check"]),
        (
            "cargo clippy",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        ),
        ("cargo test", &["test", "--workspace"]),
        // cargo-deny 对应 Go 版本的 govulncheck + 许可证/重复依赖检查，需要
        // `cargo install cargo-deny` 并在仓库根放置 deny.toml。
        ("cargo deny check", &["deny", "check"]),
    ];

    for (label, cmd_args) in steps {
        println!("==> {label}");
        if run(cmd_args) != ExitCode::SUCCESS {
            eprintln!("xtask check: {label} failed");
            return ExitCode::FAILURE;
        }
    }
    println!("\nAll checks passed.");
    ExitCode::SUCCESS
}

fn run(args: &[&str]) -> ExitCode {
    let status = Command::new("cargo").args(args).status();
    match status {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}
