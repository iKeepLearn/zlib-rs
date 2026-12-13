//! 域名用例：列出候选域名、探测可用性。供 doctor / 域名设置页（CLI/TUI）共用。
//!
//! 入口是 [`DomainApi`]（`ctx.domains()`，绑定到一个 [`AppContext`]）。

use std::future::Future;

use tokio::task::JoinSet;
use zlib_eapi::{DomainCheck, ProbeOptions};

use crate::context::AppContext;
use crate::settings_service::DEFAULT_DOMAIN;

/// 绑定到一个 [`AppContext`] 的域名服务。
pub struct DomainApi<'a> {
    ctx: &'a AppContext,
}

impl<'a> DomainApi<'a> {
    pub(crate) fn new(ctx: &'a AppContext) -> Self {
        Self { ctx }
    }

    /// 候选域名：内置的，然后是用户当前信任的镜像（从配置现算，不读任何全局表）。
    pub fn known_domains(&self) -> Vec<String> {
        zlib_eapi::known_domains_with(&self.ctx.trusted_mirrors())
    }

    /// 当前生效的域名：已保存会话的域名 > 首选域名 > 内置默认。
    pub fn current_domain(&self) -> String {
        if let Ok(session) = self.ctx.store().load_session()
            && !session.cookies.is_empty()
            && !session.domain.is_empty()
        {
            return session.domain;
        }
        self.ctx
            .settings()
            .preferred_domain()
            .unwrap_or_else(|| DEFAULT_DOMAIN.to_string())
    }

    /// 探测一个域名。代理沿用设置里的显式代理（`ZLIB_PROXY`）；`eapi=true` 时探测
    /// `/eapi/info/domains`，只有这样才能确认对方“真的是 Z-Library”（见 `DomainCheck::zlib_eapi`）。
    pub async fn probe(&self, domain: &str, eapi: bool) -> DomainCheck {
        let opts = ProbeOptions {
            proxy: self
                .ctx
                .resolved_settings()
                .proxy
                .explicit()
                .map(str::to_string),
            path: eapi.then(|| zlib_eapi::probe::EAPI_DOMAINS_INFO_PATH.to_string()),
        };
        zlib_eapi::probe_domain(domain, &opts).await
    }

    /// 并发探测一批域名，结果**按传入顺序**返回。
    ///
    /// 命令行的 `doctor` 和 MCP 的 `check_domains` 都要这个，所以放在用例层：
    /// 两个前端不能互相依赖，各写一份的话并发和 panic 处理就会慢慢分叉。
    pub async fn probe_all(&self, domains: Vec<String>, eapi: bool) -> Vec<DomainCheck> {
        // 每个探测任务各自持有一份上下文（克隆只复制一个 Arc），这样任务才能是 `'static` 的。
        let ctx = AppContext::clone(self.ctx);
        probe_all_with(domains, move |domain| {
            let ctx = AppContext::clone(&ctx);
            async move { ctx.domains().probe(&domain, eapi).await }
        })
        .await
    }
}

