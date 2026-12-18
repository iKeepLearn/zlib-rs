//! 传输层的结构化错误类型。
//!
//! 对齐 Go 版本 `internal/zlib/errors.go` 的错误分类（`ErrLoginFailed`、
//! `ErrNotLoggedIn`、`ErrSessionExpired`、`BotProtectionError`、
//! `HTTPStatusError` 等），用 `thiserror` 表达为一个穷尽枚举，而不是字符串
//! 判断链。上层（zlib-app / zlib-cli）用 `match`/`downcast` 做人性化展示。
//!
//! "输入违反了领域规则"（空关键词、域名不在允许列表、书籍引用格式不对……）不在这里：
//! 它们是 [`zlib_domain::DomainError`]，通过 [`ClientError::Domain`] 包进来。
//! 这样领域层的错误里不会出现 `reqwest::Error`，领域层也就不必依赖 HTTP 库。

use std::error::Error as _;

use zlib_domain::{DomainError, RemoteError, UnreachableKind};

#[derive(thiserror::Error, Debug)]
pub enum ClientError {
    /// 对应 Go 版本 `ErrLoginFailed`：凭证错误或 EAPI 拒绝登录。
    #[error("login failed: {0}")]
    LoginFailed(String),

    /// 对应 `ErrNotLoggedIn`。
    #[error("not logged in; run `zlib login` first")]
    NotLoggedIn,

    /// 对应 `ErrSessionExpired`：已保存的 remix_userkey 被 EAPI 拒绝
    /// （"Invalid credentials" / "Please login"）。
    #[error("the saved session expired or was revoked; run `zlib login` to sign in again")]
    SessionExpired,

