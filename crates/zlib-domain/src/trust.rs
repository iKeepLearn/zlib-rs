//! 域名信任规则：哪些域名可以接收账号凭证和请求。
//!
//! 这是从 Go 版本 `internal/zlib/domain_policy.go` 继承的"安全默认项"设计，
//! 但把校验结果本身做成一个受限类型 [`AllowedDomain`]：一旦构造成功，
//! 调用方手里拿到的就是一个已验证的值，不可能出现"忘记调用校验函数就直接
//! 拼 URL 发请求"的情况——这是类型系统取代运行时纪律的典型例子。
//!
//! # 与旧实现的区别
//!
//! 用户额外信任的镜像不再藏在进程全局里，而是一个显式的值 [`TrustedMirrors`]，
//! 作为参数传给 [`parse_allowed_domain`]。同一个输入加同一个 `TrustedMirrors`
//! 永远得到同一个结果，测试不需要先"安装"全局状态再清理。
//! （`zlib-eapi` 在过渡期仍保留一个读全局的薄封装，调用方暂时不用改。）

use std::collections::HashSet;

use url::Url;

use crate::errors::DomainError;

/// 内置的 Z-Library 镜像域名后缀允许列表。
/// 维护方式与 Go 版本相同——基于实测结果人工维护，更新时间需要记录在注释里，
/// 便于判断清单是否过期。这是运营成本，语言迁移不能自动解决它。
///
/// 最后测量：2026-10-25（随 Go 版本同步）。
pub const ALLOWED_DOMAIN_SUFFIXES: &[&str] = &[
    "1lib.sk",
    "article.sk",
    "articles.sk",
    "z-lib.by",
    "z-lib.fm",
    "z-lib.gd",
    "z-lib.gl",
    "z-lib.sk",
    "z-library.ec",
    "z-library.im",
    "z-library.qa",
    "z-library.sk",
    "z-library.website",
    "zlib.bz",
];

/// 一个已通过校验的域名来源。字段私有：外部代码只能通过 [`parse_allowed_domain`]
/// 得到它，不能绕过校验直接构造，因此在类型层面消除了"未校验域名泄露到请求层"的可能性。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AllowedDomain(String);

impl AllowedDomain {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for AllowedDomain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// 用户额外信任的镜像域名集合。精确匹配 host（不含子域），对应 Go 版本的
/// `userMirrorHosts`。
///
/// 是一个普通的值：可以克隆、比较、在测试里随手构造，没有任何全局状态。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedMirrors {
    /// 小写 host（不含 `https://`），保持用户给出的顺序，已去重。
    hosts: Vec<String>,
}

impl TrustedMirrors {
    /// 空集合：不额外信任任何镜像。`const` 是为了让过渡期的全局表可以用它做静态初始值。
    pub const fn new() -> Self {
        Self { hosts: Vec::new() }
    }

    /// 从用户给出的镜像写法构造集合。
    ///
    /// 返回 `(集合, 被拒绝的原始输入)`：无效条目被跳过并在第二个返回值里报告，
    /// 有效条目仍然生效（与 Go 版本 `SetUserMirrors` 的"部分失败不应锁死全部"语义一致）。
    /// 重复的 host（忽略大小写和 scheme）只保留第一次出现的位置。
    pub fn from_origins(origins: &[String]) -> (Self, Vec<String>) {
        let mut hosts = Vec::new();
        let mut rejected = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for raw in origins {
            match parse_mirror_origin(raw) {
                Ok(origin) => {
                    let host = origin.trim_start_matches("https://").to_string();
                    if seen.insert(host.clone()) {
                        hosts.push(host);
                    }
                }
                Err(_) => rejected.push(raw.clone()),
            }
        }

        (Self { hosts }, rejected)
    }

    /// 这个 host（已小写、不带 scheme）是否被精确信任。
    pub fn contains_host(&self, host: &str) -> bool {
        self.hosts.iter().any(|h| h == host)
    }

