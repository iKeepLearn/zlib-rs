//! 域名探测的结果：一个域名当前能不能用、为什么不能用。
//!
//! 对应 Go 版本 `internal/zlib/domain_probe.go` 里的结果类型。这里只放**结果**（纯数据）；
//! 真正发起探测的是 `zlib-eapi`（它要联网），结果搬到领域层是因为前端（doctor、域名页、MCP 的
//! `check_domains`）和应用层都要认识它，而它们不应该为此去依赖 HTTP 适配器。

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainStatus {
    Healthy,
    /// 域名返回了 HTML 挑战页：EAPI 请求在它重新提供 JSON 之前都不可用。
    Challenged,
    DiamWallBlocked,
    RedirectLoop,
    HttpError,
    NetworkError,
    InvalidDomain,
}

#[derive(Debug, Clone, Serialize)]
pub struct DomainCheck {
    pub domain: String,
    pub status: DomainStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub final_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// 是否拿到了 Z-Library 自己的 `{"success":1,"domains":[...]}` 应答，
    /// 而不仅仅是“某种 JSON”。推荐域名的调用方必须检查它：一个主机可以
    /// 200 返回 `{}` 仍被判为 Healthy。
    #[serde(skip)]
    pub zlib_eapi: bool,
}

impl DomainCheck {
    /// 一个还没有任何探测结论的结果（状态为 `InvalidDomain`）。探测代码拿到它之后逐项填写。
    pub fn new(domain: &str) -> Self {
        Self {
            domain: domain.to_string(),
            status: DomainStatus::InvalidDomain,
            http_status: None,
            final_url: String::new(),
            detail: String::new(),
            zlib_eapi: false,
        }
    }

    pub fn is_available(&self) -> bool {
        self.status == DomainStatus::Healthy
    }

    /// 可以放心当作 Z-Library 来用：状态健康，**并且**拿到了 Z-Library 自己的应答。
    /// 一个主机可以对任何请求都返回 200，所以只看状态不够——推荐或信任一个域名之前必须用这个判断。
    pub fn is_usable(&self) -> bool {
        self.is_available() && self.zlib_eapi
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_check_is_invalid_and_neither_available_nor_usable() {
        let check = DomainCheck::new("https://z-lib.gd");
        assert_eq!(check.status, DomainStatus::InvalidDomain);
        assert_eq!(check.domain, "https://z-lib.gd");
        assert!(!check.is_available());
        assert!(!check.is_usable());
    }

    #[test]
    fn a_healthy_host_that_did_not_answer_as_zlib_is_available_but_not_usable() {
        // 失败模式：一个主机对任何请求都返回 200 `{}`，状态是 Healthy，
        // 但它根本不是 Z-Library。推荐或信任它之前必须用 `is_usable`，只看 `is_available` 不够。
        let mut check = DomainCheck::new("https://liar.example");
        check.status = DomainStatus::Healthy;
        assert!(check.is_available());
        assert!(!check.is_usable());

        check.zlib_eapi = true;
        assert!(check.is_usable());
    }

    #[test]
    fn a_zlib_answer_from_a_blocked_domain_is_not_usable() {
        let mut check = DomainCheck::new("https://z-lib.gd");
        check.status = DomainStatus::DiamWallBlocked;
        check.zlib_eapi = true;
        assert!(!check.is_available());
        assert!(!check.is_usable());
    }
}
