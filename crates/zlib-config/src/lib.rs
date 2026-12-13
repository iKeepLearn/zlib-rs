//! zlib-config: 持久化层与设置解析。
//!
//! 对应 Go 版本的 `internal/config`：原子写入、session.json / config.json 的读写。
//!
//! 读写都通过 [`store::ConfigStore`]：一个**可注入的配置目录**加上在里面读写会话、偏好配置、
//! WeRead 凭证的方法。测试用 `ConfigStore::at(临时目录)`，不会碰开发机上真实的 `~/.config/zlib`；
//! 不再有隐式指向"真实配置目录"的自由函数（`load_config()` 之类）。
//!
//! 在此之上还有一层**纯**的设置解析（不读磁盘、不读环境）：
//!
//! - [`env`]：进程环境的一份只读快照，由启动器构造一次；
//! - [`proxy`]：代理设置，"请求会不会走代理"只有一个答案；
//! - [`settings`]：把已保存的配置和环境快照合并成带来源的生效设置。

pub mod atomic;
pub mod env;
pub mod proxy;
pub mod session;
pub mod settings;
pub mod store;
pub mod weread;

pub use env::EnvSnapshot;
pub use proxy::{ProxySettings, redact_credentials};
pub use settings::{Settings, Source, Sourced};
pub use store::{ConfigStore, home_dir};

pub use session::{Config, ConfigError, Session};
pub use weread::WeReadCredentials;
