//! 配置存储：**一个配置目录**，加上在它里面读写会话、配置、凭证的方法。
//!
//! # 为什么要有它
//!
//! 以前这些读写都是自由函数（`load_config()`、`save_session(..)`），每次调用都自己去解析
//! "配置目录在哪"——读 `HOME`、拼 `~/.config/zlib`、顺带做旧位置迁移。结果是：
//!
//! - 任何用到它们的测试都会读写**开发机上真实的** `~/.config/zlib`（旧的测试注释自己就承认了这一点）；
//!   本机登录过，`load_client_without_session_reports_not_logged_in` 这类测试就会悄悄跳过断言；
//! - "配置目录"是一个隐式的全局事实，没有任何地方能让调用方换一个。
//!
//! [`ConfigStore`] 把这个事实变成一个**值**：`ConfigStore::at(临时目录)` 得到一个与真实配置
//! 完全隔离的存储，测试再也不会碰到 `~/.config`；生产代码用 [`ConfigStore::open_default`]
//! 得到真实位置的那一份。以前那些隐式指向真实配置目录的自由函数（`load_config()` 等）已经删除：
//! 想读写配置，就必须先拿到一个 `ConfigStore`——也就是说，必须有人明确说出"用哪个目录"。
//!
//! # 并发
//!
//! `update_config` 是"读-改-写"，用一个进程内的互斥锁串行化，避免同一进程里的并发命令互相覆盖。
//! 这把锁是**进程级**的（不是每个存储一把）：它保护的是"同一个文件不被两个线程同时改写"，
//! 而不同存储指向不同目录时多串行一点不影响正确性，换来的是实现简单、没有锁的生命周期问题。
//! 跨进程的并发（另一个 CLI 进程、MCP 服务器同时运行）靠的是原子写入：读者只会看到旧文件或新文件，
//! 不会看到半截内容，但两个进程同时"读-改-写"仍可能丢失其中一次修改——这是现有行为，没有改变。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::atomic::write_file_atomic;
use crate::session::{Config, ConfigError, Session};

/// 会话文件名。
const SESSION_FILE: &str = "session.json";
/// 偏好配置文件名。
const CONFIG_FILE: &str = "config.json";

/// 保护 `config.json` 的"读-改-写"临界区。见模块文档的"并发"一节。
static CONFIG_MUTEX: Mutex<()> = Mutex::new(());

/// 当前用户的家目录。
///
/// 这是整个工作区里**唯一**直接问"家目录在哪"的地方（`dirs` 内部会读 `HOME` / `USERPROFILE`），
/// 由启动器调用一次，其余代码通过应用上下文拿到结果，不再各自去读环境。
pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// 一个配置目录，以及在它里面读写会话、偏好配置、WeRead 凭证的方法。
///
/// 克隆很便宜（只复制一个路径）。构造本身**不碰磁盘**：目录在第一次写入时才会被创建。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigStore {
    dir: PathBuf,
}

impl ConfigStore {
    /// 以指定目录为存储位置。测试用临时目录，生产代码用 [`ConfigStore::open_default`]。
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// 打开真实的默认位置（`~/.config/zlib`，与 Go 版本一致）。
    ///
    /// 每个进程第一次调用时，顺带把旧位置的会话/配置文件迁移过来（尽力而为，失败不影响本次运行，
    /// 见 `session::config_dir`）。所以**应该由启动器在进入子命令时尽早调用一次**，
    /// 迁移就发生在启动阶段，而不是藏在第一次读配置的深处。
    pub fn open_default() -> Result<Self, ConfigError> {
        Ok(Self::at(crate::session::config_dir()?))
    }

