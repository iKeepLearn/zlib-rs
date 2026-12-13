//! 进程环境的一份只读快照。
//!
//! # 为什么需要快照
//!
//! 以前读环境变量的地方散落在各层：`ClientBuilder::default` 读 `ZLIB_PROXY` 和
//! `ZLIB_DOWNLOAD_RETRIES`，封面读一串代理变量，`SettingsService` 读主题、下载目录、封面开关，
//! TUI 的设置页又读了一遍 `ZLIB_DOWNLOAD_DIR`，只为显示"被环境变量覆盖"的标签。
//! 同一个变量被不同的人用不同的规则解释（有的 trim、有的不 trim；有的把空串当未设置，
//! 有的不当），而且一个库的构造函数偷偷读环境，调用方看不出来，测试也会被开发机的环境污染。
//!
//! 现在的约定是：**只有启动器读一次进程环境**，把结果做成 [`EnvSnapshot`] 往下传；
//! 其余所有代码只认这份快照。这个 crate 自己**从不调用 `std::env`**——由调用方把
//! 环境变量以键值对的形式交进来，所以测试里随手构造一份快照就行，不用动进程环境。
//!
//! # 快照里有什么
//!
//! 只保留三类变量：以 `ZLIB_` 开头的、标准代理变量，和 `RUST_LOG`。其余（`PATH`、各种 token……）
//! 一律丢弃——这样快照可以放心 `Debug` 打印，也不会因为长期持有而把无关的机密带进日志。
//! 按前缀而不是按具体名字过滤，是为了让 MCP 自己的 `ZLIB_MCP_*` 变量也能随快照传下去，
//! 而这个 crate 不需要知道它们的名字。
//!
//! 值在存入时就已经 trim；trim 之后为空的变量等同于**没有设置**。这条规则只在这里写一次。

use std::collections::BTreeMap;
use std::fmt;

/// 主题名（覆盖 `config.json` 里保存的偏好）。
pub const ENV_THEME: &str = "ZLIB_THEME";
/// 默认下载目录（覆盖 `config.json`）。
pub const ENV_DOWNLOAD_DIR: &str = "ZLIB_DOWNLOAD_DIR";
/// 终端界面是否显示封面；只有明确写了"关"的值才关闭。
pub const ENV_COVERS: &str = "ZLIB_COVERS";
/// 下载失败后的重试次数。
pub const ENV_DOWNLOAD_RETRIES: &str = "ZLIB_DOWNLOAD_RETRIES";
/// 显式指定的代理，只用于本程序自己的请求。
pub const ENV_PROXY: &str = "ZLIB_PROXY";
/// 日志过滤指令（`tracing` 的 `EnvFilter` 语法）。由启动器取出后交给命令行的日志初始化——
/// 这样连日志库也不用自己去读进程环境。
pub const ENV_RUST_LOG: &str = "RUST_LOG";

/// 标准代理变量（含小写形式）。reqwest 自己也会读这些变量，这里只负责**检测**它们是否存在，
/// 用来决定封面是否要装 DNS 拦截（见 `proxy` 模块）。`NO_PROXY` 刻意不在其中：
/// 它只影响"哪些主机不走代理"，不影响"是否配置了代理"。
pub const STANDARD_PROXY_VARS: [&str; 6] = [
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// 这个变量名是不是快照关心的。
fn is_relevant(name: &str) -> bool {
    name.starts_with("ZLIB_") || name == ENV_RUST_LOG || STANDARD_PROXY_VARS.contains(&name)
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct EnvSnapshot {
    /// 变量名 -> 已 trim 的非空值。
    vars: BTreeMap<String, String>,
}

impl EnvSnapshot {
    /// 空快照：什么都没设置。测试里最常用的起点。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 从键值对构造，只保留相关变量，值 trim 后为空的丢弃。
    ///
    /// 启动器这样调用：把 `std::env::vars_os()` 逐项 `to_string_lossy()` 之后传进来。
    /// 不要用 `std::env::vars()`——遇到非 UTF-8 的环境变量它会 panic，而一个与本程序无关的
    /// 变量不该让整个程序启动失败。
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let mut vars = BTreeMap::new();
        for (name, value) in pairs {
            let (name, value) = (name.as_ref(), value.as_ref().trim());
            if is_relevant(name) && !value.is_empty() {
                vars.insert(name.to_string(), value.to_string());
            }
        }
        Self { vars }
    }

    /// 变量的值（已 trim）。没设置、或只有空白，都返回 `None`。
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str)
    }
}

