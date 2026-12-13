//! 设置用例：主题、默认下载目录、首选域名、用户信任的镜像、上次登录邮箱。
//!
//! 前端（CLI/TUI/MCP）不直接依赖 `zlib-config`——持久化细节收口在应用服务层，
//! 这样前端既不会各自重新发明“读-改-写 config.json”，也不会绕过域名校验。
//!
//! 入口是 [`SettingsApi`]（`ctx.settings()`）：绑定到一个 [`AppContext`] 的服务。
//!
//! 环境变量与配置文件的合并（优先级、空白值、来源）由 `zlib-config` 的 [`Settings::resolve`]
//! 完成，这里只是把它的结果按旧的方法形状交出去。

use std::path::{Path, PathBuf};

use zlib_domain::DomainError;
use zlib_eapi::ClientError;

use crate::context::AppContext;
use crate::errors::{AppError, Result};

/// 内置默认域名。
pub const DEFAULT_DOMAIN: &str = "https://z-lib.gd";

fn invalid_input(message: impl Into<String>) -> AppError {
    AppError::InvalidInput(message.into())
}

fn domain_error(err: DomainError) -> AppError {
    AppError::Client(ClientError::from(err))
}

/// 绑定到一个 [`AppContext`] 的设置服务。
pub struct SettingsApi<'a> {
    ctx: &'a AppContext,
}

impl<'a> SettingsApi<'a> {
    pub(crate) fn new(ctx: &'a AppContext) -> Self {
        Self { ctx }
    }

    /// 环境变量 `ZLIB_THEME` 的值（若设置）。主题选择器据此提示“环境变量覆盖了已保存偏好”。
    pub fn theme_override(&self) -> Option<String> {
        self.ctx
            .resolved_settings()
            .theme
            .filter(|t| t.is_from_env())
            .map(|t| t.value)
    }

    /// 生效的主题名：环境变量 > 已保存偏好。校验由前端负责（它拥有主题表）。
    pub fn theme(&self) -> Option<String> {
        self.ctx.resolved_settings().theme.map(|t| t.value)
    }

    pub fn saved_theme(&self) -> Option<String> {
        self.ctx.config_lenient().theme
    }

    pub fn set_theme(&self, name: &str) -> Result<()> {
        self.ctx
            .store()
            .update_config(|c| c.theme = Some(name.to_string()))
            .map_err(AppError::from)
    }

    /// 是否在终端界面里显示封面。默认开；`ZLIB_COVERS=off`（也接受 `0` / `false` / `no`）关闭。
    ///
    /// 封面会向第三方 CDN 发请求（每本书一张），而且部分终端不支持图片协议、只能退化成字符画，
    /// 所以必须有一个明确的开关，用户不想要时能一句话关掉。
    pub fn covers_enabled(&self) -> bool {
        self.ctx.resolved_settings().covers_enabled.value
    }

    /// 环境变量 `ZLIB_DOWNLOAD_DIR` 的值（若设置）。
    pub fn download_dir_env(&self) -> Option<PathBuf> {
        self.ctx
            .resolved_settings()
            .download_dir
            .filter(|d| d.is_from_env())
            .map(|d| d.value)
    }

    /// `config.json` 里保存的默认下载目录（不含环境变量）。
    pub fn saved_download_dir(&self) -> Option<PathBuf> {
        self.ctx.config_lenient().download_dir.map(PathBuf::from)
    }

    /// 生效的默认下载目录：环境变量 > 已保存；`None` 表示未设置（调用方回退到当前目录）。
    pub fn download_dir(&self) -> Option<PathBuf> {
        self.ctx.resolved_settings().download_dir.map(|d| d.value)
    }

    /// 会话与配置文件所在目录（用于展示）。
    pub fn config_dir(&self) -> Option<PathBuf> {
        Some(self.ctx.store().dir().to_path_buf())
    }

    /// 保存默认下载目录。目录必须已存在——否则下载会在很久以后才失败，
    /// 离设置它的地方很远，用户很难联想到原因。
    pub fn set_download_dir(&self, dir: &Path) -> Result<PathBuf> {
        let dir = std::path::absolute(dir).map_err(|e| invalid_input(e.to_string()))?;
        if !dir.is_dir() {
            return Err(invalid_input(format!(
                "{} is not an existing directory",
                dir.display()
            )));
        }
        let text = dir.to_string_lossy().into_owned();
        self.ctx
            .store()
            .update_config(|c| c.download_dir = Some(text.clone()))
            .map_err(AppError::from)?;
        Ok(dir)
    }

    pub fn last_login_email(&self) -> Option<String> {
        self.ctx
            .config_lenient()
            .last_login_email
            .filter(|e| !e.is_empty())
    }

    pub fn remember_login_email(&self, email: &str) -> Result<()> {
        self.ctx
            .store()
            .update_config(|c| c.last_login_email = Some(email.trim().to_string()))
            .map_err(AppError::from)
    }

