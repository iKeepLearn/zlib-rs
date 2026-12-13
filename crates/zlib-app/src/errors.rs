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
    #[error(transparent)]
    Client(#[from] zlib_eapi::ClientError),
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
    #[error("{0:?} is not a valid ISBN")]
    InvalidIsbn(String),
    #[error("the file has no title, author or ISBN to look up; provide one explicitly")]
    NoMetadataQuery,
    #[error("no changes were selected to apply")]
    NoChangesSelected,
}

pub type Result<T> = std::result::Result<T, AppError>;
