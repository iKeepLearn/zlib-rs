//! zlib-domain: 纯领域层。
//!
//! 回答"什么是合法的书、域名、搜索条件、URL"，**不回答"怎么去取"**。
//!
//! # 约束（由 `zlib-guard` 的测试固化）
//!
//! - 依赖只允许 `serde`、`thiserror`、`url`；
//! - 源码里不得出现 `std::env` / `std::fs` / `std::process` / `std::thread`，
//!   也不得有 `static` 项（没有全局状态）；
//! - 不依赖任何异步运行时和 HTTP 库。
//!
//! 这样这一层的每个函数都是"输入决定输出"，测试不需要网络、不需要运行时、
//! 不需要临时目录，也不会被别的测试留下的全局状态影响。
//!
//! # 模块
//!
//! | 模块 | 内容 |
//! |---|---|
//! | [`book`] | `Book`、`BookRef`（`id:hash` 引用的解析与校验）、数字 ID 校验 |
//! | [`user`] | `UserProfile`、`DownloadLimit` |
//! | [`history`] | 下载历史条目与分页结果 |
//! | [`search`] | 搜索条件（`SearchOptions`、`Language`、`Extension`、`OrderOption`）与 `SearchResult` |
//! | [`trust`] | 域名信任规则：`AllowedDomain`、`TrustedMirrors`（值对象，不是全局） |
//! | [`untrusted_url`] | 来自远端响应的不可信 URL 的字面规则、内网/本机地址判断、`CoverError` |
//! | [`errors`] | `DomainError`：只含规则违反，不含任何传输错误 |
//! | [`remote`] | `RemoteError`：远端服务失败的**语义**（需要登录、被拦截、连不上及其原因……），不含任何 HTTP 库的类型 |
//! | [`domain_check`] | `DomainCheck`、`DomainStatus`：域名探测的结果（纯数据） |

pub mod book;
pub mod domain_check;
pub mod errors;
pub mod history;
pub mod remote;
pub mod search;
pub mod trust;
pub mod untrusted_url;
pub mod user;

pub use book::{Book, BookRef, parse_numeric_book_id};
pub use domain_check::{DomainCheck, DomainStatus};
pub use errors::DomainError;
pub use history::{DownloadHistoryItem, DownloadHistoryResult};
pub use remote::{RemoteError, UnreachableKind};
pub use search::{Extension, Language, OrderOption, SearchOptions, SearchResult};
pub use trust::{
    ALLOWED_DOMAIN_SUFFIXES, AllowedDomain, TrustedMirrors, parse_allowed_domain,
    parse_mirror_origin,
};
pub use untrusted_url::{
    CoverError, is_local_addr, is_local_host, keep_public, resolve_cover_url, validate_cover_url,
};
pub use user::{DownloadLimit, UserProfile};