    pub fn preferred_domain(&self) -> Option<String> {
        self.ctx.resolved_settings().preferred_domain
    }

    pub fn user_mirrors(&self) -> Vec<String> {
        self.ctx.config_lenient().user_mirrors
    }

    /// 校验并保存首选域名；已登录时同步更新 session，使当前会话立即改用新域名
    /// （Cookie 原样保留）。返回规范化后的 origin。
    pub fn set_preferred_domain(&self, raw: &str) -> Result<String> {
        let domain = self.ctx.parse_domain(raw)?.into_inner();
        self.ctx
            .store()
            .update_config(|c| c.domain = Some(domain.clone()))
            .map_err(AppError::from)?;
        let mut session = self.ctx.store().load_session().map_err(AppError::from)?;
        if !session.cookies.is_empty() {
            session.domain = domain.clone();
            self.ctx
                .store()
                .save_session(&session)
                .map_err(AppError::from)?;
        }
        Ok(domain)
    }

    /// 信任一个新镜像（精确 host，不含子域）。返回规范化 origin。
    /// 信任关系直接从配置现算，这里不需要（也没有）"刷新信任表"这一步。
    pub fn add_user_mirror(&self, raw: &str) -> Result<String> {
        let origin = zlib_domain::parse_mirror_origin(raw).map_err(domain_error)?;
        self.ctx
            .store()
            .update_config(|c| {
                if !c.user_mirrors.contains(&origin) {
                    c.user_mirrors.push(origin.clone());
                }
            })
            .map_err(AppError::from)?;
        Ok(origin)
    }

