//! zlib-core: 领域层。
//!
//! 对应 Go 版本的 `internal/zlib` 包：EAPI 客户端、域名允许列表、下载、
//! 错误类型、领域模型。这一层不知道"命令行""TUI""MCP"的存在，只处理与
//! Z-Library 服务交互的领域逻辑，任何前端（zlib-cli / zlib-tui / zlib-mcp）
//! 都通过 zlib-app 间接使用它。

pub mod client;
pub mod constants;
pub mod cover;
pub mod domain_policy;
pub mod eapi;
pub mod errors;
pub(crate) mod lenient;
pub mod model;
pub mod probe;

pub use client::{Client, ClientBuilder, DEFAULT_DOWNLOAD_RETRIES, DownloadResult};
pub use constants::{Extension, Language, OrderOption, SearchOptions};
pub use cover::{CoverError, MAX_COVER_BYTES};
pub use domain_policy::{
    AllowedDomain, parse_allowed_domain, parse_mirror_origin, set_user_mirrors,
};
pub use errors::{ClientError, Result};
pub use model::{
    Book, DownloadHistoryItem, DownloadHistoryResult, DownloadLimit, SearchResult, UserProfile,
};
pub use probe::{DomainCheck, DomainStatus, ProbeOptions, known_domains, probe_domain};

/// 版本号，供 `--version` 与 User-Agent 诊断使用。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
