//! zlib-config: 持久化层。
//!
//! 对应 Go 版本的 `internal/config`：原子写入、session.json / config.json 的读写。

pub mod atomic;
pub mod session;
pub mod weread;

pub use session::{
    Config, ConfigError, Session, clear_session, config_path, load_config, load_session,
    save_config, save_session, update_config,
};
pub use weread::{
    WeReadCredentials, load_weread, remove_weread, save_weread, weread_path, weread_saver,
};