    /// 取消信任一个镜像。若它正是首选域名/当前会话域名，回退到内置默认域名——
    /// 否则下一次启动会因为“域名不再被信任”而无法加载会话。
    pub fn remove_user_mirror(&self, origin: &str) -> Result<()> {
        self.ctx
            .store()
            .update_config(|c| {
                c.user_mirrors.retain(|m| m != origin);
                if c.domain.as_deref() == Some(origin) {
                    c.domain = None;
                }
            })
            .map_err(AppError::from)?;
        let mut session = self.ctx.store().load_session().map_err(AppError::from)?;
        if session.domain == origin {
            session.domain = DEFAULT_DOMAIN.to_string();
            if !session.cookies.is_empty() {
                self.ctx
                    .store()
                    .save_session(&session)
                    .map_err(AppError::from)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zlib_config::{Session, Source};

    use super::*;

    fn context(env: &[(&str, &str)]) -> (tempfile::TempDir, AppContext) {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests_with_env(root.path(), env.iter().copied());
        (root, ctx)
    }

    fn logged_in(domain: &str) -> Session {
        Session {
            cookies: HashMap::from([("remix_userid".to_string(), "1".to_string())]),
            domain: domain.to_string(),
        }
    }

    // ---- 下载目录 ------------------------------------------------------------

    #[test]
    fn set_download_dir_rejects_a_missing_directory() {
        let (root, ctx) = context(&[]);
        let missing = root.path().join("does-not-exist");
        let err = ctx.settings().set_download_dir(&missing).unwrap_err();
        assert!(
            err.to_string().contains("not an existing directory"),
            "{err}"
        );
        assert!(
            ctx.settings().saved_download_dir().is_none(),
            "失败后不能留下半截设置"
        );
    }

    #[test]
    fn set_download_dir_rejects_a_file() {
        let (root, ctx) = context(&[]);
        let file = root.path().join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(ctx.settings().set_download_dir(&file).is_err());
    }

    #[test]
    fn set_download_dir_saves_the_absolute_path() {
        let (root, ctx) = context(&[]);
        let saved = ctx.settings().set_download_dir(root.path()).unwrap();
        assert!(saved.is_absolute());
        assert_eq!(ctx.settings().saved_download_dir(), Some(saved));
    }

    #[test]
    fn the_environment_overrides_the_saved_download_dir_without_touching_it() {
        let (root, ctx) = context(&[("ZLIB_DOWNLOAD_DIR", "/from-env")]);
        let saved = ctx.settings().set_download_dir(root.path()).unwrap();

        assert_eq!(
            ctx.settings().download_dir(),
            Some(PathBuf::from("/from-env"))
        );
        assert_eq!(
            ctx.settings().download_dir_env(),
            Some(PathBuf::from("/from-env"))
        );
        // 保存的偏好原样保留：环境变量取消之后，它就重新生效。
        assert_eq!(ctx.settings().saved_download_dir(), Some(saved));
    }

    // ---- 主题 ----------------------------------------------------------------

    #[test]
    fn theme_prefers_the_environment_and_reports_that_it_overrides() {
        let (_root, ctx) = context(&[("ZLIB_THEME", "dark")]);
        ctx.settings().set_theme("light").unwrap();
        assert_eq!(ctx.settings().theme().as_deref(), Some("dark"));
        assert_eq!(ctx.settings().theme_override().as_deref(), Some("dark"));
        assert_eq!(ctx.settings().saved_theme().as_deref(), Some("light"));
    }

    #[test]
    fn without_an_environment_value_the_saved_theme_applies_and_nothing_is_overridden() {
        let (_root, ctx) = context(&[]);
        ctx.settings().set_theme("light").unwrap();
        assert_eq!(ctx.settings().theme().as_deref(), Some("light"));
        assert_eq!(ctx.settings().theme_override(), None);
        assert_eq!(
            ctx.resolved_settings().theme.map(|t| t.source),
            Some(Source::File)
        );
    }

    #[test]
    fn covers_are_on_by_default_and_the_environment_can_turn_them_off() {
        let (_a, on) = context(&[]);
        assert!(on.settings().covers_enabled());
        let (_b, off) = context(&[("ZLIB_COVERS", "off")]);
        assert!(!off.settings().covers_enabled());
    }

    // ---- 邮箱 ----------------------------------------------------------------

    #[test]
    fn the_remembered_login_email_is_trimmed_and_a_blank_one_reads_as_none() {
        let (_root, ctx) = context(&[]);
        assert_eq!(ctx.settings().last_login_email(), None);
        ctx.settings()
            .remember_login_email("  me@example.com ")
            .unwrap();
        assert_eq!(
            ctx.settings().last_login_email().as_deref(),
            Some("me@example.com")
        );
        ctx.settings().remember_login_email("   ").unwrap();
        assert_eq!(ctx.settings().last_login_email(), None);
    }

    // ---- 首选域名与镜像 -------------------------------------------------------

    #[test]
    fn an_untrusted_preferred_domain_is_refused_and_nothing_is_saved() {
        let (_root, ctx) = context(&[]);
        let err = ctx
            .settings()
            .set_preferred_domain("https://evil.example")
            .unwrap_err();
        assert!(
            matches!(
                &err,
                AppError::Client(ClientError::Domain(DomainError::DomainNotAllowed(_)))
            ),
            "{err:?}"
        );
        assert_eq!(ctx.settings().preferred_domain(), None);
    }

    #[test]
    fn setting_the_preferred_domain_moves_an_existing_session_but_never_creates_one() {
        let (_root, ctx) = context(&[]);
        // 没登录：只保存偏好，不凭空造出一个会话文件。
        ctx.settings()
            .set_preferred_domain("https://z-lib.fm")
            .unwrap();
        assert_eq!(
            ctx.settings().preferred_domain().as_deref(),
            Some("https://z-lib.fm")
        );
        assert!(!ctx.store().session_path().exists());

        // 已登录：会话立刻改用新域名，Cookie 原样保留。
        ctx.store()
            .save_session(&logged_in("https://z-lib.gd"))
            .unwrap();
        ctx.settings()
            .set_preferred_domain("https://z-lib.sk")
            .unwrap();
        let session = ctx.store().load_session().unwrap();
        assert_eq!(session.domain, "https://z-lib.sk");
        assert_eq!(session.cookies["remix_userid"], "1");
    }

    #[test]
    fn removing_a_mirror_resets_the_preferred_domain_and_the_session_that_pointed_at_it() {
        // 失败模式：取消信任一个镜像，但会话和首选域名还指着它。
        // 下一次启动加载会话时域名已经不被信任，用户就再也登不进去了。
        let (_root, ctx) = context(&[]);
        let origin = ctx.settings().add_user_mirror("mirror.example").unwrap();
        ctx.settings().set_preferred_domain(&origin).unwrap();
        ctx.store().save_session(&logged_in(&origin)).unwrap();

        ctx.settings().remove_user_mirror(&origin).unwrap();

        assert_eq!(ctx.settings().preferred_domain(), None);
        assert_eq!(ctx.store().load_session().unwrap().domain, DEFAULT_DOMAIN);
        assert!(ctx.settings().user_mirrors().is_empty());
    }

    #[test]
    fn adding_the_same_mirror_twice_keeps_one_entry() {
        let (_root, ctx) = context(&[]);
        ctx.settings().add_user_mirror("mirror.example").unwrap();
        ctx.settings()
            .add_user_mirror("https://Mirror.Example/")
            .unwrap();
        assert_eq!(ctx.settings().user_mirrors(), ["https://mirror.example"]);
    }

    #[test]
    fn an_invalid_mirror_is_rejected_and_not_saved() {
        let (_root, ctx) = context(&[]);
        for bad in ["127.0.0.1", "localhost", "http://plain.example"] {
            assert!(ctx.settings().add_user_mirror(bad).is_err(), "{bad}");
        }
        assert!(ctx.settings().user_mirrors().is_empty());
    }
}