    /// 输入违反了领域规则（空关键词、域名不在允许列表、书籍引用格式不对……）。
    /// 消息原样透传 [`DomainError`] 的文案。
    #[error(transparent)]
    Domain(#[from] DomainError),

    /// 对应 `BotProtectionError`：DiamWall 拦截页或非标准状态码 513/517。
    #[error("blocked by anti-bot protection (HTTP {status_code}) at {url}")]
    BotProtection { status_code: u16, url: String },

    /// 对应 `ErrChallengeFailed`。
    #[error("could not clear the browser challenge")]
    ChallengeFailed,

    /// 对应 `ErrRedirectLoop`。
    #[error("too many redirects")]
    RedirectLoop,

    /// 对应 `HTTPStatusError`：非 2xx 且不是 EAPI 的 success/error 信封。
    #[error("unexpected HTTP status {status} at {url}")]
    HttpStatus { status: u16, url: String },

    /// 对应 `ErrMirrorUnverified`。
    #[error("mirror did not answer as Z-Library")]
    MirrorUnverified,

    /// 对应 EAPI 信封里 `success=0` 时的 `error` 字段，按端点分类
    /// （搜索/详情/资料/历史各自有一句默认提示，与 Go 版本逐一对应）。
    #[error("EAPI request was rejected: {0}")]
    EapiRejected(String),

    /// 对应 `ErrDownloadFailed`：下载请求失败、状态非 200、或服务端把网页
    /// 当文件返回（反爬拦截页/错误页）。
    #[error("download failed: {0}")]
    DownloadFailed(String),

    /// 下载过程中长时间收不到数据（对应 Go 版本的 `errDownloadStalled` /
    /// `downloadStallTimeout`）。
    #[error("download stalled: no data received for {0:?}")]
    DownloadStalled(std::time::Duration),

    #[error("network error talking to {host}: {source}")]
    Network {
        host: String,
        #[source]
        source: reqwest::Error,
    },

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl ClientError {
    /// 从一个 reqwest 错误里取出失败的 host，对应 Go 版本的 `failedHost`。
    pub fn network_from(err: reqwest::Error) -> Self {
        let host = err
            .url()
            .and_then(|u| u.host_str().map(|h| h.to_string()))
            .unwrap_or_else(|| "unknown host".to_string());
        ClientError::Network { host, source: err }
    }
}

pub type Result<T> = std::result::Result<T, ClientError>;

/// 把适配器内部的 [`ClientError`] 翻译成前端能理解的 [`RemoteError`]。
///
/// 对 `match` 做**穷尽**：以后 `ClientError` 新增变体，这里会编译失败，不会悄悄漏掉。
/// 唯一需要判断的是 [`ClientError::Network`]：它携带的 `reqwest::Error` 只有这个 crate 认识，
/// 连接失败的原因就在这里判定一次（见 [`unreachable_from`]），之后前端不用再去猜。
impl From<ClientError> for RemoteError {
    fn from(err: ClientError) -> Self {
        match err {
            ClientError::LoginFailed(message) => RemoteError::LoginFailed(message),
            ClientError::NotLoggedIn => RemoteError::NotLoggedIn,
            ClientError::SessionExpired => RemoteError::SessionExpired,
            ClientError::Domain(err) => RemoteError::Domain(err),
            ClientError::BotProtection { status_code, url } => {
                RemoteError::BotProtection { status_code, url }
            }
            ClientError::ChallengeFailed => RemoteError::ChallengeFailed,
            ClientError::RedirectLoop => RemoteError::RedirectLoop,
            ClientError::HttpStatus { status, url } => RemoteError::HttpStatus { status, url },
            ClientError::MirrorUnverified => RemoteError::MirrorUnverified,
            ClientError::EapiRejected(message) => RemoteError::EapiRejected(message),
            ClientError::DownloadFailed(message) => RemoteError::DownloadFailed(message),
            ClientError::DownloadStalled(idle) => RemoteError::DownloadStalled(idle),
            ClientError::Network { host, source } => unreachable_from(host, &source),
            ClientError::Io(err) => RemoteError::Io(err.to_string()),
            ClientError::Json(err) => RemoteError::Json(err.to_string()),
        }
    }
}

/// 把一个 `reqwest::Error` 变成"连不上"的语义错误：判定原因，并取出两段文本。
///
/// - `message`：`reqwest` 自己的文本（`Display` 用它，与以前的文案一致）；
/// - `detail`：错误链最内层的原因——reqwest 把根因（"Connection refused"、"dns error……"）
///   藏在 `source()` 里，最内层的描述对用户最有用。
///
/// 原因只根据**错误链**判定，不看主机名：以前 TUI 拿"network error talking to HOST: …"整串去匹配关键字，
/// 一个叫 `dns.example` 或 `timeout.example` 的主机会被误判。
fn unreachable_from(host: String, source: &reqwest::Error) -> RemoteError {
    let mut causes = vec![source.to_string()];
    let mut next = source.source();
    while let Some(cause) = next {
        causes.push(cause.to_string());
        next = cause.source();
    }
    let chain = causes.join(": ").to_lowercase();
    RemoteError::Unreachable {
        host,
        kind: classify_unreachable(&chain, source.is_timeout()),
        message: causes[0].clone(),
        detail: causes.last().cloned().unwrap_or_default(),
    }
}

/// 根据（已转小写的）错误链文本和 reqwest 自己的超时标志，判定连不上的原因。
///
/// 纯函数，不依赖网络，便于表驱动测试。关键字与以前 TUI 里的一致（原样搬过来）：
/// 握手超时要先于一般超时判断，因为它的文本同时包含 "handshake" 和 "timed out"。
fn classify_unreachable(chain_lowercase: &str, is_timeout: bool) -> UnreachableKind {
    let text = chain_lowercase;
    if text.contains("handshake") && (text.contains("timeout") || text.contains("timed out")) {
        UnreachableKind::HandshakeTimeout
    } else if is_timeout
        || text.contains("timed out")
        || text.contains("timeout")
        || text.contains("deadline")
    {
        UnreachableKind::Timeout
    } else if text.contains("dns")
        || text.contains("no such host")
        || text.contains("failed to lookup")
        || text.contains("name or service not known")
        || text.contains("nodename nor servname")
    {
        UnreachableKind::Dns
    } else {
        UnreachableKind::Other
    }
}

#[cfg(test)]
mod remote_tests {
    use std::time::Duration;

    use super::*;

    /// 一个真实的 `reqwest::Error`：非法 URL 会让 `build()` 失败，不需要任何网络。
    fn reqwest_error() -> reqwest::Error {
        reqwest::Client::new()
            .get("not a url")
            .build()
            .expect_err("an invalid URL must fail to build")
    }

    #[test]
    fn classification_follows_the_keywords_the_tui_used_to_sniff() {
        for (text, is_timeout, expected) in [
            // 握手超时要先于一般超时：它的文本同时含 "handshake" 和 "timed out"。
            (
                "error sending request: tls handshake timed out",
                false,
                UnreachableKind::HandshakeTimeout,
            ),
            (
                "tls handshake timeout",
                true,
                UnreachableKind::HandshakeTimeout,
            ),
            ("operation timed out", false, UnreachableKind::Timeout),
            ("request timeout", false, UnreachableKind::Timeout),
            ("deadline has elapsed", false, UnreachableKind::Timeout),
            // reqwest 自己的超时标志也算，即使文本里没有任何关键字。
            ("something opaque", true, UnreachableKind::Timeout),
            (
                "dns error: failed to lookup address information",
                false,
                UnreachableKind::Dns,
            ),
            ("no such host", false, UnreachableKind::Dns),
            ("name or service not known", false, UnreachableKind::Dns),
            (
                "nodename nor servname provided",
                false,
                UnreachableKind::Dns,
            ),
            ("connection refused", false, UnreachableKind::Other),
            ("connection reset by peer", false, UnreachableKind::Other),
            ("", false, UnreachableKind::Other),
        ] {
            assert_eq!(classify_unreachable(text, is_timeout), expected, "{text:?}");
        }
    }

    #[test]
    fn a_handshake_error_that_is_not_about_time_is_not_a_handshake_timeout() {
        // 失败模式：证书错误的文本也含 "handshake"，但那不是"没在时限内完成"。
        assert_eq!(
            classify_unreachable("tls handshake failed: invalid certificate", false),
            UnreachableKind::Other
        );
    }

    #[test]
    fn a_network_error_keeps_its_wording_and_gains_a_kind() {
        let err = ClientError::network_from(reqwest_error());
        let before = err.to_string();
        let remote = RemoteError::from(err);

        // 文案一字不差：命令行输出、MCP 的文本、TUI 的提示都不会因为换了类型而变化。
        assert_eq!(remote.to_string(), before);
        let RemoteError::Unreachable {
            host,
            kind,
            message,
            detail,
        } = &remote
        else {
            panic!("expected Unreachable, got {remote:?}");
        };
        assert_eq!(host, "unknown host");
        assert_eq!(*kind, UnreachableKind::Other);
        assert!(!message.is_empty() && !detail.is_empty());
        assert!(remote.is_connection_problem());
    }

    #[test]
    fn every_other_variant_keeps_its_display_text() {
        // 对每个能不联网构造的变体，转换前后的 `Display` 必须完全相同。
        let make: Vec<fn() -> ClientError> = vec![
            || ClientError::LoginFailed("bad credentials".into()),
            || ClientError::NotLoggedIn,
            || ClientError::SessionExpired,
            || ClientError::Domain(DomainError::EmptyQuery),
            || ClientError::Domain(DomainError::DomainNotAllowed("evil.example".into())),
            || ClientError::BotProtection {
                status_code: 513,
                url: "https://z-lib.gd/eapi/x".into(),
            },
            || ClientError::ChallengeFailed,
            || ClientError::RedirectLoop,
            || ClientError::HttpStatus {
                status: 502,
                url: "https://z-lib.gd/y".into(),
            },
            || ClientError::MirrorUnverified,
            || ClientError::EapiRejected("nope".into()),
            || ClientError::DownloadFailed("disk full".into()),
            || ClientError::DownloadStalled(Duration::from_secs(90)),
            || ClientError::Io(std::io::Error::other("permission denied")),
            || ClientError::Json(serde_json::from_str::<serde_json::Value>("{").unwrap_err()),
        ];
        for build in make {
            let original = build();
            let text = original.to_string();
            let remote = RemoteError::from(original);
            assert_eq!(remote.to_string(), text);
        }
    }

    #[test]
    fn the_variants_that_carry_data_keep_it() {
        assert_eq!(
            RemoteError::from(ClientError::BotProtection {
                status_code: 517,
                url: "https://z-lib.fm/".into(),
            }),
            RemoteError::BotProtection {
                status_code: 517,
                url: "https://z-lib.fm/".into(),
            }
        );
        assert_eq!(
            RemoteError::from(ClientError::Domain(DomainError::DomainNotAllowed(
                "x".into()
            ))),
            RemoteError::Domain(DomainError::DomainNotAllowed("x".into()))
        );
        assert_eq!(
            RemoteError::from(ClientError::DownloadStalled(Duration::from_secs(7))),
            RemoteError::DownloadStalled(Duration::from_secs(7))
        );
    }
}
