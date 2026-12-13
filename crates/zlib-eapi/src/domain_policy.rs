//! 域名允许列表：过渡期的薄封装。
//!
//! 规则本身（哪些域名可信、写法是否合规）在 [`zlib_domain::trust`]，是纯函数，
//! 同一个输入加同一个 [`TrustedMirrors`] 永远得到同一个结果，可以独立测试。
//!
//! 这里只保留一件事：**进程级的"用户信任镜像"全局表**，以及读它的同名函数，
//! 让依赖旧签名（`parse_allowed_domain(raw)`）的调用方暂时不用改。
//! 后续批次会把这张全局表收进应用上下文，到那时这个模块整个删除。

use std::sync::RwLock;

use zlib_domain::{AllowedDomain, TrustedMirrors};

use crate::errors::Result;

pub use zlib_domain::ALLOWED_DOMAIN_SUFFIXES;

/// 用户额外信任的镜像域名。读多写少，用 `RwLock` 包住。
static USER_MIRRORS: RwLock<TrustedMirrors> = RwLock::new(TrustedMirrors::new());

/// 校验一个字符串是不是允许访问的 HTTPS 域名（内置或用户信任的镜像），
/// 返回规范化后的 [`AllowedDomain`]。对应 Go 版本的 `ParseAllowedDomain`。
pub fn parse_allowed_domain(raw: &str) -> Result<AllowedDomain> {
    let mirrors = USER_MIRRORS.read().expect("user mirrors lock poisoned");
    Ok(zlib_domain::parse_allowed_domain(raw, &mirrors)?)
}

/// 规范化一个用户提供的镜像来源（不要求已经信任），对应 `ParseMirrorOrigin`。
pub fn parse_mirror_origin(raw: &str) -> Result<String> {
    Ok(zlib_domain::parse_mirror_origin(raw)?)
}

/// 替换用户信任的镜像集合。无效条目被跳过并在返回值里报告；有效条目仍然生效
/// （与 Go 版本 `SetUserMirrors` 的"部分失败不应锁死全部"语义一致）。
pub fn set_user_mirrors(origins: &[String]) -> std::result::Result<(), Vec<String>> {
    let (mirrors, rejected) = TrustedMirrors::from_origins(origins);

    *USER_MIRRORS.write().expect("user mirrors lock poisoned") = mirrors;

    if rejected.is_empty() {
        Ok(())
    } else {
        Err(rejected
            .iter()
            .map(|raw| format!("mirror {raw:?} is not a valid domain"))
            .collect())
    }
}

/// 当前生效的用户镜像，以 `https://host` 形式列出。
pub fn user_mirrors() -> Vec<String> {
    USER_MIRRORS
        .read()
        .expect("user mirrors lock poisoned")
        .origins()
}

#[cfg(test)]
mod tests {
    use zlib_domain::DomainError;

    use super::*;
    use crate::errors::ClientError;

    // 规则本身的测试在 `zlib-domain`（表驱动、不依赖全局状态）。
    // 这里只测"薄封装"自己的两件事：读全局表，以及错误被正确包进 `ClientError`。

    #[test]
    fn domain_rule_violations_are_wrapped_in_client_error() {
        let err = parse_allowed_domain("https://evil.example").unwrap_err();
        assert!(matches!(
            err,
            ClientError::Domain(DomainError::DomainNotAllowed(_))
        ));
        let err = parse_allowed_domain("http://z-lib.gd").unwrap_err();
        assert!(matches!(
            err,
            ClientError::Domain(DomainError::InvalidDomainOrigin)
        ));
    }

    #[test]
    fn user_mirror_roundtrip() {
        set_user_mirrors(&["mirror.example".to_string()]).unwrap();
        let d = parse_allowed_domain("https://mirror.example").unwrap();
        assert_eq!(d.as_str(), "https://mirror.example");
        assert_eq!(user_mirrors(), ["https://mirror.example"]);
        // 清理，避免影响其它测试（测试间共享 static 状态——这正是下一批次要把它
        // 收进应用上下文的原因）。
        set_user_mirrors(&[]).unwrap();
    }

    #[test]
    fn invalid_mirrors_are_reported_but_valid_ones_still_apply() {
        let result = set_user_mirrors(&["good.example".to_string(), "localhost".to_string()]);
        let errs = result.unwrap_err();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("localhost"));
        assert!(parse_allowed_domain("https://good.example").is_ok());
        set_user_mirrors(&[]).unwrap();
    }
}
