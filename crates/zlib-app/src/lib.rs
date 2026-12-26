//! zlib-app: 应用服务层。
//!
//! 这一层是相对 Go 原版架构的主要修正点：Go 版本把"下载 -> 投递 Kindle
//! -> 投递 WeRead -> 生成 JSON 结果"这类跨子系统编排逻辑直接写在
//! `internal/cli/download.go` 的 `runDownload` 函数里，导致 CLI 包同时承担
//! 命令解析、TUI 状态机、业务编排、MCP 工具实现四种职责。
//!
//! 在这里，`zlib-app` 只知道"业务用例"，不知道任何展示细节（不打印、不渲染
//! 进度条、不关心 stdin/stdout 是否是终端）。`zlib-cli` / `zlib-tui` /
//! `zlib-mcp` 三个前端 crate 都依赖 `zlib-app`，彼此互不依赖、互不感知，
//! 这把 Go 版本里"MCP 直接复用 CLI 内部函数"的耦合从依赖图上切断。
//!
//! 用例通过 [`AppContext`] 使用：配置目录、环境快照、家目录都收在它里面，
//! 由启动器构造一次，显式传给各个前端（`ctx.settings()`、`ctx.login()`……）。

pub mod advice;
pub mod context;
pub mod cookies;
pub mod cover_service;
pub mod domain_service;
pub mod download_service;
pub mod errors;
pub mod login_service;
pub mod meta_service;
pub mod session;
pub mod settings_service;
pub mod update_service;
pub mod weread_service;

pub use advice::{Advice, advice_of};
pub use context::AppContext;
pub use cover_service::{CoverCache, CoverService, decode_cover};
pub use domain_service::DomainApi;
pub use download_service::{DeliveryOutcome, DeliveryTargets, DownloadApi, DownloadOutcome};
pub use errors::{AppError, Result};
pub use login_service::LoginApi;
pub use meta_service::{ApplyOutcome, FetchOutcome, FileMetadata, MetaService};
pub use session::Session;
pub use settings_service::{DEFAULT_DOMAIN, SettingsApi};
pub use update_service::{RELEASE_API_URL, UpdateApi, UpdateOutcome};
pub use weread_service::WeReadApi;

// 过渡期重导出：前端需要在测试里构造 `AppError::WeRead(..)`，但不应该为此直接依赖 `zlib-weread`
// （错误的"下一步建议"已经由 `Advice` 统一给出，见 `advice` 模块）。
pub use zlib_weread::WeReadError;
