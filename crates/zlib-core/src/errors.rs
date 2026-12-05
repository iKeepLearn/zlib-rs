//! 结构化错误类型。
//!
//! 对齐 Go 版本 `internal/zlib/errors.go` 的错误分类（`ErrLoginFailed`、
//! `ErrNotLoggedIn`、`ErrSessionExpired`、`BotProtectionError`、
//! `HTTPStatusError` 等），用 `thiserror` 表达为一个穷尽枚举，而不是字符串
//! 判断链。上层（zlib-app / zlib-cli）用 `match`/`downcast` 做人性化展示。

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

    /// 对应 `ErrNoID` / `ErrEmptyQuery`：调用方传入了空的必填参数。
    #[error("no book ID provided")]
    NoId,
    #[error("search query is empty")]
    EmptyQuery,

    /// 对应 `ErrPhraseMinWords`。
    #[error("phrase search requires at least 2 words")]
    PhraseMinWords,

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

    /// 对应域名允许列表拒绝（`ParseAllowedDomain` 的失败分支）。
    #[error("domain {0:?} is neither a built-in Z-Library domain nor one of your trusted mirrors")]
    DomainNotAllowed(String),

    #[error("domain must be an HTTPS origin without credentials, port, path, query, or fragment")]
    InvalidDomainOrigin,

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

    /// 是否是"值得建议用户换镜像"的错误类型，对应 Go 版本
    /// `formatCLIError` 里 `errors.Is(err, zlib.ErrBotProtection)` 分支。
    pub fn suggests_doctor(&self) -> bool {
        matches!(
            self,
            ClientError::BotProtection { .. } | ClientError::DomainNotAllowed(_)
        )
    }
}

pub type Result<T> = std::result::Result<T, ClientError>;
