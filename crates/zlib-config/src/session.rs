//! 会话与配置的读写。对应 Go 版本的 `internal/config/config.go` + 会话相关部分。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::atomic::{AtomicWriteError, write_file_atomic};

#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("could not determine the home directory")]
    NoHomeDir,
    /// 没有保存过要加载的东西（文件不存在，或者存在但内容不完整/不
    /// 合法）。`weread.rs` 用它统一表达“未登录”这一类状态，调用方
    /// （`zlib-app`）据此映射成它自己的业务错误。
    #[error("not found")]
    NotFound,
    /// 一个不属于以上几类、人类可读的失败原因（例如
    /// `weread.rs` 里“登录已经改变，保存被拒绝”这种业务规则校验）。
    #[error("{0}")]
    Other(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    AtomicWrite(#[from] AtomicWriteError),
}

/// 会话与配置文件名：旧位置里只有这两个文件需要迁移。
const MANAGED_FILES: [&str; 2] = ["session.json", "config.json"];

/// Go 版本在**所有平台**都固定使用 `~/.config/zlib`（见 Go 的 `config.Dir`）。
/// 这里保持一致，这样同一台机器上 Go 版和 Rust 版共用同一份会话和配置，
/// 从 Go 版迁移过来的用户（尤其是 macOS / Windows）无需任何操作。
fn go_compatible_dir(home: &Path) -> PathBuf {
    home.join(".config").join("zlib")
}

/// 配置目录。首次调用时顺带把旧位置的文件迁移过来（每个进程只做一次）。
///
/// 旧位置是早先版本使用的平台目录（`dirs::config_dir()/zlib`：macOS 的
/// `~/Library/Application Support`、Windows 的 `%APPDATA%`，或设置了 `XDG_CONFIG_HOME`
/// 的 Linux）。迁移是尽力而为：失败不影响本次运行，只是用户需要重新登录。
fn config_dir() -> Result<PathBuf, ConfigError> {
    let home = dirs::home_dir().ok_or(ConfigError::NoHomeDir)?;
    let dir = go_compatible_dir(&home);
    static MIGRATED: OnceLock<()> = OnceLock::new();
    MIGRATED.get_or_init(|| {
        if let Some(legacy) = dirs::config_dir().map(|d| d.join("zlib")) {
            let _ = migrate_legacy_files(&legacy, &dir);
        }
    });
    Ok(dir)
}

/// 把 `legacy` 里存在、而 `dir` 里**不存在**的会话/配置文件复制到 `dir`。
/// 只复制、不删除旧文件（出了问题用户还能找回）；绝不覆盖 `dir` 里已有的文件
/// ——否则一次迁移就可能把用户新登录的会话换回旧的。返回实际复制的文件名。
pub(crate) fn migrate_legacy_files(
    legacy: &Path,
    dir: &Path,
) -> Result<Vec<&'static str>, ConfigError> {
    if legacy == dir {
        return Ok(Vec::new());
    }
    let mut copied = Vec::new();
    for name in MANAGED_FILES {
        let target = dir.join(name);
        if target.exists() {
            continue;
        }
        match std::fs::read(legacy.join(name)) {
            // 经过 write_file_atomic：原子落盘，Unix 上权限为 0600（会话文件含登录凭据）。
            Ok(data) => {
                write_file_atomic(&target, &data)?;
                copied.push(name);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(copied)
}

pub(crate) fn config_file_path(name: &str) -> Result<PathBuf, ConfigError> {
    Ok(config_dir()?.join(name))
}

/// 全局 CLI 偏好设置，对应 Go 版本的 `Config` 结构体。
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_login_email: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_mirrors: Vec<String>,
    /// 默认下载目录；未设置时使用当前工作目录（与 Go 版本一致）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_dir: Option<String>,
    /// 用户选定的首选域名（登录时使用；已登录时同步写入 session）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

pub fn config_path() -> Result<PathBuf, ConfigError> {
    config_file_path("config.json")
}

pub fn load_config() -> Result<Config, ConfigError> {
    let path = config_file_path("config.json")?;
    match std::fs::read(&path) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e.into()),
    }
}

pub fn save_config(config: &Config) -> Result<(), ConfigError> {
    let path = config_file_path("config.json")?;
    let data = serde_json::to_vec_pretty(config)?;
    write_file_atomic(&path, &data)?;
    Ok(())
}

/// 读取-修改-写回配置，保留文件里未被本次修改触碰的其它字段。
/// 对应 Go 版本的 `UpdateConfig`。真实实现中应该用文件锁或进程内 Mutex
/// 保护这个"读-改-写"的临界区，避免并发命令互相覆盖——这里用 `std::sync::Mutex`
/// 包一层给出骨架，正式实现可以升级为跨进程文件锁。
static CONFIG_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn update_config(change: impl FnOnce(&mut Config)) -> Result<(), ConfigError> {
    let _guard = CONFIG_MUTEX.lock().expect("config mutex poisoned");
    let mut config = load_config()?;
    change(&mut config);
    save_config(&config)
}

/// 登录会话：Cookie + 所用域名。对应 Go 版本的 session.json。
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Session {
    #[serde(default)]
    pub cookies: HashMap<String, String>,
    #[serde(default)]
    pub domain: String,
}

pub fn session_path() -> Result<PathBuf, ConfigError> {
    config_file_path("session.json")
}

pub fn load_session() -> Result<Session, ConfigError> {
    let path = session_path()?;
    match std::fs::read(&path) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Session::default()),
        Err(e) => Err(e.into()),
    }
}

