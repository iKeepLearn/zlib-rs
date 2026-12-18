//! 远端服务（Z-Library）失败的**语义**。
//!
//! # 为什么放在领域层
//!
//! 前端（命令行、TUI、MCP）需要回答的问题是"这次失败意味着什么、用户该怎么办"：
//! 需要登录、会话过期、镜像被反爬拦截、连不上服务器……而不是"哪个 HTTP 库的哪个错误类型"。
//! 以前它们拿到的是 `zlib-eapi` 的 `ClientError`，里面藏着一个 `reqwest::Error`：
//! 于是 TUI 只好把整条错误链拼成小写文本，再按 `"handshake"`、`"dns"` 这类关键字去猜是哪一种连接失败，
//! 而且每个前端都得认识 HTTP 库。
//!
//! [`RemoteError`] 把这些信息变成**类型**：连接失败的原因是 [`UnreachableKind`] 的一个值，
//! 由认识 `reqwest` 的适配器（`zlib-eapi`）在构造错误的那一刻判定一次，之后谁也不用再猜。
//! 它放在 `zlib-domain` 里，是因为适配器和应用层都要认识它，而这一层是它们共同依赖的最内层
//! （同时也不依赖任何 HTTP 库，可以脱离网络独立测试）。
//!
//! # 与 `ClientError` 的关系
//!
//! 变体名沿用 `ClientError` 的，`Display` 文案逐字相同——所以命令行输出、MCP 脱敏后的文本、
//! TUI 的提示都不会因为换了类型而变化。只有三处不同：
//!
//! - `Network`（携带 `reqwest::Error`）变成 [`RemoteError::Unreachable`]，带着已经分好类的 `kind`；
//! - `Io`、`Json` 只保留消息文本：这一层不依赖 `serde_json`，而且前端从来不需要匹配它们的具体类型。

use std::time::Duration;

use crate::errors::DomainError;

/// 连不上服务器的原因。由适配器根据底层错误判定，前端只负责把它翻译成给用户看的话。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnreachableKind {
    /// 服务器太久没有应答。
    Timeout,
    /// TLS 握手没有在时限内完成。
    HandshakeTimeout,
    /// 域名解析失败。
    Dns,
    /// 其余：连接被拒绝、被中途断开，或任何无法归入上面几类的连接失败。
    Other,
}

#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    #[error("login failed: {0}")]
    LoginFailed(String),

    #[error("not logged in; run `zlib login` first")]
    NotLoggedIn,

    #[error("the saved session expired or was revoked; run `zlib login` to sign in again")]
    SessionExpired,

    /// 输入违反了领域规则（空关键词、域名不在允许列表……），消息原样透传。
    #[error(transparent)]
    Domain(#[from] DomainError),

    /// 被反爬保护（DiamWall 等）拦截。
    #[error("blocked by anti-bot protection (HTTP {status_code}) at {url}")]
    BotProtection { status_code: u16, url: String },

    #[error("could not clear the browser challenge")]
    ChallengeFailed,

    #[error("too many redirects")]
    RedirectLoop,

    #[error("unexpected HTTP status {status} at {url}")]
    HttpStatus { status: u16, url: String },

    #[error("mirror did not answer as Z-Library")]
    MirrorUnverified,

    /// 服务端的业务应答拒绝了请求（`success` 为假）。
    #[error("EAPI request was rejected: {0}")]
    EapiRejected(String),

    #[error("download failed: {0}")]
    DownloadFailed(String),

    #[error("download stalled: no data received for {0:?}")]
    DownloadStalled(Duration),

    /// 连不上服务器。`kind` 是适配器判定好的原因；`message` 是底层错误自己的文本
    ///（`Display` 用它，与以前的文案一致）；`detail` 是错误链最内层的原因，最适合给用户看
    ///（调用方负责在展示前去掉里面可能带的 URL）。
    #[error("network error talking to {host}: {message}")]
    Unreachable {
        host: String,
        kind: UnreachableKind,
        message: String,
        detail: String,
    },

    /// 本地 I/O 失败（写下载文件……）。只保留消息。
    #[error("{0}")]
    Io(String),

    /// 应答不是合法的 JSON，或形状不对。只保留消息。
    #[error("{0}")]
    Json(String),
}

