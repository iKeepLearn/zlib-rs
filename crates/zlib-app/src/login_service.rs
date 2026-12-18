//! 登录用例：校验域名、调用 EAPI 登录、落盘会话。
//! 任何前端（CLI/TUI/MCP）需要登录时都调用这里，而不是各自实现一遍。
//!
//! 入口是 [`LoginApi`]（`ctx.login()`，绑定到一个 [`AppContext`]）。

// 落盘的会话（cookie + 域名）。与前端用的 `crate::session::Session`（带传输层客户端的句柄）重名，
// 所以这里改个别名，避免两者混淆。
use zlib_config::Session as StoredSession;
use zlib_domain::RemoteError;
use zlib_eapi::{AllowedDomain, Client};

use crate::context::AppContext;
use crate::errors::{AppError, Result};
use crate::session::Session;
use crate::settings_service::DEFAULT_DOMAIN;

/// 绑定到一个 [`AppContext`] 的登录服务。
pub struct LoginApi<'a> {
    ctx: &'a AppContext,
}

impl<'a> LoginApi<'a> {
    pub(crate) fn new(ctx: &'a AppContext) -> Self {
        Self { ctx }
    }

    /// 执行登录并持久化会话。成功后返回已登录的 [`Session`]，调用方可以直接
    /// 继续用它发起后续请求，不需要重新从磁盘加载。失败是 [`AppError::Remote`]。
    pub async fn login(
        &self,
        email: &str,
        password: &str,
        domain_override: Option<&str>,
    ) -> Result<Session> {
        self.login_client(email, password, domain_override)
            .await
            .map(Session::new)
    }

    /// 从磁盘恢复已登录的 [`Session`]；会话不存在或为空时是 `RemoteError::NotLoggedIn`。
    pub async fn load_session(&self) -> Result<Session> {
        self.load_client().await.map(Session::new)
    }

    /// 登录并落盘，返回底层客户端。前端不直接用它，只给 [`LoginApi::login`] 包成会话。
    async fn login_client(
        &self,
        email: &str,
        password: &str,
        domain_override: Option<&str>,
    ) -> Result<Client> {
        let domain = self.resolve_login_domain(domain_override)?;

        let client = self.ctx.client_builder().domain(domain.clone()).build()?;
        client.login(email, password).await?;

        let cookies = client.cookies().await;
        let session = StoredSession {
            cookies,
            domain: domain.into_inner(),
        };
        self.ctx
            .store()
            .save_session(&session)
            .map_err(AppError::from)?;

        Ok(client)
    }

    /// 从磁盘恢复已登录的底层客户端；会话不存在或为空时返回 `NotLoggedIn`。
    async fn load_client(&self) -> Result<Client> {
        let session = self.ctx.store().load_session().map_err(AppError::from)?;
        if session.cookies.is_empty() {
            return Err(AppError::Remote(RemoteError::NotLoggedIn));
        }
        // 会话里的域名要在**当前**信任的镜像里校验：镜像被取消信任之后，旧会话不会继续把凭据发过去。
        let domain = self.ctx.parse_domain(&session.domain)?;
        let client = self.ctx.client_builder().domain(domain).build()?;
        client.set_cookies(session.cookies).await;
        Ok(client)
    }

    /// 登录要用的域名：显式参数 > 首选域名 > 内置默认。
    pub fn resolve_login_domain(&self, domain_override: Option<&str>) -> Result<AllowedDomain> {
        match domain_override {
            Some(raw) => self.ctx.parse_domain(raw),
            None => {
                // 首选域名可能已被取消信任而失效：回退到内置默认，不让登录因此卡死。
                let preferred = self
                    .ctx
                    .settings()
                    .preferred_domain()
                    .and_then(|d| self.ctx.parse_domain(&d).ok());
                match preferred {
                    Some(domain) => Ok(domain),
                    None => self.ctx.parse_domain(DEFAULT_DOMAIN),
                }
            }
        }
    }

    /// 导入浏览器导出的 Netscape cookie 文件作为登录态（账号无法用密码登录时用），
    /// 返回（域名，导入的 Cookie 数）。不联网：只校验文件里有两个认证 Cookie 并保存会话。
    pub fn import_cookies(
        &self,
        file: &std::path::Path,
        domain_override: Option<&str>,
    ) -> Result<(String, usize)> {
        let domain = self.resolve_login_domain(domain_override)?.into_inner();
        crate::cookies::import_cookie_file(self.ctx, file, &domain)
    }

    /// 磁盘上是否有已登录的会话（不发起任何网络请求）。
    pub fn has_session(&self) -> bool {
        self.ctx
            .store()
            .load_session()
            .map(|s| !s.cookies.is_empty())
            .unwrap_or(false)
    }