/// [`DomainApi::probe_all`] 的实现。探测函数作为参数传入，测试可以换成不联网的替身。
async fn probe_all_with<F, Fut>(domains: Vec<String>, probe: F) -> Vec<DomainCheck>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = DomainCheck> + Send + 'static,
{
    let total = domains.len();
    let mut set = JoinSet::new();
    for (index, domain) in domains.into_iter().enumerate() {
        let task = probe(domain);
        set.spawn(async move { (index, task.await) });
    }
    // 任务完成的先后顺序是乱的，靠下标放回原位。
    let mut slots: Vec<Option<DomainCheck>> = vec![None; total];
    while let Some(joined) = set.join_next().await {
        // 某个探测任务 panic 时只丢掉它自己的结果，不影响其它域名。
        if let Ok((index, check)) = joined {
            slots[index] = Some(check);
        }
    }
    slots.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use zlib_eapi::DomainStatus;

    use super::*;

    fn context() -> (tempfile::TempDir, AppContext) {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(root.path());
        (root, ctx)
    }

    /// 测试替身：`DomainCheck::new` 在 zlib-eapi 里是私有的，字段是公开的。
    fn check(domain: &str) -> DomainCheck {
        DomainCheck {
            domain: domain.to_string(),
            status: DomainStatus::Healthy,
            http_status: None,
            final_url: String::new(),
            detail: String::new(),
            zlib_eapi: true,
        }
    }

    fn names(checks: &[DomainCheck]) -> Vec<&str> {
        checks.iter().map(|c| c.domain.as_str()).collect()
    }

    #[tokio::test]
    async fn results_come_back_in_input_order_even_when_probes_finish_out_of_order() {
        // 越靠前的域名睡得越久，所以完成顺序和输入顺序正好相反。
        let domains: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let checks = probe_all_with(domains, |domain| async move {
            let delay = 40 * (4 - u64::from(domain.as_bytes()[0] - b'a'));
            tokio::time::sleep(Duration::from_millis(delay)).await;
            check(&domain)
        })
        .await;
        assert_eq!(names(&checks), ["a", "b", "c", "d"]);
    }

    #[tokio::test]
    async fn a_panicking_probe_loses_only_its_own_result() {
        let domains: Vec<String> = ["a", "boom", "c"].map(String::from).to_vec();
        let checks = probe_all_with(domains, |domain| async move {
            assert_ne!(domain, "boom", "probe exploded");
            check(&domain)
        })
        .await;
        // 其它域名的结果还在，且顺序不乱。
        assert_eq!(names(&checks), ["a", "c"]);
    }

    #[tokio::test]
    async fn an_empty_batch_is_an_empty_result() {
        let (_root, ctx) = context();
        assert!(ctx.domains().probe_all(Vec::new(), true).await.is_empty());
    }

    #[tokio::test]
    async fn the_real_probe_rejects_non_http_domains_without_touching_the_network() {
        // 非绝对 HTTP URL 在发请求之前就被拒绝：既验证了"真探测"这条路径接对了，
        // 又不依赖网络。
        let domains: Vec<String> = ["not a url", "ftp://example.test"]
            .map(String::from)
            .to_vec();
        let (_root, ctx) = context();
        let checks = ctx.domains().probe_all(domains, true).await;
        assert_eq!(checks.len(), 2);
        assert!(checks.iter().all(|c| !c.is_usable()));
        assert!(
            checks
                .iter()
                .all(|c| c.detail.contains("absolute HTTP URL")),
            "{checks:?}"
        );
    }

    #[test]
    fn known_domains_follow_the_current_trusted_mirrors() {
        // 加一个镜像，候选列表立刻多一项；删掉，立刻少一项。没有任何"刷新全局表"的步骤。
        let (_root, ctx) = context();
        let builtin = ctx.domains().known_domains().len();

        let origin = ctx.settings().add_user_mirror("mirror.example").unwrap();
        let with_mirror = ctx.domains().known_domains();
        assert_eq!(with_mirror.len(), builtin + 1);
        assert_eq!(with_mirror.last(), Some(&origin));

        ctx.settings().remove_user_mirror(&origin).unwrap();
        assert_eq!(ctx.domains().known_domains().len(), builtin);
    }

    #[test]
    fn the_current_domain_prefers_a_live_session_then_the_preference_then_the_default() {
        let (_root, ctx) = context();
        assert_eq!(ctx.domains().current_domain(), DEFAULT_DOMAIN);

        ctx.settings()
            .set_preferred_domain("https://z-lib.fm")
            .unwrap();
        assert_eq!(ctx.domains().current_domain(), "https://z-lib.fm");

        let logged_in = zlib_config::Session {
            cookies: std::collections::HashMap::from([(
                "remix_userid".to_string(),
                "1".to_string(),
            )]),
            domain: "https://z-lib.sk".to_string(),
        };
        ctx.store().save_session(&logged_in).unwrap();
        assert_eq!(ctx.domains().current_domain(), "https://z-lib.sk");
    }

    #[test]
    fn a_session_without_cookies_does_not_decide_the_current_domain() {
        let (_root, ctx) = context();
        ctx.settings()
            .set_preferred_domain("https://z-lib.fm")
            .unwrap();
        let logged_out = zlib_config::Session {
            cookies: std::collections::HashMap::new(),
            domain: "https://z-lib.sk".to_string(),
        };
        ctx.store().save_session(&logged_out).unwrap();
        assert_eq!(ctx.domains().current_domain(), "https://z-lib.fm");
    }
}