impl RemoteError {
    /// 是不是"连接问题"：值得提示"换一个域名或重试"的那一类。
    ///
    /// 超时、握手超时、拒绝/断开、DNS 失败（[`RemoteError::Unreachable`]）、反爬拦截、
    /// 重定向循环、下载停滞都算；会话过期、业务应答拒绝、输入不合法都不算——换域名解决不了它们。
    pub fn is_connection_problem(&self) -> bool {
        matches!(
            self,
            RemoteError::Unreachable { .. }
                | RemoteError::BotProtection { .. }
                | RemoteError::RedirectLoop
                | RemoteError::DownloadStalled(_)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unreachable(kind: UnreachableKind) -> RemoteError {
        RemoteError::Unreachable {
            host: "z-lib.gd".to_string(),
            kind,
            message: "error sending request for url (https://z-lib.gd/x)".to_string(),
            detail: "connection refused".to_string(),
        }
    }

    #[test]
    fn display_texts_match_the_client_error_wording_exactly() {
        // 这些文案会出现在命令行输出、MCP 返回给 agent 的文本和 TUI 的提示里，
        // 换类型不能让任何一条悄悄变样。
        let cases: Vec<(RemoteError, &str)> = vec![
            (RemoteError::LoginFailed("bad".into()), "login failed: bad"),
            (
                RemoteError::NotLoggedIn,
                "not logged in; run `zlib login` first",
            ),
            (
                RemoteError::SessionExpired,
                "the saved session expired or was revoked; run `zlib login` to sign in again",
            ),
            (
                RemoteError::BotProtection {
                    status_code: 513,
                    url: "https://z-lib.gd/a".into(),
                },
                "blocked by anti-bot protection (HTTP 513) at https://z-lib.gd/a",
            ),
            (
                RemoteError::ChallengeFailed,
                "could not clear the browser challenge",
            ),
            (RemoteError::RedirectLoop, "too many redirects"),
            (
                RemoteError::HttpStatus {
                    status: 502,
                    url: "https://z-lib.gd/b".into(),
                },
                "unexpected HTTP status 502 at https://z-lib.gd/b",
            ),
            (
                RemoteError::MirrorUnverified,
                "mirror did not answer as Z-Library",
            ),
            (
                RemoteError::EapiRejected("nope".into()),
                "EAPI request was rejected: nope",
            ),
            (
                RemoteError::DownloadFailed("disk full".into()),
                "download failed: disk full",
            ),
            (
                RemoteError::DownloadStalled(Duration::from_secs(120)),
                "download stalled: no data received for 120s",
            ),
            (
                unreachable(UnreachableKind::Other),
                "network error talking to z-lib.gd: error sending request for url (https://z-lib.gd/x)",
            ),
            (
                RemoteError::Io("permission denied".into()),
                "permission denied",
            ),
            (RemoteError::Json("expected value".into()), "expected value"),
        ];
        for (err, expected) in cases {
            assert_eq!(err.to_string(), expected, "{err:?}");
        }
    }

    #[test]
    fn a_domain_rule_violation_keeps_its_own_message() {
        let err = RemoteError::from(DomainError::EmptyQuery);
        assert_eq!(err.to_string(), DomainError::EmptyQuery.to_string());
        assert!(!err.is_connection_problem());
    }

    #[test]
    fn only_the_failures_that_a_different_domain_could_fix_are_connection_problems() {
        // 失败模式：把会话过期或业务拒绝也当成连接问题，页面会建议用户去换域名，
        // 而换域名对这些根本没用，用户还会因此以为是域名坏了。
        for kind in [
            UnreachableKind::Timeout,
            UnreachableKind::HandshakeTimeout,
            UnreachableKind::Dns,
            UnreachableKind::Other,
        ] {
            assert!(unreachable(kind).is_connection_problem(), "{kind:?}");
        }
        assert!(
            RemoteError::BotProtection {
                status_code: 513,
                url: String::new()
            }
            .is_connection_problem()
        );
        assert!(RemoteError::RedirectLoop.is_connection_problem());
        assert!(RemoteError::DownloadStalled(Duration::from_secs(1)).is_connection_problem());

        for not_a_connection_problem in [
            RemoteError::NotLoggedIn,
            RemoteError::SessionExpired,
            RemoteError::LoginFailed("x".into()),
            RemoteError::ChallengeFailed,
            RemoteError::MirrorUnverified,
            RemoteError::EapiRejected("x".into()),
            RemoteError::DownloadFailed("x".into()),
            RemoteError::HttpStatus {
                status: 500,
                url: String::new(),
            },
            RemoteError::Io("x".into()),
            RemoteError::Json("x".into()),
            RemoteError::Domain(DomainError::EmptyQuery),
        ] {
            assert!(
                !not_a_connection_problem.is_connection_problem(),
                "{not_a_connection_problem:?}"
            );
        }
    }
}
