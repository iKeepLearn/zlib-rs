//! 域名允许列表与校验。
//!
//! 这是从 Go 版本 `internal/zlib/domain_policy.go` 继承的"安全默认项"设计，
//! 但在 Rust 里把校验结果本身做成一个受限类型 `AllowedDomain`：一旦构造成功，
//! 调用方手里拿到的就是一个已验证的值，不可能出现"忘记调用校验函数就直接
//! 拼 URL 发请求"的情况——这是类型系统取代运行时纪律的典型例子。

use std::collections::HashSet;
use std::sync::RwLock;
use url::Url;

use crate::errors::{ClientError, Result};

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

/// 一个已通过校验的域名来源。字段私有：外部代码只能通过 `TryFrom`/`parse` 得到它，
/// 不能绕过校验直接构造，因此在类型层面消除了"未校验域名泄露到请求层"的可能性。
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

/// 用户额外信任的镜像域名注册表。精确匹配 host（不含子域），
/// 对应 Go 版本的 `userMirrorHosts`，用 `RwLock<HashSet<..>>` 替代
/// 手写的 `sync.RWMutex` + `[]string`，读多写少场景下语义等价但更难误用
/// （`RwLock` 的借用检查器保证不会在持有读锁时意外写）。
static USER_MIRRORS: RwLock<Vec<String>> = RwLock::new(Vec::new());

fn builtin_host_match(host: &str) -> bool {
    ALLOWED_DOMAIN_SUFFIXES
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

fn user_mirror_match(host: &str) -> bool {
    USER_MIRRORS
        .read()
        .expect("user mirrors lock poisoned")
        .iter()
        .any(|h| h == host)
}

/// 校验一个字符串是不是允许访问的 HTTPS 域名（内置或用户信任的镜像），
/// 返回规范化后的 `AllowedDomain`。对应 Go 版本的 `ParseAllowedDomain`。
pub fn parse_allowed_domain(raw: &str) -> Result<AllowedDomain> {
    let trimmed = raw.trim();
    let target = Url::parse(trimmed).map_err(|_| ClientError::InvalidDomainOrigin)?;

    if target.scheme() != "https" {
        return Err(ClientError::InvalidDomainOrigin);
    }
    if !target.username().is_empty()
        || target.password().is_some()
        || target.port().is_some()
        || !target.query().unwrap_or("").is_empty()
        || target.fragment().is_some()
        || !(target.path().is_empty() || target.path() == "/")
    {
        return Err(ClientError::InvalidDomainOrigin);
    }

    let host = target
        .host_str()
        .ok_or(ClientError::InvalidDomainOrigin)?
        .to_lowercase();
    let host = host.trim_end_matches('.').to_string();

    if builtin_host_match(&host) || user_mirror_match(&host) {
        return Ok(AllowedDomain(format!("https://{host}")));
    }

    Err(ClientError::DomainNotAllowed(host))
}

/// 规范化一个用户提供的镜像来源（不要求已经信任），对应 `ParseMirrorOrigin`。
/// 拒绝裸 IP、单标签主机名、非 ASCII 域名（需使用 punycode），因为登录凭证
/// 会发往这个主机，错误的格式更可能是失误而非真实镜像。
pub fn parse_mirror_origin(raw: &str) -> Result<String> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(ClientError::InvalidDomainOrigin);
    }
    let with_scheme = if value.contains("://") {
        value.to_string()
    } else {
        format!("https://{value}")
    };
    let target = Url::parse(&with_scheme).map_err(|_| ClientError::InvalidDomainOrigin)?;
    if target.scheme() != "https" {
        return Err(ClientError::InvalidDomainOrigin);
    }
    if !target.username().is_empty()
        || target.password().is_some()
        || target.port().is_some()
        || !target.query().unwrap_or("").is_empty()
        || target.fragment().is_some()
        || !(target.path().is_empty() || target.path() == "/")
    {
        return Err(ClientError::InvalidDomainOrigin);
    }
    let host = target
        .host_str()
        .ok_or(ClientError::InvalidDomainOrigin)?
        .to_lowercase();
    let host = host.trim_end_matches('.').to_string();

    if host.parse::<std::net::IpAddr>().is_ok() || !host.contains('.') {
        return Err(ClientError::InvalidDomainOrigin);
    }
    for label in host.split('.') {
        if label.is_empty() || label.starts_with('-') || label.ends_with('-') {
            return Err(ClientError::InvalidDomainOrigin);
        }
        if !label
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(ClientError::InvalidDomainOrigin);
        }
    }
    Ok(format!("https://{host}"))
}

/// 替换用户信任的镜像集合。无效条目被跳过并在返回值里报告；有效条目仍然生效
/// （与 Go 版本 `SetUserMirrors` 的"部分失败不应锁死全部"语义一致）。
pub fn set_user_mirrors(origins: &[String]) -> std::result::Result<(), Vec<String>> {
    let mut hosts = Vec::new();
    let mut errs = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for raw in origins {
        match parse_mirror_origin(raw) {
            Ok(origin) => {
                let host = origin.trim_start_matches("https://").to_string();
                if seen.insert(host.clone()) {
                    hosts.push(host);
                }
            }
            Err(_) => errs.push(format!("mirror {raw:?} is not a valid domain")),
        }
    }

    *USER_MIRRORS.write().expect("user mirrors lock poisoned") = hosts;

    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs)
    }
}

pub fn user_mirrors() -> Vec<String> {
    USER_MIRRORS
        .read()
        .expect("user mirrors lock poisoned")
        .iter()
        .map(|h| format!("https://{h}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_builtin_domain() {
        let d = parse_allowed_domain("https://z-lib.gd").unwrap();
        assert_eq!(d.as_str(), "https://z-lib.gd");
    }

    #[test]
    fn rejects_non_https() {
        assert!(parse_allowed_domain("http://z-lib.gd").is_err());
    }

    #[test]
    fn rejects_unknown_domain() {
        let err = parse_allowed_domain("https://evil.example").unwrap_err();
        assert!(matches!(err, ClientError::DomainNotAllowed(_)));
    }

    #[test]
    fn rejects_domain_with_path_or_query() {
        assert!(parse_allowed_domain("https://z-lib.gd/x").is_err());
        assert!(parse_allowed_domain("https://z-lib.gd?a=1").is_err());
    }

    #[test]
    fn user_mirror_roundtrip() {
        set_user_mirrors(&["mirror.example".to_string()]).unwrap();
        let d = parse_allowed_domain("https://mirror.example").unwrap();
        assert_eq!(d.as_str(), "https://mirror.example");
        // 清理，避免影响其它测试（测试间共享 static 状态，这是全局可变状态在
        // 测试中的典型代价，正式实现可考虑用更细粒度的依赖注入替代 static）。
        set_user_mirrors(&[]).unwrap();
    }

    #[test]
    fn rejects_ip_address_mirror() {
        assert!(parse_mirror_origin("127.0.0.1").is_err());
    }

    #[test]
    fn rejects_single_label_mirror() {
        assert!(parse_mirror_origin("localhost").is_err());
    }
}