    /// 配置目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 目录里某个文件的完整路径。
    pub(crate) fn path_of(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    // ---- config.json -------------------------------------------------------

    pub fn config_path(&self) -> PathBuf {
        self.path_of(CONFIG_FILE)
    }

    /// 读取偏好配置；文件不存在时返回默认值，内容损坏时返回错误（不会静默当作空配置）。
    pub fn load_config(&self) -> Result<Config, ConfigError> {
        match std::fs::read(self.config_path()) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save_config(&self, config: &Config) -> Result<(), ConfigError> {
        let data = serde_json::to_vec_pretty(config)?;
        write_file_atomic(&self.config_path(), &data)?;
        Ok(())
    }

    /// 读取-修改-写回配置，保留文件里未被本次修改触碰的其它字段。对应 Go 版本的 `UpdateConfig`。
    ///
    /// 读取失败（比如文件损坏）时直接返回错误，**不会**用一份空配置覆盖掉用户的文件。
    pub fn update_config(&self, change: impl FnOnce(&mut Config)) -> Result<(), ConfigError> {
        let _guard = CONFIG_MUTEX.lock().expect("config mutex poisoned");
        let mut config = self.load_config()?;
        change(&mut config);
        self.save_config(&config)
    }

    // ---- session.json ------------------------------------------------------

    pub fn session_path(&self) -> PathBuf {
        self.path_of(SESSION_FILE)
    }

    /// 读取登录会话；文件不存在时返回空会话（表示"未登录"），内容损坏时返回错误。
    pub fn load_session(&self) -> Result<Session, ConfigError> {
        match std::fs::read(self.session_path()) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Session::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// 原子地保存会话（Unix 上权限为 0600，里面是登录凭据）。
    pub fn save_session(&self, session: &Session) -> Result<(), ConfigError> {
        let data = serde_json::to_vec_pretty(session)?;
        write_file_atomic(&self.session_path(), &data)?;
        Ok(())
    }

    /// 删除保存的会话。文件本来就不存在不算错误（登出应该是幂等的）。
    pub fn clear_session(&self) -> Result<(), ConfigError> {
        match std::fs::remove_file(self.session_path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// 一个与真实 `~/.config` 完全隔离的存储。目录故意是尚不存在的子目录，
    /// 这样顺带验证"写入时才创建目录"。返回的 `TempDir` 要一直活到测试结束。
    fn temp_store() -> (tempfile::TempDir, ConfigStore) {
        let root = tempfile::tempdir().unwrap();
        let store = ConfigStore::at(root.path().join("zlib"));
        (root, store)
    }

    fn session(domain: &str) -> Session {
        Session {
            cookies: HashMap::from([("remix_userid".to_string(), "1".to_string())]),
            domain: domain.to_string(),
        }
    }

    #[test]
    fn a_fresh_store_reads_as_defaults_and_creates_nothing() {
        let (_root, store) = temp_store();
        let config = store.load_config().unwrap();
        assert!(config.theme.is_none() && config.user_mirrors.is_empty());
        let s = store.load_session().unwrap();
        assert!(s.cookies.is_empty() && s.domain.is_empty());
        assert!(!store.dir().exists(), "只读不应该创建目录");
    }

    #[test]
    fn paths_live_inside_the_store_directory() {
        let (_root, store) = temp_store();
        assert_eq!(store.config_path(), store.dir().join("config.json"));
        assert_eq!(store.session_path(), store.dir().join("session.json"));
    }

    #[test]
    fn config_roundtrips_and_the_directory_is_created_on_first_write() {
        let (_root, store) = temp_store();
        store
            .save_config(&Config {
                theme: Some("nord".into()),
                user_mirrors: vec!["a.example".into()],
                ..Config::default()
            })
            .unwrap();
        assert!(store.dir().is_dir());
        let loaded = store.load_config().unwrap();
        assert_eq!(loaded.theme.as_deref(), Some("nord"));
        assert_eq!(loaded.user_mirrors, ["a.example"]);
    }

    #[test]
    fn update_config_keeps_the_fields_it_did_not_touch() {
        let (_root, store) = temp_store();
        store
            .save_config(&Config {
                theme: Some("nord".into()),
                download_dir: Some("/books".into()),
                ..Config::default()
            })
            .unwrap();

        store
            .update_config(|c| c.domain = Some("https://z-lib.gd".into()))
            .unwrap();

        let loaded = store.load_config().unwrap();
        assert_eq!(loaded.domain.as_deref(), Some("https://z-lib.gd"));
        assert_eq!(loaded.theme.as_deref(), Some("nord"), "没碰的字段必须保留");
        assert_eq!(loaded.download_dir.as_deref(), Some("/books"));
    }

    #[test]
    fn a_corrupt_config_is_reported_and_never_overwritten_by_update_config() {
        // 失败模式：配置文件被手改坏了。读取必须报错（而不是当作空配置），
        // 更重要的是 `update_config` 不能在读失败之后用"空配置 + 本次修改"把用户的文件盖掉。
        let (_root, store) = temp_store();
        std::fs::create_dir_all(store.dir()).unwrap();
        std::fs::write(store.config_path(), b"{ this is not json").unwrap();

        assert!(matches!(store.load_config(), Err(ConfigError::Json(_))));
        let err = store.update_config(|c| c.theme = Some("x".into()));
        assert!(matches!(err, Err(ConfigError::Json(_))));
        assert_eq!(
            std::fs::read(store.config_path()).unwrap(),
            b"{ this is not json",
            "读失败后不能写回"
        );
    }

    #[test]
    fn concurrent_updates_do_not_lose_each_other() {
        // 失败模式：多个线程同时"读-改-写"，没有互斥时后写的会盖掉先写的，丢失更新。
        let (_root, store) = temp_store();
        std::thread::scope(|scope| {
            for i in 0..16 {
                let store = &store;
                scope.spawn(move || {
                    store
                        .update_config(|c| c.user_mirrors.push(format!("m{i}.example")))
                        .unwrap();
                });
            }
        });
        let mut mirrors = store.load_config().unwrap().user_mirrors;
        mirrors.sort();
        let mut expected: Vec<String> = (0..16).map(|i| format!("m{i}.example")).collect();
        expected.sort();
        assert_eq!(mirrors, expected);
    }

    #[test]
    fn session_roundtrips_and_clearing_is_idempotent() {
        let (_root, store) = temp_store();
        store.clear_session().unwrap(); // 什么都没有时登出不是错误

        store.save_session(&session("https://z-lib.gd")).unwrap();
        let loaded = store.load_session().unwrap();
        assert_eq!(loaded.domain, "https://z-lib.gd");
        assert_eq!(loaded.cookies["remix_userid"], "1");

        store.clear_session().unwrap();
        assert!(store.load_session().unwrap().cookies.is_empty());
        store.clear_session().unwrap(); // 再清一次仍然成功
    }

    #[test]
    fn a_corrupt_session_is_an_error_not_a_silent_logout() {
        let (_root, store) = temp_store();
        std::fs::create_dir_all(store.dir()).unwrap();
        std::fs::write(store.session_path(), b"garbage").unwrap();
        assert!(matches!(store.load_session(), Err(ConfigError::Json(_))));
    }

    #[test]
    fn two_stores_do_not_see_each_others_data() {
        // 这正是引入 ConfigStore 的原因：测试之间、测试与开发机真实配置之间互不可见。
        let (_a_root, a) = temp_store();
        let (_b_root, b) = temp_store();
        a.save_session(&session("https://z-lib.gd")).unwrap();
        a.save_config(&Config {
            theme: Some("nord".into()),
            ..Config::default()
        })
        .unwrap();

        assert!(b.load_session().unwrap().cookies.is_empty());
        assert!(b.load_config().unwrap().theme.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn the_session_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, store) = temp_store();
        store.save_session(&session("https://z-lib.gd")).unwrap();
        let mode = std::fs::metadata(store.session_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "会话里是登录凭据");
    }
}
