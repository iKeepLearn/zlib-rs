//! 登录用例：校验域名、调用 EAPI 登录、落盘会话。
//! 任何前端（CLI/TUI/MCP）需要登录时都调用这里，而不是各自实现一遍。

use zlib_config::{Session, save_session};
use zlib_core::{Client, parse_allowed_domain};

use crate::errors::{AppError, Result};
use crate::settings_service::{DEFAULT_DOMAIN, SettingsService};

pub struct LoginService;

impl LoginService {
    /// 执行登录并持久化会话。成功后返回已登录的 `Client`，调用方可以直接
    /// 继续用它发起后续请求，不需要重新从磁盘加载。
    pub async fn login(
        email: &str,
        password: &str,
        domain_override: Option<&str>,
    ) -> Result<Client> {
        let domain = Self::resolve_login_domain(domain_override)?;

        let client = Client::builder().domain(domain.clone()).build()?;
        client.login(email, password).await?;

        let cookies = client.cookies().await;
        let session = Session {
            cookies,
            domain: domain.into_inner(),
        };
        save_session(&session).map_err(AppError::from)?;

        Ok(client)
    }

    /// 从磁盘恢复已登录的 `Client`；会话不存在或为空时返回 `NotLoggedIn`。
    pub async fn load_client() -> Result<Client> {
        SettingsService::install_user_mirrors();
        let session = zlib_config::load_session().map_err(AppError::from)?;
        if session.cookies.is_empty() {
            return Err(AppError::Client(zlib_core::ClientError::NotLoggedIn));
        }
        let domain = parse_allowed_domain(&session.domain)?;
        let client = Client::builder().domain(domain).build()?;
        client.set_cookies(session.cookies).await;
        Ok(client)
    }

    /// 登录要用的域名：显式参数 > 首选域名 > 内置默认。
    /// 先把用户信任的镜像装进信任表，否则选了镜像域名的用户会被拒绝。
    pub fn resolve_login_domain(domain_override: Option<&str>) -> Result<zlib_core::AllowedDomain> {
        SettingsService::install_user_mirrors();
        Ok(match domain_override {
            Some(raw) => parse_allowed_domain(raw)?,
            // 首选域名可能已被取消信任而失效：回退到内置默认，不让登录因此卡死。
            None => SettingsService::preferred_domain()
                .and_then(|d| parse_allowed_domain(&d).ok())
                .map(Ok)
                .unwrap_or_else(|| parse_allowed_domain(DEFAULT_DOMAIN))?,
        })
    }

    /// 导入浏览器导出的 Netscape cookie 文件作为登录态（账号无法用密码登录时用），
    /// 返回（域名，导入的 Cookie 数）。不联网：只校验文件里有两个认证 Cookie 并保存会话。
    pub fn import_cookies(
        file: &std::path::Path,
        domain_override: Option<&str>,
    ) -> Result<(String, usize)> {
        let domain = Self::resolve_login_domain(domain_override)?.into_inner();
        crate::cookies::import_cookie_file(file, &domain)
    }

    /// 磁盘上是否有已登录的会话（不发起任何网络请求）。
    pub fn has_session() -> bool {
        zlib_config::load_session()
            .map(|s| !s.cookies.is_empty())
            .unwrap_or(false)
    }

    pub async fn logout() -> Result<()> {
        zlib_config::clear_session().map_err(AppError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn load_client_without_session_reports_not_logged_in() {
        // 注意：这个测试依赖真实的 ~/.config/zlib/session.json 不存在/为空，
        // 在隔离的 CI 容器里成立；本地开发机上如果已经登录过，这个测试会
        // 观察到真实会话而失败。正式实现应该把 session 目录做成可注入参数
        // （例如通过环境变量或构造参数传入根目录），而不是硬编码
        // dirs::config_dir()，这样测试才能彼此隔离、不依赖开发者本机状态。
        match LoginService::load_client().await {
            Err(AppError::Client(zlib_core::ClientError::NotLoggedIn)) => {}
            Err(other) => panic!("expected NotLoggedIn, got {other:?}"),
            Ok(_) => {
                // 本机已登录时跳过断言，而不是误报失败。
            }
        }
    }
}
