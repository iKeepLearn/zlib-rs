//! 进程级端到端测试：真的启动 `zlib mcp`，通过管道说 JSON-RPC。
//!
//! `zlib-mcp` 里的单元测试用内存管道覆盖了协议逻辑；这里补的是只有真进程才能
//! 验证的东西（现在它们是通过合并后的 `zlib` 二进制验证的，所以顺带验证了启动器的
//! 接线：先解析参数、不提前初始化日志、退出码映射）：
//! - **stdout 上只有协议消息**（日志、启动信息一个字节都不能漏到 stdout）；
//! - 命令行参数和 `ZLIB_MCP_*` 环境变量真的接到了策略上；
//! - 启动参数错误时的退出码和提示；
//! - `--allowed-dir` 在整条链路上真的拦住了越界目录。
//!
//! 全部**不联网、不依赖本机登录态**：子进程的环境被清空，`HOME` 指向临时目录
//! （会话文件在 `$HOME/.config/zlib`），所以永远是"未登录"。依赖 `HOME` 的约定，
//! 因此只在 Unix 上运行。
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_zlib");

fn command(args: &[&str], env: &[(&str, &str)], home: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    // 所有参数都接在 `mcp` 子命令后面。
    cmd.arg("mcp")
        .args(args)
        // 清空环境：本机的 ZLIB_DOMAIN / ZLIB_PROXY / ZLIB_DOWNLOAD_DIR 等不能影响测试。
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

/// 一个正在运行的服务端进程。
struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    _home: tempfile::TempDir,
}

impl Running {
    fn start(args: &[&str], env: &[(&str, &str)]) -> Self {
        let home = tempfile::tempdir().unwrap();
        let mut child = command(args, env, home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start `zlib mcp`");

        // 用线程读 stdout，这样等不到响应时是"超时失败"而不是整个测试挂死。
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let stdin = child.stdin.take();
        Self {
            child,
            stdin,
            lines,
            _home: home,
        }
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("stdin already closed");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    /// 收下一条出站消息。每一行都必须是合法 JSON——stdout 上混进任何别的东西，
    /// 这里就会失败。
    fn recv(&self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(20))
            .expect("timed out waiting for a line on stdout");
        serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("stdout carried a non-JSON line ({e}): {line:?}"))
    }

    fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let message = self.recv();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    fn initialize(&mut self) {
        let reply = self.request(
            1,
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "e2e", "version": "0" } }),
        );
        assert_eq!(reply["result"]["serverInfo"]["name"], "zlib");
        self.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    }

    fn tool_names(&mut self) -> Vec<String> {
        let reply = self.request(2, "tools/list", json!({}));
        reply["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn call(&mut self, id: i64, name: &str, arguments: Value) -> Value {
        self.request(
            id,
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    /// 关闭 stdin（客户端正常退出的方式），等进程退出，返回退出状态和 stderr。
    fn finish(mut self) -> (ExitStatus, String) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (status, stderr)
    }
}

#[test]
fn a_real_process_completes_the_handshake_lists_tools_and_exits_cleanly_on_eof() {
    let mut server = Running::start(&[], &[]);
    server.initialize();

    let names = server.tool_names();
    assert_eq!(names.len(), 11, "{names:?}");
    for expected in [
        "search_books",
        "get_book",
        "download_book",
        "import_to_weread",
        "check_domains",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing {expected}: {names:?}"
        );
    }

    assert_eq!(server.request(3, "ping", json!({}))["result"], json!({}));

    let (status, _stderr) = server.finish();
    assert!(
        status.success(),
        "server should exit 0 when the client closes stdin: {status:?}"
    );
}

#[test]
fn without_a_session_tools_say_to_ask_the_user_to_log_in() {
    let mut server = Running::start(&[], &[]);
    server.initialize();

    let reply = server.call(3, "search_books", json!({ "query": "dune" }));
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    // 要让 agent 去找用户登录，而不是去向用户要密码。
    assert!(
        text.contains("not logged in") && text.contains("zlib login"),
        "{text}"
    );
    assert!(text.contains("Ask the user"), "{text}");

    let (status, _) = server.finish();
    assert!(status.success());
}