    /// 以 `https://host` 形式列出所有被信任的镜像。
    pub fn origins(&self) -> Vec<String> {
        self.hosts.iter().map(|h| format!("https://{h}")).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    pub fn len(&self) -> usize {
        self.hosts.len()
    }
}

/// host 是否命中内置清单：等于某个后缀，或是它的子域。
fn builtin_host_match(host: &str) -> bool {
    ALLOWED_DOMAIN_SUFFIXES
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

/// 检查一个已解析的 URL 是不是"裸"的 HTTPS 源（无账号、无显式端口、无查询串、
/// 无片段、路径为空或 `/`），是则返回规范化（小写、去掉末尾的点）后的 host。
fn bare_https_origin_host(target: &Url) -> Result<String, DomainError> {
    if target.scheme() != "https" {
        return Err(DomainError::InvalidDomainOrigin);
    }
    if !target.username().is_empty()
        || target.password().is_some()
        || target.port().is_some()
        || !target.query().unwrap_or("").is_empty()
        || target.fragment().is_some()
        || !(target.path().is_empty() || target.path() == "/")
    {
        return Err(DomainError::InvalidDomainOrigin);
    }
    let host = target
        .host_str()
        .ok_or(DomainError::InvalidDomainOrigin)?
        .to_lowercase();
    Ok(host.trim_end_matches('.').to_string())
}

/// 校验一个字符串是不是允许访问的 HTTPS 域名（内置或 `mirrors` 里用户信任的镜像），
/// 返回规范化后的 [`AllowedDomain`]。对应 Go 版本的 `ParseAllowedDomain`。
pub fn parse_allowed_domain(
    raw: &str,
    mirrors: &TrustedMirrors,
) -> Result<AllowedDomain, DomainError> {
    let target = Url::parse(raw.trim()).map_err(|_| DomainError::InvalidDomainOrigin)?;
    let host = bare_https_origin_host(&target)?;

    if builtin_host_match(&host) || mirrors.contains_host(&host) {
        return Ok(AllowedDomain(format!("https://{host}")));
    }

    Err(DomainError::DomainNotAllowed(host))
}

/// 规范化一个用户提供的镜像来源（不要求已经信任），对应 `ParseMirrorOrigin`。
/// 拒绝裸 IP、单标签主机名、含非法字符的标签，因为登录凭证会发往这个主机，
/// 错误的格式更可能是失误而非真实镜像。
pub fn parse_mirror_origin(raw: &str) -> Result<String, DomainError> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(DomainError::InvalidDomainOrigin);
    }
    let with_scheme = if value.contains("://") {
        value.to_string()
    } else {
        format!("https://{value}")
    };
    let target = Url::parse(&with_scheme).map_err(|_| DomainError::InvalidDomainOrigin)?;
    let host = bare_https_origin_host(&target)?;

