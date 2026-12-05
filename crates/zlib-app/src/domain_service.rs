//! 域名用例：列出候选域名、探测可用性。供 doctor / 域名设置页（CLI/TUI）共用。

use zlib_core::{DomainCheck, ProbeOptions};

use crate::settings_service::{SettingsService, DEFAULT_DOMAIN};

pub struct DomainService;

impl DomainService {
    /// 候选域名：内置的，然后是用户信任的镜像。
    pub fn known_domains() -> Vec<String> {
        SettingsService::install_user_mirrors();
        zlib_core::known_domains()
    }

    /// 当前生效的域名：已保存会话的域名 > 首选域名 > 内置默认。
    pub fn current_domain() -> String {
        if let Ok(session) = zlib_config::load_session() {
            if !session.cookies.is_empty() && !session.domain.is_empty() {
                return session.domain;
            }
        }
        SettingsService::preferred_domain().unwrap_or_else(|| DEFAULT_DOMAIN.to_string())
    }

    /// 探测一个域名。代理沿用 `ZLIB_PROXY`；`eapi=true` 时探测 `/eapi/info/domains`，
    /// 只有这样才能确认对方“真的是 Z-Library”（见 `DomainCheck::zlib_eapi`）。
    pub async fn probe(domain: &str, eapi: bool) -> DomainCheck {
        let opts = ProbeOptions {
            proxy: std::env::var("ZLIB_PROXY").ok(),
            path: eapi.then(|| zlib_core::probe::EAPI_DOMAINS_INFO_PATH.to_string()),
        };
        zlib_core::probe_domain(domain, &opts).await
    }
}
