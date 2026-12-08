//! 设置用例：主题、默认下载目录、首选域名、用户信任的镜像、上次登录邮箱。
//!
//! 前端（CLI/TUI/MCP）不直接依赖 `zlib-config`——持久化细节收口在应用服务层，
//! 这样前端既不会各自重新发明“读-改-写 config.json”，也不会绕过域名校验。

use std::path::{Path, PathBuf};

use zlib_config::{load_config, load_session, save_session, update_config};
use zlib_core::{parse_allowed_domain, parse_mirror_origin, set_user_mirrors};

use crate::errors::{AppError, Result};

/// 内置默认域名。
pub const DEFAULT_DOMAIN: &str = "https://z-lib.gd";

/// 环境变量优先于 config.json（与 Go 版本的 `ZLIB_THEME` / `ZLIB_DOWNLOAD_DIR` 一致），
/// 这样临时覆盖不需要改动已保存的偏好。
const THEME_ENV: &str = "ZLIB_THEME";
const DOWNLOAD_DIR_ENV: &str = "ZLIB_DOWNLOAD_DIR";
const COVERS_ENV: &str = "ZLIB_COVERS";

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 解析 `ZLIB_COVERS`：只有明确写了"关"的值才关闭，其它（包括没设置、写错）都保持默认开启。
fn covers_flag(value: Option<&str>) -> bool {
    !matches!(
        value.map(str::to_ascii_lowercase).as_deref(),
        Some("off" | "0" | "false" | "no" | "none" | "disable" | "disabled")
    )
}

fn invalid_input(message: impl Into<String>) -> AppError {
    AppError::InvalidInput(message.into())
}

pub struct SettingsService;

impl SettingsService {
    /// 环境变量 `ZLIB_THEME` 的值（若设置）。主题选择器据此提示“环境变量覆盖了已保存偏好”。
    pub fn theme_override() -> Option<String> {
        env_nonempty(THEME_ENV)
    }

    /// 生效的主题名：环境变量 > 已保存偏好。校验由前端负责（它拥有主题表）。
    pub fn theme() -> Option<String> {
        Self::theme_override().or_else(|| load_config().ok().and_then(|c| c.theme))
    }

    pub fn saved_theme() -> Option<String> {
        load_config().ok().and_then(|c| c.theme)
    }

    pub fn set_theme(name: &str) -> Result<()> {
        update_config(|c| c.theme = Some(name.to_string())).map_err(AppError::from)
    }

    /// 是否在终端界面里显示封面。默认开；`ZLIB_COVERS=off`（也接受 `0` / `false` / `no`）关闭。
    ///
    /// 封面会向第三方 CDN 发请求（每本书一张），而且部分终端不支持图片协议、只能退化成字符画，
    /// 所以必须有一个明确的开关，用户不想要时能一句话关掉。
    pub fn covers_enabled() -> bool {
        covers_flag(env_nonempty(COVERS_ENV).as_deref())
    }

    /// 环境变量 `ZLIB_DOWNLOAD_DIR` 的值（若设置）。
    pub fn download_dir_env() -> Option<PathBuf> {
        env_nonempty(DOWNLOAD_DIR_ENV).map(PathBuf::from)
    }

    /// `config.json` 里保存的默认下载目录（不含环境变量）。
    pub fn saved_download_dir() -> Option<PathBuf> {
        load_config()
            .ok()
            .and_then(|c| c.download_dir)
            .map(PathBuf::from)
    }

    /// 生效的默认下载目录：环境变量 > 已保存；`None` 表示未设置（调用方回退到当前目录）。
    pub fn download_dir() -> Option<PathBuf> {
        Self::download_dir_env().or_else(Self::saved_download_dir)
    }

    /// 会话与配置文件所在目录（用于展示）。
    pub fn config_dir() -> Option<PathBuf> {
        zlib_config::config_path()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
    }

    /// 保存默认下载目录。目录必须已存在——否则下载会在很久以后才失败，
    /// 离设置它的地方很远，用户很难联想到原因。
    pub fn set_download_dir(dir: &Path) -> Result<PathBuf> {
        let dir = std::path::absolute(dir).map_err(|e| invalid_input(e.to_string()))?;
        if !dir.is_dir() {
            return Err(invalid_input(format!(
                "{} is not an existing directory",
                dir.display()
            )));
        }
        let text = dir.to_string_lossy().into_owned();
        update_config(|c| c.download_dir = Some(text.clone())).map_err(AppError::from)?;
        Ok(dir)
    }

