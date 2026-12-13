//! 代理设置：显式指定的代理，以及"环境里是否配置了代理"。
//!
//! # 两个概念
//!
//! - **显式代理**（`explicit`）：`ZLIB_PROXY`，只用于本程序自己的请求，由我们明确地交给 HTTP 客户端。
//! - **环境代理**（`ambient`）：`ALL_PROXY` / `HTTPS_PROXY` / `HTTP_PROXY`（含小写）里有任何一个
//!   被设置了。reqwest 自己会读这些变量并据此走代理——**我们没有，也不打算接管这件事**：
//!   重新实现一遍 reqwest 的环境代理逻辑（包括 `NO_PROXY` 的匹配规则、大小写优先级），
//!   风险比收益大。所以这里只**检测**它们是否存在，不翻译它们的值。
//!
//! 检测出来的结果有一个明确的用途：封面抓取在没有代理时要装一层 DNS 重绑定拦截，
//! 有代理时不能装（连接的是代理，解析的也是代理的主机名，而代理往往就在 127.0.0.1 上，
//! 这时再拦本机地址会让所有封面都失败）。以前"有没有代理"在三个地方各判断一次，
//! 规则不一致；现在只有 [`ProxySettings::in_effect`] 这一个答案。
//!
//! # 一个残留的例外
//!
//! 因为 reqwest 仍然在内部读标准代理变量，"进程里只有启动器读环境"这条规矩在这一处
//! 有一个有意保留的例外。它只影响"请求走不走代理"，不影响任何配置解析，
//! 而且被这个模块的文档明确记录下来。

use std::fmt;

use crate::env::{ENV_PROXY, EnvSnapshot, STANDARD_PROXY_VARS};

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProxySettings {
    explicit: Option<String>,
    ambient: bool,
}

impl ProxySettings {
    /// 从环境快照解析。空白的值等同于未设置（`ZLIB_PROXY=""` 以前会让客户端构造失败，
    /// 现在被忽略，和封面原有的规则一致）。
    pub fn from_env(env: &EnvSnapshot) -> Self {
        Self {
            explicit: env.get(ENV_PROXY).map(str::to_string),
            ambient: STANDARD_PROXY_VARS
                .iter()
                .any(|name| env.get(name).is_some()),
        }
    }

    /// 显式配置的代理地址（`ZLIB_PROXY`）。可能带账号密码，不要直接打印——
    /// 需要展示时用 [`redact_credentials`]。
    pub fn explicit(&self) -> Option<&str> {
        self.explicit.as_deref()
    }

    /// 环境里是否有标准代理变量。
    pub fn ambient(&self) -> bool {
        self.ambient
    }

    /// 请求最终会不会走代理：显式配置了，或环境里有。
    pub fn in_effect(&self) -> bool {
        self.explicit.is_some() || self.ambient
    }
}

/// `Debug` 时把代理地址里的 `user:pass@` 换成 `***@`：设置对象会被打进日志和测试失败信息里。
impl fmt::Debug for ProxySettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxySettings")
            .field(
                "explicit",
                &self.explicit.as_deref().map(redact_credentials),
            )
            .field("ambient", &self.ambient)
            .finish()
    }
}