pub fn save_session(session: &Session) -> Result<(), ConfigError> {
    let path = session_path()?;
    let data = serde_json::to_vec_pretty(session)?;
    write_file_atomic(&path, &data)?;
    Ok(())
}

pub fn clear_session() -> Result<(), ConfigError> {
    let path = session_path()?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 注意：这几个测试直接命中真实的 config_dir()，在 CI 隔离环境下可接受；
    // 正式实现建议把目录解析做成可注入的参数，便于每个测试使用独立临时目录,
    // 不污染开发者本机的 ~/.config/zlib。这里为骨架简化。

    #[test]
    fn config_dir_is_the_go_compatible_dot_config_on_every_platform() {
        let dir = go_compatible_dir(Path::new("/home/me"));
        assert_eq!(dir, Path::new("/home/me/.config/zlib"));
        let dir = go_compatible_dir(Path::new(r"C:\Users\me"));
        assert!(dir.ends_with(Path::new(".config").join("zlib")), "{dir:?}");
    }

    #[test]
    fn migration_copies_files_missing_from_the_new_dir() {
        let root = tempfile::tempdir().unwrap();
        let (legacy, dir) = (root.path().join("legacy"), root.path().join("new"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join("session.json"),
            br#"{"cookies":{"remix_userid":"1"},"domain":"https://z-lib.gd"}"#,
        )
        .unwrap();
        std::fs::write(legacy.join("config.json"), br#"{"theme":"nord"}"#).unwrap();

        let copied = migrate_legacy_files(&legacy, &dir).unwrap();
        assert_eq!(copied, vec!["session.json", "config.json"]);
        assert_eq!(
            std::fs::read(dir.join("config.json")).unwrap(),
            br#"{"theme":"nord"}"#
        );
        assert!(legacy.join("session.json").exists(), "只复制，不删除旧文件");
    }

    #[test]
    fn migration_never_overwrites_an_existing_file() {
        let root = tempfile::tempdir().unwrap();
        let (legacy, dir) = (root.path().join("legacy"), root.path().join("new"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(legacy.join("session.json"), b"OLD").unwrap();
        std::fs::write(dir.join("session.json"), b"NEW-LOGIN").unwrap();
        std::fs::write(legacy.join("config.json"), b"legacy-config").unwrap();

        let copied = migrate_legacy_files(&legacy, &dir).unwrap();
        assert_eq!(
            copied,
            vec!["config.json"],
            "已有的 session.json 不能被旧文件覆盖"
        );
        assert_eq!(
            std::fs::read(dir.join("session.json")).unwrap(),
            b"NEW-LOGIN"
        );
    }

    #[test]
    fn migration_is_a_noop_without_a_legacy_dir_or_when_both_are_the_same() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("new");
        assert!(
            migrate_legacy_files(&root.path().join("does-not-exist"), &dir)
                .unwrap()
                .is_empty()
        );
        assert!(!dir.exists(), "没有旧文件时不应凭空创建目录");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("session.json"), b"x").unwrap();
        assert!(
            migrate_legacy_files(&dir, &dir).unwrap().is_empty(),
            "旧位置与新位置相同（Linux 默认）：什么都不做"
        );
    }

    #[test]
    fn migration_only_touches_session_and_config_files() {
        let root = tempfile::tempdir().unwrap();
        let (legacy, dir) = (root.path().join("legacy"), root.path().join("new"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join(".env"), b"ZLIB_DOMAIN=x").unwrap();
        std::fs::write(legacy.join("other.txt"), b"x").unwrap();
        assert!(migrate_legacy_files(&legacy, &dir).unwrap().is_empty());
        assert!(!dir.join(".env").exists() && !dir.join("other.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_migrated_session_keeps_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let (legacy, dir) = (root.path().join("legacy"), root.path().join("new"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("session.json"), b"{}").unwrap();
        // 旧文件故意设成宽松权限：迁移后的副本不能继承它（会话里是登录凭据）。
        std::fs::set_permissions(
            legacy.join("session.json"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        migrate_legacy_files(&legacy, &dir).unwrap();
        let mode = std::fs::metadata(dir.join("session.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn default_config_has_no_mirrors() {
        let c = Config::default();
        assert!(c.user_mirrors.is_empty());
    }

    #[test]
    fn session_roundtrip_via_atomic_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut cookies = HashMap::new();
        cookies.insert("k".to_string(), "v".to_string());
        let session = Session {
            cookies,
            domain: "https://z-lib.gd".to_string(),
        };
        let data = serde_json::to_vec_pretty(&session).unwrap();
        write_file_atomic(&path, &data).unwrap();

        let loaded: Session = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded.domain, "https://z-lib.gd");
    }
}
