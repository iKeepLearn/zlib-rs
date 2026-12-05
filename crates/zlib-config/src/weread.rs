//! WeRead（微信读书）登录凭证的持久化。对应 Go 版本
//! `internal/config/weread.go`。
//!
//! 设计取舍：这个结构体是 `zlib-config` 自己定义的 [`WeReadCredentials`]，
//! 字段形状与 `zlib-weread::Credentials` 一一对应，但类型上完全独立——
//! `zlib-config` 是纯粹的持久化层，不依赖任何领域 crate（跟
//! [`crate::session::Session`] 对 Z-Library 登录会话的处理方式一致：那个
//! 结构体也是自己定义的 `cookies`/`domain`，不依赖 `zlib-core::Client`）。
//! `zlib-app` 是唯一知道 `zlib_config::WeReadCredentials` 和
//! `zlib_weread::Credentials` 两边类型、负责相互转换的地方——这跟
//! `zlib-app::MetaService` 是唯一知道 `zlib-metasource`/`zlib-ebookmeta`
//! 两边类型的既有模式完全一致。

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::atomic::write_file_atomic;
use crate::session::ConfigError;

/// 一次 WeRead 登录。对应 Go 版本 `weread.Credentials`，但这是
/// `zlib-config` 自己的类型（见模块文档的设计取舍说明）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeReadCredentials {
    pub vid: String,
    #[serde(default)]
    pub access_token: String,
    pub refresh_token: String,
    pub device_id: String,
    #[serde(default)]
    pub name: String,
}

impl WeReadCredentials {
    /// 是否持有足够的信息去签发一个 access token。
    pub fn is_valid(&self) -> bool {
        !self.vid.is_empty() && !self.refresh_token.is_empty() && !self.device_id.is_empty()
    }
}

/// WeRead 凭证保存到的路径。
pub fn weread_path() -> Result<PathBuf, ConfigError> {
    crate::session::config_file_path("weread.json")
}

/// 并发写入保护：对应 Go 版本包级别的 `wereadMu`。真实实现应该升级为
/// 跨进程文件锁（另一个 CLI 进程、MCP 服务器同时运行时），这里先给出
/// 进程内 Mutex 的骨架，和 `session.rs` 对 config.json 的处理方式一致。
static WEREAD_MUTEX: Mutex<()> = Mutex::new(());

/// 返回保存的 WeRead 凭证。文件不存在，或者存在但不完整
/// （[`WeReadCredentials::is_valid`] 为假），报告 [`ConfigError::NotFound`]——
/// 调用方（`zlib-app`）据此映射成它自己的"未登录"错误，就像 Go 版本
/// `LoadWeRead` 报告 `weread.ErrNotLoggedIn` 一样。
pub fn load_weread() -> Result<WeReadCredentials, ConfigError> {
    let path = weread_path()?;
    match std::fs::read(&path) {
        Ok(data) => {
            let creds: WeReadCredentials = serde_json::from_slice(&data)?;
            if !creds.is_valid() {
                return Err(ConfigError::NotFound);
            }
            Ok(creds)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ConfigError::NotFound),
        Err(e) => Err(e.into()),
    }
}

/// 把 `creds` 原子写入磁盘。
pub fn save_weread(creds: &WeReadCredentials) -> Result<(), ConfigError> {
    let _guard = WEREAD_MUTEX.lock().expect("weread mutex poisoned");
    save_weread_locked(creds)
}

fn save_weread_locked(creds: &WeReadCredentials) -> Result<(), ConfigError> {
    let path = weread_path()?;
    let data = serde_json::to_vec_pretty(creds)?;
    write_file_atomic(&path, &data)?;
    Ok(())
}

/// 构造一个只更新它当初加载的那次登录的保存回调。对应 Go 版本
/// `WeReadSaver`：登出或者换了一个新登录账号，会让这个回调之后的任何
/// 保存请求失效，不会把一个过期的 token 刷新结果写回一个已经不存在、
/// 或已经属于别的账号的登录文件。
///
/// `expected` 在闭包第一次被调用且成功后会原地更新为刚保存的值，这样
/// 同一个回调可以被多次调用（token 多次刷新）而不会在第二次调用时把
/// 第一次调用自己的结果误判为"登录已改变"。
pub fn weread_saver(
    expected: WeReadCredentials,
) -> impl Fn(WeReadCredentials) -> Result<(), ConfigError> {
    let expected = Mutex::new(expected);
    move |next: WeReadCredentials| {
        let _guard = WEREAD_MUTEX.lock().expect("weread mutex poisoned");
        let mut expected = expected.lock().expect("weread saver mutex poisoned");

        let current = load_weread()?;
        // 昵称是另一个命令随时可能刷新的展示文本。如果把它也纳入比较，
        // 一次只更新了 token 的保存会被一次只更新了昵称的保存挡住，
        // 反之亦然——所以只比较账号和它的 token，昵称单独处理。
        let mut same_login = current.clone();
        same_login.name = expected.name.clone();
        if same_login != *expected {
            return Err(ConfigError::Other(
                "WeRead login changed; retry with the current account".to_string(),
            ));
        }
        let mut next = next;
        if next.name == expected.name {
            // 这次保存没有改动昵称：保留磁盘上可能更新的那个。
            next.name = current.name;
        }
        save_weread_locked(&next)?;
        *expected = next;
        Ok(())
    }
}

/// 删除保存的凭证，报告文件此前是否存在。
pub fn remove_weread() -> Result<bool, ConfigError> {
    let _guard = WEREAD_MUTEX.lock().expect("weread mutex poisoned");
    let path = weread_path()?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> WeReadCredentials {
        WeReadCredentials {
            vid: "1001".to_string(),
            access_token: "token-old".to_string(),
            refresh_token: "refresh-old".to_string(),
            device_id: "device-1".to_string(),
            name: String::new(),
        }
    }

    #[test]
    fn is_valid_requires_vid_refresh_token_and_device_id() {
        let mut c = WeReadCredentials::default();
        assert!(!c.is_valid());
        c.vid = "1".to_string();
        c.refresh_token = "r".to_string();
        c.device_id = "d".to_string();
        assert!(c.is_valid());
    }

    #[test]
    fn weread_credentials_roundtrip_via_json() {
        let creds = sample();
        let data = serde_json::to_vec(&creds).unwrap();
        let back: WeReadCredentials = serde_json::from_slice(&data).unwrap();
        assert_eq!(back, creds);
    }
}