/// 把 URL 里的账号密码（`scheme://user:pass@host`）替换成 `***`，用于展示和日志。
/// 没有账号密码的地址原样返回；没有 `://` 的写法（`user:pass@host:1080`）同样处理。
pub fn redact_credentials(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => (String::new(), url),
    };
    // 主机部分到第一个 `/`、`?`、`#` 为止；账号密码只可能出现在这一段里。
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    match authority.rfind('@') {
        Some(at) => format!("{scheme}***@{}{tail}", &authority[at + 1..]),
        None => url.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy(pairs: &[(&str, &str)]) -> ProxySettings {
        ProxySettings::from_env(&EnvSnapshot::from_pairs(pairs.iter().copied()))
    }

    /// 旧实现（`zlib-eapi::cover::proxy_in_environment`，该函数已随迁移删除）的原样拷贝，当作对照的参照物。
    /// 新旧对任意输入必须给出同一个答案，否则封面的 DNS 拦截策略会悄悄改变。
    fn old_proxy_in_environment(get: impl Fn(&str) -> Option<String>) -> bool {
        [
            "ZLIB_PROXY",
            "ALL_PROXY",
            "all_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
        ]
        .iter()
        .any(|name| get(name).is_some_and(|v| !v.trim().is_empty()))
    }

    #[test]
    fn nothing_set_means_no_proxy() {
        let p = proxy(&[]);
        assert_eq!(p.explicit(), None);
        assert!(!p.ambient());
        assert!(!p.in_effect());
    }

    #[test]
    fn zlib_proxy_is_the_explicit_proxy() {
        let p = proxy(&[(ENV_PROXY, "http://127.0.0.1:7890")]);
        assert_eq!(p.explicit(), Some("http://127.0.0.1:7890"));
        assert!(!p.ambient(), "ZLIB_PROXY is explicit, not ambient");
        assert!(p.in_effect());
    }

    #[test]
    fn each_standard_variable_alone_marks_the_environment_as_proxied() {
        for name in STANDARD_PROXY_VARS {
            let p = proxy(&[(name, "http://proxy.example:3128")]);
            assert!(p.ambient(), "{name}");
            assert!(p.in_effect(), "{name}");
            assert_eq!(
                p.explicit(),
                None,
                "{name} must not become the explicit proxy"
            );
        }
    }

    #[test]
    fn blank_values_are_treated_as_unset() {
        // `ZLIB_PROXY=""` 以前会得到 Some("")，`Proxy::all("")` 失败，客户端构造直接报错。
        for blank in ["", "   ", "\t"] {
            let p = proxy(&[(ENV_PROXY, blank), ("HTTPS_PROXY", blank)]);
            assert_eq!(p.explicit(), None, "{blank:?}");
            assert!(!p.in_effect(), "{blank:?}");
        }
    }

    #[test]
    fn no_proxy_alone_does_not_count_as_a_configured_proxy() {
        // `NO_PROXY` 只决定"哪些主机不走代理"，不代表配置了代理。
        assert!(!proxy(&[("NO_PROXY", "localhost,127.0.0.1")]).in_effect());
    }

    #[test]
    fn in_effect_matches_the_previous_detection_for_every_input() {
        let names = [
            "ZLIB_PROXY",
            "ALL_PROXY",
            "all_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "NO_PROXY",
            "SOMETHING_ELSE",
        ];
        let values = ["http://127.0.0.1:7890", "socks5://h:1", "  ", ""];

        // 单个变量 × 各种取值。
        for name in names {
            for value in values {
                let pairs = [(name, value)];
                let old = old_proxy_in_environment(|n| {
                    pairs
                        .iter()
                        .find(|(k, _)| *k == n)
                        .map(|(_, v)| v.to_string())
                });
                assert_eq!(old, proxy(&pairs).in_effect(), "{name}={value:?}");
            }
        }
        // 两个变量的组合：一个有效、一个空白，顺序不应影响结果。
        // （同一个变量名不会在真实环境里出现两次，所以跳过 a == b。）
        for a in names {
            for b in names {
                if a == b {
                    continue;
                }
                let pairs = [(a, "http://p:1"), (b, "  ")];
                let old = old_proxy_in_environment(|n| {
                    pairs
                        .iter()
                        .rev()
                        .find(|(k, _)| *k == n)
                        .map(|(_, v)| v.to_string())
                });
                assert_eq!(old, proxy(&pairs).in_effect(), "{a} + blank {b}");
            }
        }
    }

    #[test]
    fn debug_output_hides_proxy_credentials() {
        let p = proxy(&[(ENV_PROXY, "http://user:hunter2@127.0.0.1:7890")]);
        let printed = format!("{p:?}");
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(!printed.contains("user:"), "{printed}");
        assert!(printed.contains("127.0.0.1:7890"), "{printed}");
        // 脱敏只影响展示：真正交给 HTTP 客户端的地址不受影响。
        assert_eq!(p.explicit(), Some("http://user:hunter2@127.0.0.1:7890"));
    }

    #[test]
    fn redact_credentials_handles_the_common_shapes() {
        for (input, expected) in [
            ("http://127.0.0.1:7890", "http://127.0.0.1:7890"),
            ("http://user:pass@host:8080", "http://***@host:8080"),
            ("socks5://user@host:1080", "socks5://***@host:1080"),
            ("host:8080", "host:8080"),
            ("user:pass@host:8080", "***@host:8080"),
            // 密码里有没编码的 `@`：以最后一个 `@` 为界，整段账号密码都被遮住。
            ("http://user:p@ss@host:8080", "http://***@host:8080"),
            // `@` 出现在路径里不是账号密码，不能误伤。
            ("http://host:8080/path@x", "http://host:8080/path@x"),
        ] {
            assert_eq!(redact_credentials(input), expected, "{input}");
        }
    }
}