    pub fn last_login_email() -> Option<String> {
        load_config()
            .ok()
            .and_then(|c| c.last_login_email)
            .filter(|e| !e.is_empty())
    }

    pub fn remember_login_email(email: &str) -> Result<()> {
        update_config(|c| c.last_login_email = Some(email.trim().to_string()))
            .map_err(AppError::from)
    }

    pub fn preferred_domain() -> Option<String> {
        load_config()
            .ok()
            .and_then(|c| c.domain)
            .filter(|d| !d.is_empty())
    }

    /// 把用户保存的镜像装进进程内的信任表。任何会解析域名的入口都必须先调用它，
    /// 否则一个已保存的镜像域名会在下次启动时被当成“不在允许列表”而拒绝。
    /// 部分条目无效时其余仍然生效（与 `set_user_mirrors` 的语义一致）。
    pub fn install_user_mirrors() {
        if let Ok(config) = load_config() {
            let _ = set_user_mirrors(&config.user_mirrors);
        }
    }

    pub fn user_mirrors() -> Vec<String> {
        load_config().map(|c| c.user_mirrors).unwrap_or_default()
    }

    /// 校验并保存首选域名；已登录时同步更新 session，使当前会话立即改用新域名
    /// （Cookie 原样保留）。返回规范化后的 origin。
    pub fn set_preferred_domain(raw: &str) -> Result<String> {
        Self::install_user_mirrors();
        let domain = parse_allowed_domain(raw)
            .map_err(AppError::from)?
            .into_inner();
        update_config(|c| c.domain = Some(domain.clone())).map_err(AppError::from)?;
        let mut session = load_session().map_err(AppError::from)?;
        if !session.cookies.is_empty() {
            session.domain = domain.clone();
            save_session(&session).map_err(AppError::from)?;
        }
        Ok(domain)
    }

    /// 信任一个新镜像（精确 host，不含子域）。返回规范化 origin。
    pub fn add_user_mirror(raw: &str) -> Result<String> {
        let origin = parse_mirror_origin(raw).map_err(AppError::from)?;
        update_config(|c| {
            if !c.user_mirrors.contains(&origin) {
                c.user_mirrors.push(origin.clone());
            }
        })
        .map_err(AppError::from)?;
        Self::install_user_mirrors();
        Ok(origin)
    }

    /// 取消信任一个镜像。若它正是首选域名/当前会话域名，回退到内置默认域名——
    /// 否则下一次启动会因为“域名不再被信任”而无法加载会话。
    pub fn remove_user_mirror(origin: &str) -> Result<()> {
        update_config(|c| {
            c.user_mirrors.retain(|m| m != origin);
            if c.domain.as_deref() == Some(origin) {
                c.domain = None;
            }
        })
        .map_err(AppError::from)?;
        let mut session = load_session().map_err(AppError::from)?;
        if session.domain == origin {
            session.domain = DEFAULT_DOMAIN.to_string();
            if !session.cookies.is_empty() {
                save_session(&session).map_err(AppError::from)?;
            }
        }
        Self::install_user_mirrors();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_download_dir_rejects_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        let err = SettingsService::set_download_dir(&missing).unwrap_err();
        assert!(
            err.to_string().contains("not an existing directory"),
            "{err}"
        );
    }

    #[test]
    fn set_download_dir_rejects_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(SettingsService::set_download_dir(&file).is_err());
    }

    #[test]
    fn env_nonempty_ignores_blank_values() {
        unsafe { std::env::set_var("ZLIB_TEST_BLANK_VALUE", "   ") };
        assert_eq!(env_nonempty("ZLIB_TEST_BLANK_VALUE"), None);
        unsafe { std::env::set_var("ZLIB_TEST_BLANK_VALUE", " x ") };
        assert_eq!(env_nonempty("ZLIB_TEST_BLANK_VALUE").as_deref(), Some("x"));
        unsafe { std::env::remove_var("ZLIB_TEST_BLANK_VALUE") };
    }

    #[test]
    fn covers_are_on_unless_explicitly_turned_off() {
        assert!(covers_flag(None));
        for on in ["on", "1", "true", "yes", "auto", "halfblocks", "garbage"] {
            assert!(covers_flag(Some(on)), "{on} must not disable covers");
        }
        for off in ["off", "OFF", "Off", "0", "false", "No", "none", "disabled"] {
            assert!(!covers_flag(Some(off)), "{off} must disable covers");
        }
    }
}