    if host.parse::<std::net::IpAddr>().is_ok() || !host.contains('.') {
        return Err(DomainError::InvalidDomainOrigin);
    }
    for label in host.split('.') {
        if label.is_empty() || label.starts_with('-') || label.ends_with('-') {
            return Err(DomainError::InvalidDomainOrigin);
        }
        if !label
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(DomainError::InvalidDomainOrigin);
        }
    }
    Ok(format!("https://{host}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> TrustedMirrors {
        TrustedMirrors::new()
    }

    fn mirrors(origins: &[&str]) -> TrustedMirrors {
        let owned: Vec<String> = origins.iter().map(|s| s.to_string()).collect();
        let (m, rejected) = TrustedMirrors::from_origins(&owned);
        assert!(rejected.is_empty(), "unexpected rejects: {rejected:?}");
        m
    }

    // ---- parse_allowed_domain：内置域名 ------------------------------------

    #[test]
    fn accepts_every_builtin_suffix_and_normalizes_to_an_https_origin() {
        for suffix in ALLOWED_DOMAIN_SUFFIXES {
            let d = parse_allowed_domain(&format!("https://{suffix}"), &none()).unwrap();
            assert_eq!(d.as_str(), format!("https://{suffix}"));
        }
    }

    #[test]
    fn accepts_subdomains_of_builtin_suffixes() {
        let d = parse_allowed_domain("https://www.z-lib.gd", &none()).unwrap();
        assert_eq!(d.as_str(), "https://www.z-lib.gd");
    }

    #[test]
    fn host_is_lowercased_and_a_trailing_dot_is_dropped() {
        for raw in [
            "https://Z-LIB.GD",
            "https://z-lib.gd.",
            "  https://z-lib.gd/  ",
        ] {
            let d = parse_allowed_domain(raw, &none()).unwrap();
            assert_eq!(d.as_str(), "https://z-lib.gd", "{raw:?}");
        }
    }

    #[test]
    fn rejects_lookalike_hosts_that_only_contain_a_builtin_suffix() {
        // 后缀必须在标签边界上匹配：`evilz-lib.gd` 不是 `z-lib.gd` 的子域。
        for bad in [
            "https://evilz-lib.gd",
            "https://z-lib.gd.evil.example",
            "https://z-lib.gd-evil.example",
            "https://notz-lib.gd",
        ] {
            assert!(
                matches!(
                    parse_allowed_domain(bad, &none()),
                    Err(DomainError::DomainNotAllowed(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_rejected_host_is_reported_normalized() {
        assert_eq!(
            parse_allowed_domain("https://Evil.Example.", &none()),
            Err(DomainError::DomainNotAllowed("evil.example".to_string()))
        );
    }

    // ---- parse_allowed_domain：写法不合规 ----------------------------------

    #[test]
    fn rejects_anything_that_is_not_a_bare_https_origin() {
        for bad in [
            "",
            "   ",
            "z-lib.gd",              // 没有 scheme
            "http://z-lib.gd",       // 明文
            "ftp://z-lib.gd",        // 其它协议
            "https://z-lib.gd/x",    // 带路径
            "https://z-lib.gd?a=1",  // 带查询串
            "https://z-lib.gd#frag", // 带片段
            "https://user@z-lib.gd", // 带用户名
            "https://u:p@z-lib.gd",  // 带账号密码
            "https://z-lib.gd:8443", // 带显式端口
        ] {
            assert_eq!(
                parse_allowed_domain(bad, &none()),
                Err(DomainError::InvalidDomainOrigin),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_single_trailing_slash_is_just_the_root_path() {
        assert!(parse_allowed_domain("https://z-lib.gd/", &none()).is_ok());
    }

    // ---- 用户信任的镜像 -----------------------------------------------------

    #[test]
    fn a_trusted_mirror_is_accepted_only_when_it_is_in_the_given_set() {
        let m = mirrors(&["mirror.example"]);
        assert_eq!(
            parse_allowed_domain("https://mirror.example", &m)
                .unwrap()
                .as_str(),
            "https://mirror.example"
        );
        // 同一个输入，换一个集合，结果就不同：结果完全由参数决定。
        assert!(matches!(
            parse_allowed_domain("https://mirror.example", &none()),
            Err(DomainError::DomainNotAllowed(_))
        ));
    }

    #[test]
    fn trusted_mirrors_match_the_exact_host_not_its_subdomains() {
        let m = mirrors(&["mirror.example"]);
        assert!(parse_allowed_domain("https://sub.mirror.example", &m).is_err());
        assert!(parse_allowed_domain("https://evilmirror.example", &m).is_err());
    }

    #[test]
    fn builtin_domains_still_work_with_a_non_empty_mirror_set() {
        let m = mirrors(&["mirror.example"]);
        assert!(parse_allowed_domain("https://z-lib.gd", &m).is_ok());
    }

    #[test]
    fn from_origins_dedupes_ignoring_case_and_scheme_and_keeps_first_order() {
        let input: Vec<String> = [
            "b.example",
            "A.example",
            "https://B.example/",
            "a.example",
            "c.example",
        ]
        .map(String::from)
        .to_vec();
        let (m, rejected) = TrustedMirrors::from_origins(&input);
        assert!(rejected.is_empty());
        assert_eq!(
            m.origins(),
            [
                "https://b.example",
                "https://a.example",
                "https://c.example"
            ]
        );
        assert_eq!(m.len(), 3);
        assert!(!m.is_empty());
    }

    #[test]
    fn from_origins_reports_invalid_entries_but_keeps_the_valid_ones() {
        let input: Vec<String> = [
            "good.example",
            "127.0.0.1",
            "localhost",
            "http://plain.example",
        ]
        .map(String::from)
        .to_vec();
        let (m, rejected) = TrustedMirrors::from_origins(&input);
        assert_eq!(rejected, ["127.0.0.1", "localhost", "http://plain.example"]);
        assert_eq!(m.origins(), ["https://good.example"]);
        assert!(m.contains_host("good.example"));
        assert!(!m.contains_host("plain.example"));
    }

    #[test]
    fn an_empty_input_gives_an_empty_set() {
        let (m, rejected) = TrustedMirrors::from_origins(&[]);
        assert!(rejected.is_empty());
        assert!(m.is_empty());
        assert_eq!(m, TrustedMirrors::new());
        assert!(m.origins().is_empty());
    }

    // ---- parse_mirror_origin ------------------------------------------------

    #[test]
    fn mirror_origin_accepts_a_bare_host_or_a_full_https_origin() {
        assert_eq!(
            parse_mirror_origin("mirror.example").unwrap(),
            "https://mirror.example"
        );
        assert_eq!(
            parse_mirror_origin("  https://Mirror.Example/ ").unwrap(),
            "https://mirror.example"
        );
        assert_eq!(
            parse_mirror_origin("a-b.c1.example").unwrap(),
            "https://a-b.c1.example"
        );
    }

    #[test]
    fn mirror_origin_rejects_ip_addresses_and_single_label_hosts() {
        for bad in ["127.0.0.1", "10.0.0.1", "[::1]", "localhost", "intranet"] {
            assert_eq!(
                parse_mirror_origin(bad),
                Err(DomainError::InvalidDomainOrigin),
                "{bad}"
            );
        }
    }

    #[test]
    fn mirror_origin_rejects_malformed_labels() {
        for bad in [
            "-bad.example",
            "bad-.example",
            "a..example",
            "under_score.example",
            "sp ace.example",
        ] {
            assert_eq!(
                parse_mirror_origin(bad),
                Err(DomainError::InvalidDomainOrigin),
                "{bad}"
            );
        }
    }

    #[test]
    fn mirror_origin_rejects_non_https_and_decorated_origins() {
        for bad in [
            "",
            "   ",
            "http://mirror.example",
            "https://mirror.example/path",
            "https://mirror.example?x=1",
            "https://mirror.example#x",
            "https://user@mirror.example",
            "https://mirror.example:8443",
        ] {
            assert_eq!(
                parse_mirror_origin(bad),
                Err(DomainError::InvalidDomainOrigin),
                "{bad:?}"
            );
        }
    }
}
