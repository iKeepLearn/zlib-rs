//! 应用服务层统一错误类型。
//!
//! 设计取舍：`zlib-app` 编排 `zlib-eapi`（传输/协议错误，其中包含 `zlib-domain` 的规则违反）和
//! `zlib-config`（持久化错误），这两者是不同 crate 的错误类型。把
//! `zlib_config::ConfigError` 硬塞进 `zlib_eapi::ClientError` 的某个 variant
//! 里（例如一个万能的 `Eapi(String)`）会丢失错误的原始类型信息，后续也
//! 没法用 `match`/`downcast` 精确处理。应用服务层拥有自己的错误类型，
//! 用 `#[from]` 分别包装两个下游 crate 的错误，是更符合 Rust 习惯的做法。

#[derive(thiserror::Error, Debug)]
pub enum AppError {
    /// 远端服务失败的语义：需要登录、被拦截、连不上及其原因……
    /// 里面是 `zlib-domain` 的 [`zlib_domain::RemoteError`]，不含任何 HTTP 库的类型，
    /// 所以前端不需要认识 `zlib-eapi`。这是远端失败**唯一**的通道。
    #[error(transparent)]
    Remote(#[from] zlib_domain::RemoteError),
    #[error(transparent)]
    Config(#[from] zlib_config::ConfigError),
    #[error(transparent)]
    Ebookmeta(#[from] zlib_ebookmeta::EbookMetaError),
    #[error(transparent)]
    Lookup(#[from] zlib_metasource::LookupError),
    #[error(transparent)]
    WeRead(#[from] zlib_weread::WeReadError),
    /// 用户给的输入不合法（不存在的目录、格式不对的 Cookie 文件……）。
    /// 文案面向用户，原样显示。
    #[error("{0}")]
    InvalidInput(String),
    /// `zlib update` 失败：GitHub 连不上/应答异常、校验失败、解压或替换可执行文件失败。
    /// 文案面向用户，原样显示。
    #[error("{0}")]
    Update(String),
    #[error("{0:?} is not a valid ISBN")]
    InvalidIsbn(String),
    #[error("the file has no title, author or ISBN to look up; provide one explicitly")]
    NoMetadataQuery,
    #[error("no changes were selected to apply")]
    NoChangesSelected,
}

/// app 内部用 `?` 处理传输层错误时的转换：在这一刻就分类成语义错误（适配器里的
/// `From<ClientError> for RemoteError`），不会有一个 `ClientError` 原样漏给前端。
impl From<zlib_eapi::ClientError> for AppError {
    fn from(err: zlib_eapi::ClientError) -> Self {
        AppError::Remote(zlib_domain::RemoteError::from(err))
    }
}

pub type Result<T> = std::result::Result<T, AppError>;
