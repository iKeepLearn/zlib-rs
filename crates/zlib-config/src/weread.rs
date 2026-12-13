//! WeRead（微信读书）登录凭证的持久化。对应 Go 版本
//! `internal/config/weread.go`。
//!
//! 设计取舍：这个结构体是 `zlib-config` 自己定义的 [`WeReadCredentials`]，
//! 字段形状与 `zlib-weread::Credentials` 一一对应，但类型上完全独立——
//! `zlib-config` 是纯粹的持久化层，不依赖任何领域 crate（跟
//! [`crate::session::Session`] 对 Z-Library 登录会话的处理方式一致：那个
//! 结构体也是自己定义的 `cookies`/`domain`，不依赖 `zlib-eapi::Client`）。
//! `zlib-app` 是唯一知道 `zlib_config::WeReadCredentials` 和
//! `zlib_weread::Credentials` 两边类型、负责相互转换的地方——这跟
//! `zlib-app::MetaService` 是唯一知道 `zlib-metasource`/`zlib-ebookmeta`
//! 两边类型的既有模式完全一致。

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::atomic::write_file_atomic;
use crate::session::ConfigError;
use crate::store::ConfigStore;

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

/// WeRead 凭证的文件名。
const WEREAD_FILE: &str = "weread.json";

/// 并发写入保护：对应 Go 版本包级别的 `wereadMu`。真实实现应该升级为
/// 跨进程文件锁（另一个 CLI 进程、MCP 服务器同时运行时），这里先给出
/// 进程内 Mutex 的骨架，和 `store.rs` 对 config.json 的处理方式一致。
static WEREAD_MUTEX: Mutex<()> = Mutex::new(());

impl ConfigStore {
    /// WeRead 凭证保存到的路径。
    pub fn weread_path(&self) -> PathBuf {
        self.path_of(WEREAD_FILE)
    }