/// 只打印变量**名**，不打印值：`ZLIB_PROXY` 的值里可能带着代理的账号密码。
impl fmt::Debug for EnvSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvSnapshot")
            .field("names", &self.vars.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(pairs: &[(&str, &str)]) -> EnvSnapshot {
        EnvSnapshot::from_pairs(pairs.iter().copied())
    }

    #[test]
    fn values_are_trimmed_and_blank_values_count_as_unset() {
        let env = snapshot(&[
            (ENV_THEME, "  dark  "),
            (ENV_DOWNLOAD_DIR, "   "),
            (ENV_COVERS, ""),
        ]);
        assert_eq!(env.get(ENV_THEME), Some("dark"));
        assert_eq!(env.get(ENV_DOWNLOAD_DIR), None);
        assert_eq!(env.get(ENV_COVERS), None);
    }

    #[test]
    fn only_the_variables_the_program_uses_are_kept() {
        let env = snapshot(&[
            ("PATH", "/usr/bin"),
            ("SECRET_TOKEN", "abc123"),
            ("NO_PROXY", "localhost"),
            ("ZLIB_MCP_READ_ONLY", "1"),
            ("ZLIB_THEME", "dark"),
            ("RUST_LOG", "zlib=debug"),
            ("http_proxy", "http://127.0.0.1:7890"),
        ]);
        // `RUST_LOG` 由启动器取出，交给日志初始化；快照里带着它，日志库就不必自己读进程环境。
        assert_eq!(env.get("RUST_LOG"), Some("zlib=debug"));
        assert_eq!(env.get("PATH"), None);
        assert_eq!(env.get("SECRET_TOKEN"), None);
        assert_eq!(env.get("NO_PROXY"), None);
        // 前缀过滤让 MCP 自己的变量也能随快照传下去，而这个 crate 不需要知道它们的名字。
        assert_eq!(env.get("ZLIB_MCP_READ_ONLY"), Some("1"));
        assert_eq!(env.get("ZLIB_THEME"), Some("dark"));
        assert_eq!(env.get("http_proxy"), Some("http://127.0.0.1:7890"));
    }

    #[test]
    fn variable_names_are_matched_exactly_not_case_insensitively() {
        // `ALL_PROXY` 和 `all_proxy` 是两个不同的变量；`zlib_theme` 不是我们的变量。
        let env = snapshot(&[("zlib_theme", "dark"), ("all_proxy", "x")]);
        assert_eq!(env.get("ZLIB_THEME"), None);
        assert_eq!(env.get("all_proxy"), Some("x"));
        assert_eq!(env.get("ALL_PROXY"), None);
    }

    #[test]
    fn debug_output_shows_names_but_never_values() {
        let env = snapshot(&[
            (ENV_PROXY, "http://user:hunter2@127.0.0.1:7890"),
            ("SECRET_TOKEN", "abc123"),
        ]);
        let printed = format!("{env:?}");
        assert!(printed.contains(ENV_PROXY), "{printed}");
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(!printed.contains("abc123"), "{printed}");
        assert!(!printed.contains("SECRET_TOKEN"), "{printed}");
    }

    #[test]
    fn an_empty_snapshot_has_nothing_set() {
        let env = EnvSnapshot::empty();
        assert_eq!(env.get(ENV_PROXY), None);
        assert_eq!(env, EnvSnapshot::from_pairs(Vec::<(String, String)>::new()));
    }
}
