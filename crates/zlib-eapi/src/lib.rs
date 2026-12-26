//! zlib-eapi: Z-Library EAPI 适配器。
//!
//! 对应 Go 版本的 `internal/zlib` 包里"和网络打交道"的部分：带 Cookie 的 HTTP 客户端、
//! EAPI 线上格式的解析、下载、域名探测、封面的受限抓取，以及传输层错误类型。
//! `release` 模块另外负责 `zlib update` 的 GitHub Release API 查询与资产下载。
//!
//! "什么是合法的书、域名、搜索条件、URL"这类纯规则不在这里，在 [`zlib_domain`]
//! （不依赖 HTTP，可以独立测试）。这一层不知道"命令行""TUI""MCP"的存在，
//! 任何前端都通过 zlib-app 间接使用它。
//!
//! # 过渡期的重导出
//!
//! 下面的领域类型从 `zlib-domain` 重导出，是为了让改名之前依赖 `zlib_eapi::Book` 之类路径的
//! 代码不必同时改动导入。后续批次会让前端改为只经由 `zlib-app` 取得这些类型，
//! 到那时这些重导出会被逐步去掉。

pub mod client;
pub mod cover;
pub mod eapi;
pub mod errors;
pub(crate) mod lenient;
pub mod probe;
pub mod release;

pub use client::{Client, ClientBuilder, DEFAULT_DOWNLOAD_RETRIES, DownloadResult};
pub use cover::MAX_COVER_BYTES;
pub use errors::{ClientError, Result};
pub use probe::{DomainCheck, DomainStatus, ProbeOptions, known_domains_with, probe_domain};
pub use release::{Release, ReleaseAsset, ReleaseClient, ReleaseError};

// 过渡期重导出（见上）。
pub use zlib_domain::{
    AllowedDomain, Book, CoverError, DomainError, DownloadHistoryItem, DownloadHistoryResult,
    DownloadLimit, Extension, Language, OrderOption, SearchOptions, SearchResult, TrustedMirrors,
    UserProfile,
};

/// 规范化一个用户提供的镜像来源（不要求已经信任）。纯函数，不读任何状态。
///
/// **过渡期**：CLI 和 TUI 的镜像管理还在直接用它，保持原来的签名（返回传输层的 `Result`）。
/// 规则本身在 `zlib_domain::parse_mirror_origin`；前端改为经由 `zlib-app` 取得之后，这里删除。
pub fn parse_mirror_origin(raw: &str) -> Result<String> {
    Ok(zlib_domain::parse_mirror_origin(raw)?)
}

/// 版本号，供 `--version` 与 User-Agent 诊断使用。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