#[test]
fn stdout_stays_protocol_only_even_with_debug_logging_and_arguments_are_never_logged() {
    let mut server = Running::start(&["--log-level", "debug"], &[]);
    server.initialize();
    // 查询词是个很容易在日志里认出来的字符串。
    let secret_query = "very-secret-search-term-8271";
    let reply = server.call(3, "search_books", json!({ "query": secret_query }));
    assert_eq!(reply["result"]["isError"], true);

    // `recv` 已经保证了到目前为止 stdout 的每一行都是 JSON；
    // 这里再确认日志确实写到了 stderr，且没有带上参数。
    let (status, stderr) = server.finish();
    assert!(status.success());
    assert!(
        stderr.contains("tool returned an error"),
        "expected a log line on stderr, got: {stderr:?}"
    );
    assert!(
        !stderr.contains(secret_query),
        "tool arguments must never be logged: {stderr:?}"
    );
}

#[test]
fn the_read_only_flag_and_the_environment_variable_both_hide_the_write_tools() {
    for (args, env) in [
        (&["--read-only"][..], &[][..]),
        (&[][..], &[("ZLIB_MCP_READ_ONLY", "1")][..]),
    ] {
        let mut server = Running::start(args, env);
        server.initialize();
        let names = server.tool_names();
        assert_eq!(names.len(), 8, "args={args:?} env={env:?}: {names:?}");
        for writer in [
            "download_book",
            "delete_download_history",
            "import_to_weread",
        ] {
            assert!(
                !names.iter().any(|n| n == writer),
                "{writer} leaked with args={args:?} env={env:?}"
            );
        }
        server.finish();
    }
}

#[test]
fn allowed_dir_blocks_a_download_directory_outside_it_before_any_network_request() {
    let allowed = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();

    let mut server = Running::start(&["--allowed-dir", allowed.path().to_str().unwrap()], &[]);
    server.initialize();
    let reply = server.call(
        3,
        "download_book",
        json!({ "id": "1:abc", "dir": outside.path().to_str().unwrap() }),
    );

    assert_eq!(reply["result"]["isError"], true, "{reply}");
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    // 报的是目录越界，而不是"未登录"——说明目录检查发生在加载登录态/联网之前。
    assert!(text.contains("outside the allowed directory"), "{text}");
    assert_eq!(
        std::fs::read_dir(outside.path()).unwrap().count(),
        0,
        "nothing may be created outside"
    );
    server.finish();
}

#[test]
fn startup_mistakes_exit_with_code_two_and_say_what_was_wrong() {
    let home = tempfile::tempdir().unwrap();
    // (命令行参数, 环境变量, stderr 里应该出现的文字)
    type Case<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)], &'a str);
    let cases: [Case; 4] = [
        (
            &["--allowed-dir", "/definitely/not/a/real/dir"],
            &[],
            "allowed directory",
        ),
        (&["--log-level", "loud"], &[], "--log-level"),
        (
            &[],
            &[("ZLIB_MCP_READ_ONLY", "maybe")],
            "ZLIB_MCP_READ_ONLY",
        ),
        (&["--no-such-flag"], &[], "--no-such-flag"),
    ];
    for (args, env, expected) in cases {
        // stdin 给 null：万一启动意外成功，它读到 EOF 会立刻退出（退出码 0），断言会清楚地失败。
        let output = command(args, env, home.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(2),
            "args={args:?} env={env:?}: {stderr}"
        );
        assert!(
            stderr.contains(expected),
            "args={args:?}: expected {expected:?} in {stderr:?}"
        );
        // 启动失败时 stdout 也必须是空的。
        assert!(
            output.stdout.is_empty(),
            "stdout must stay empty on startup failure"
        );
    }
}

#[test]
fn go_era_flags_still_start_the_server() {
    let mut server = Running::start(&["--disable-kindle", "--disable-metadata-edit"], &[]);
    server.initialize();
    assert_eq!(server.tool_names().len(), 11);
    server.finish();
}