    pub async fn logout(&self) -> Result<()> {
        self.ctx.store().clear_session().map_err(AppError::from)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zlib_domain::DomainError;

    use super::*;

    fn context() -> (tempfile::TempDir, AppContext) {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(root.path());
        (root, ctx)
    }

    fn session(domain: &str) -> StoredSession {
        StoredSession {
            cookies: HashMap::from([
                ("remix_userid".to_string(), "1".to_string()),
                ("remix_userkey".to_string(), "k".to_string()),
            ]),
            domain: domain.to_string(),
        }
    }

    #[tokio::test]
    async fn load_client_without_a_session_reports_not_logged_in() {
        // 以前这个测试读的是开发机上真实的 ~/.config/zlib/session.json，本机登录过就跳过断言。
        // 现在用一个与真实配置隔离的上下文，断言永远会执行。
        let (_root, ctx) = context();
        match ctx.login().load_client().await {
            Err(AppError::Remote(RemoteError::NotLoggedIn)) => {}
            other => panic!("expected NotLoggedIn, got {:?}", other.map(|_| ())),
        }
        assert!(!ctx.login().has_session());
    }

    #[tokio::test]
    async fn load_client_restores_a_session_on_a_builtin_domain() {
        let (_root, ctx) = context();
        ctx.store()
            .save_session(&session("https://z-lib.gd"))
            .unwrap();
        let client = ctx.login().load_client().await.unwrap();
        assert_eq!(client.domain(), "https://z-lib.gd");
        assert!(ctx.login().has_session());
    }

    #[tokio::test]
    async fn a_session_on_a_trusted_mirror_loads_and_one_on_a_forgotten_mirror_does_not() {
        // 失败模式：会话里存着镜像域名，但镜像已被取消信任。旧会话不能继续把登录凭据发给它。
        let (_root, ctx) = context();
        let origin = ctx.settings().add_user_mirror("mirror.example").unwrap();
        ctx.store().save_session(&session(&origin)).unwrap();
        assert_eq!(ctx.login().load_client().await.unwrap().domain(), origin);

        // 绕过 `remove_user_mirror`（它会顺手把会话域名重置），直接改配置，模拟"信任被撤销但会话还在"。
        ctx.store()
            .update_config(|c| c.user_mirrors.clear())
            .unwrap();
        let err = ctx.login().load_client().await.map(|_| ()).unwrap_err();
        assert!(
            matches!(
                &err,
                AppError::Remote(RemoteError::Domain(DomainError::DomainNotAllowed(_)))
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn an_empty_session_counts_as_not_logged_in() {
        let (_root, ctx) = context();
        ctx.store()
            .save_session(&StoredSession {
                cookies: HashMap::new(),
                domain: "https://z-lib.gd".to_string(),
            })
            .unwrap();
        assert!(!ctx.login().has_session());
        assert!(matches!(
            ctx.login().load_client().await.map(|_| ()),
            Err(AppError::Remote(RemoteError::NotLoggedIn))
        ));
    }

    #[tokio::test]
    async fn logout_deletes_the_session_and_is_idempotent() {
        let (_root, ctx) = context();
        ctx.store()
            .save_session(&session("https://z-lib.gd"))
            .unwrap();
        ctx.login().logout().await.unwrap();
        assert!(!ctx.login().has_session());
        ctx.login().logout().await.unwrap(); // 已经登出再登出不是错误
    }

    #[test]
    fn the_login_domain_prefers_the_override_then_the_saved_preference_then_the_default() {
        let (_root, ctx) = context();
        assert_eq!(
            ctx.login().resolve_login_domain(None).unwrap().as_str(),
            DEFAULT_DOMAIN
        );

        ctx.settings()
            .set_preferred_domain("https://z-lib.fm")
            .unwrap();
        assert_eq!(
            ctx.login().resolve_login_domain(None).unwrap().as_str(),
            "https://z-lib.fm"
        );
        assert_eq!(
            ctx.login()
                .resolve_login_domain(Some("https://z-lib.sk"))
                .unwrap()
                .as_str(),
            "https://z-lib.sk"
        );
    }

    #[test]
    fn a_preferred_domain_that_is_no_longer_trusted_falls_back_instead_of_blocking_login() {
        // 失败模式：首选域名是一个后来被取消信任的镜像。如果这里报错，用户连登录都做不了，
        // 也就没机会去设置里改掉它。
        let (_root, ctx) = context();
        ctx.store()
            .update_config(|c| c.domain = Some("https://gone.example".into()))
            .unwrap();
        assert_eq!(
            ctx.login().resolve_login_domain(None).unwrap().as_str(),
            DEFAULT_DOMAIN
        );
    }

    #[test]
    fn an_explicit_untrusted_domain_is_an_error_not_a_silent_fallback() {
        let (_root, ctx) = context();
        let err = ctx
            .login()
            .resolve_login_domain(Some("https://evil.example"))
            .unwrap_err();
        assert!(
            matches!(
                &err,
                AppError::Remote(RemoteError::Domain(DomainError::DomainNotAllowed(_)))
            ),
            "{err:?}"
        );
    }

    // ---- 会话类 API：新的错误通道 ---------------------------------------------------

    #[tokio::test]
    async fn load_session_without_a_saved_session_reports_not_logged_in_on_the_remote_channel() {
        let (_root, ctx) = context();
        let err = ctx.login().load_session().await.map(|_| ()).unwrap_err();
        assert!(
            matches!(err, AppError::Remote(zlib_domain::RemoteError::NotLoggedIn)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_session_on_a_distrusted_mirror_fails_with_a_domain_error_on_the_remote_channel() {
        // 域名校验发生在旧通道的内部（`parse_domain`）；`load_session` 必须把它也转到新通道，
        // 否则前端会在同一个函数的不同失败里看到两种错误类型。
        let (_root, ctx) = context();
        ctx.store()
            .save_session(&session("https://gone.example"))
            .unwrap();
        let err = ctx.login().load_session().await.map(|_| ()).unwrap_err();
        assert!(
            matches!(
                &err,
                AppError::Remote(zlib_domain::RemoteError::Domain(
                    DomainError::DomainNotAllowed(_)
                ))
            ),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn load_session_restores_a_logged_in_session() {
        let (_root, ctx) = context();
        ctx.store()
            .save_session(&session("https://z-lib.gd"))
            .unwrap();
        let s = ctx.login().load_session().await.unwrap();
        assert_eq!(s.domain(), "https://z-lib.gd");
    }
}