    /// 返回保存的 WeRead 凭证。文件不存在，或者存在但不完整
    /// （[`WeReadCredentials::is_valid`] 为假），报告 [`ConfigError::NotFound`]——
    /// 调用方（`zlib-app`）据此映射成它自己的"未登录"错误，就像 Go 版本
    /// `LoadWeRead` 报告 `weread.ErrNotLoggedIn` 一样。
    pub fn load_weread(&self) -> Result<WeReadCredentials, ConfigError> {
        match std::fs::read(self.weread_path()) {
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
    pub fn save_weread(&self, creds: &WeReadCredentials) -> Result<(), ConfigError> {
        let _guard = WEREAD_MUTEX.lock().expect("weread mutex poisoned");
        self.save_weread_locked(creds)
    }

    /// 调用方必须已经持有 `WEREAD_MUTEX`。
    fn save_weread_locked(&self, creds: &WeReadCredentials) -> Result<(), ConfigError> {
        let data = serde_json::to_vec_pretty(creds)?;
        write_file_atomic(&self.weread_path(), &data)?;
        Ok(())
    }

    /// 构造一个只更新它当初加载的那次登录的保存回调。对应 Go 版本
    /// `WeReadSaver`：登出或者换了一个新登录账号，会让这个回调之后的任何
    /// 保存请求失效，不会把一个过期的 token 刷新结果写回一个已经不存在、
    /// 或已经属于别的账号的登录文件。
    ///
    /// 返回的回调只持有存储路径的一份拷贝，不借用 `self`（`use<>` 明确声明这一点：
    /// edition 2024 里返回位置的 `impl Trait` 默认会捕获 `&self` 的生命周期，
    /// 那样回调就不能被送进需要 `'static` 的异步任务）。
    pub fn weread_saver(
        &self,
        expected: WeReadCredentials,
    ) -> impl Fn(WeReadCredentials) -> Result<(), ConfigError> + use<> {
        let store = self.clone();
        let expected = Mutex::new(expected);
        move |next: WeReadCredentials| saver_step(&store, &expected, next)
    }

    /// 删除保存的凭证，报告文件此前是否存在。
    pub fn remove_weread(&self) -> Result<bool, ConfigError> {
        let _guard = WEREAD_MUTEX.lock().expect("weread mutex poisoned");
        match std::fs::remove_file(self.weread_path()) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

/// `weread_saver` 回调的一次执行。
///
/// `expected` 在成功后会原地更新为刚保存的值，这样同一个回调可以被多次调用
/// （token 多次刷新）而不会在第二次调用时把第一次调用自己的结果误判为"登录已改变"。
fn saver_step(
    store: &ConfigStore,
    expected: &Mutex<WeReadCredentials>,
    next: WeReadCredentials,
) -> Result<(), ConfigError> {
    let _guard = WEREAD_MUTEX.lock().expect("weread mutex poisoned");
    let mut expected = expected.lock().expect("weread saver mutex poisoned");

    let current = store.load_weread()?;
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
    store.save_weread_locked(&next)?;
    *expected = next;
    Ok(())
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

    // ---- 存储级别的测试：用临时目录，不碰真实的 ~/.config/zlib ----------------

    fn temp_store() -> (tempfile::TempDir, ConfigStore) {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::at(root.path().join("zlib"));
        (root, store)
    }

    fn other_account() -> WeReadCredentials {
        WeReadCredentials {
            vid: "2002".to_string(),
            access_token: "token-b".to_string(),
            refresh_token: "refresh-b".to_string(),
            device_id: "device-2".to_string(),
            name: String::new(),
        }
    }

    #[test]
    fn nothing_saved_means_not_logged_in() {
        let (_root, store) = temp_store();
        assert!(matches!(store.load_weread(), Err(ConfigError::NotFound)));
    }

    #[test]
    fn an_incomplete_credentials_file_counts_as_not_logged_in() {
        // 失败模式：文件在，但缺 refresh_token，签不出 access token——必须当作"未登录"，
        // 不能把它当成一次有效登录交给上层去徒劳地刷新。
        let (_root, store) = temp_store();
        std::fs::create_dir_all(store.dir()).unwrap();
        std::fs::write(
            store.weread_path(),
            br#"{"vid":"1001","refresh_token":"","device_id":"device-1"}"#,
        )
        .unwrap();
        assert!(matches!(store.load_weread(), Err(ConfigError::NotFound)));
    }

    #[test]
    fn credentials_roundtrip_and_removal_reports_whether_a_file_existed() {
        let (_root, store) = temp_store();
        store.save_weread(&sample()).unwrap();
        assert_eq!(store.load_weread().unwrap(), sample());

        assert!(store.remove_weread().unwrap(), "第一次删除：文件存在");
        assert!(!store.remove_weread().unwrap(), "第二次删除：已经没有了");
        assert!(matches!(store.load_weread(), Err(ConfigError::NotFound)));
    }

    #[test]
    fn the_saver_persists_every_refresh_for_the_login_it_was_built_for() {
        let (_root, store) = temp_store();
        store.save_weread(&sample()).unwrap();
        let save = store.weread_saver(sample());

        let mut refreshed = sample();
        refreshed.access_token = "token-new".to_string();
        save(refreshed.clone()).unwrap();
        assert_eq!(store.load_weread().unwrap().access_token, "token-new");

        // 同一个回调再次保存必须成功：第一次保存自己的结果不能被误判成"登录已改变"。
        refreshed.access_token = "token-newer".to_string();
        save(refreshed).unwrap();
        assert_eq!(store.load_weread().unwrap().access_token, "token-newer");
    }

    #[test]
    fn the_saver_refuses_to_overwrite_a_login_that_changed_in_the_meantime() {
        // 失败模式：旧账号的 token 刷新慢了一步，用户已经换了账号登录。
        // 把旧账号刷新出来的 token 写回去，会让新账号的登录文件变成旧账号的。
        let (_root, store) = temp_store();
        store.save_weread(&sample()).unwrap();
        let save = store.weread_saver(sample());

        store.save_weread(&other_account()).unwrap();

        let mut stale = sample();
        stale.access_token = "token-from-old-account".to_string();
        let err = save(stale).unwrap_err();
        assert!(
            matches!(&err, ConfigError::Other(msg) if msg.contains("login changed")),
            "{err:?}"
        );
        assert_eq!(
            store.load_weread().unwrap(),
            other_account(),
            "新账号的文件不能被改动"
        );
    }

    #[test]
    fn the_saver_does_not_resurrect_a_login_after_logout() {
        // 失败模式：用户登出之后，一个还在途中的 token 刷新完成了。
        // 它不能把刚删掉的凭证文件又写回磁盘。
        let (_root, store) = temp_store();
        store.save_weread(&sample()).unwrap();
        let save = store.weread_saver(sample());

        store.remove_weread().unwrap();

        let mut refreshed = sample();
        refreshed.access_token = "token-new".to_string();
        assert!(matches!(save(refreshed), Err(ConfigError::NotFound)));
        assert!(!store.weread_path().exists(), "登出后文件不能被重新创建");
    }

    #[test]
    fn a_nickname_refreshed_elsewhere_survives_a_token_only_save() {
        // 另一个命令刚把昵称更新成了 Alice；这次保存只刷新 token，不能把昵称改回空。
        let (_root, store) = temp_store();
        store.save_weread(&sample()).unwrap();
        let save = store.weread_saver(sample());

        let mut renamed = sample();
        renamed.name = "Alice".to_string();
        store.save_weread(&renamed).unwrap();

        let mut refreshed = sample();
        refreshed.access_token = "token-new".to_string();
        save(refreshed).unwrap();

        let loaded = store.load_weread().unwrap();
        assert_eq!(loaded.access_token, "token-new");
        assert_eq!(loaded.name, "Alice");
    }

    #[test]
    fn the_saver_can_outlive_the_store_it_was_created_from() {
        // `use<>` 的意义：回调不借用存储，可以被移动到别处（比如 `'static` 的异步任务里）。
        fn assert_static<T: 'static>(_: &T) {}
        let (_root, store) = temp_store();
        store.save_weread(&sample()).unwrap();
        let save = store.weread_saver(sample());
        drop(store);
        assert_static(&save);
    }
}
