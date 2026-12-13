//! 不可信 URL 的字面规则：把"来自远端响应的 URL"挡在内网和本机之外。
//!
//! 对应 Go 版本 `internal/zlib/cover.go` 的校验部分。目前的使用者是封面：封面 URL 来自
//! 镜像站的响应，而镜像是用户自己添加、未必可信的，所以取回它之前必须先过这里的检查：
//! 只允许 `https`、不带账号密码、不带端口、主机不是本机 / 内网。
//!
//! 这里**只看 URL 上写的是什么**，是纯函数，不联网。"名字解析成什么地址"以及真正的抓取
//! 在 `zlib-eapi::cover`（DNS 重绑定防护必须在连接时做，只能放在适配器里）。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use url::Url;

/// 封面加载失败的原因。故意只有粗粒度的几类、且不带 URL：
/// 封面失败在界面上只是一个"无封面"占位，不值得把远端内容带进错误文字里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CoverError {
    #[error("invalid cover URL")]
    InvalidUrl,
    #[error("cover unavailable")]
    Unavailable,
    #[error("cover exceeds size limit")]
    TooLarge,
    /// 字节取回来了，但不是我们愿意解码的图片（格式不支持、尺寸超限、已损坏）。
    #[error("unsupported cover image")]
    BadImage,
}

// ---------------------------------------------------------------------------
// URL 校验
// ---------------------------------------------------------------------------

/// 把封面引用解析成绝对 URL。引用可以是相对路径（相对当前镜像域名），也可以是绝对 URL。
pub fn resolve_cover_url(base: &str, raw: &str) -> Result<Url, CoverError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(CoverError::InvalidUrl);
    }
    let base = Url::parse(base).map_err(|_| CoverError::InvalidUrl)?;
    let url = base.join(raw).map_err(|_| CoverError::InvalidUrl)?;
    validate_cover_url(&url)?;
    Ok(url)
}

/// 封面 URL 的字面检查。重定向的每一跳都要再过一遍。
pub fn validate_cover_url(url: &Url) -> Result<(), CoverError> {
    let ok = url.scheme() == "https"
        && url.host_str().is_some_and(|h| !h.is_empty())
        // 账号密码：`https://user:pass@host/` 既可能是钓鱼写法，也可能把凭据带进日志。
        && url.username().is_empty()
        && url.password().is_none()
        // 显式端口：封面 CDN 都在默认端口，带端口基本只会是探测内网服务。
        && url.port().is_none()
        && !url.host_str().is_some_and(is_local_host);
    if ok {
        Ok(())
    } else {
        Err(CoverError::InvalidUrl)
    }
}

/// 主机名是否指向用户自己的机器或内网：本机 / 内网的 IP 字面量，或按惯例属于本地的名字。
///
/// 只看 **URL 上写的是什么**；名字解析成什么地址由连接时的 [`GuardedResolver`] 检查。
pub fn is_local_host(host: &str) -> bool {
    // IPv6 字面量在 `host_str()` 里带方括号。
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if let Ok(addr) = host.parse::<IpAddr>() {
        return is_local_addr(addr);
    }
    host == "localhost"
        || [".localhost", ".local", ".internal", ".lan", ".home.arpa"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
}

/// 地址是否属于本机 / 内网 / 不该被公网封面访问的范围。
pub fn is_local_addr(addr: IpAddr) -> bool {
    // `::ffff:127.0.0.1` 这类 IPv4 映射地址要按它里面的 IPv4 判断，否则一行就绕过去了。
    match addr.to_canonical() {
        IpAddr::V4(v4) => is_local_v4(v4),
        IpAddr::V6(v6) => is_local_v6(v6),
    }
}

fn is_local_v4(a: Ipv4Addr) -> bool {
    let [o0, o1, ..] = a.octets();
    a.is_loopback()
        || a.is_private()
        // 169.254.0.0/16，云厂商的元数据服务（169.254.169.254）在这里。
        || a.is_link_local()
        || a.is_multicast()
        || a.is_unspecified()
        || a.is_broadcast()
        // 0.0.0.0/8 "本网络"：部分系统会把它当作本机。
        || o0 == 0
        // 100.64.0.0/10 运营商级 NAT：内网的一种，Go 版本没有拦，这里一并拦掉。
        || (o0 == 100 && (64..=127).contains(&o1))
}

fn is_local_v6(a: Ipv6Addr) -> bool {
    let first = a.segments()[0];
    a.is_loopback()
        || a.is_unspecified()
        || a.is_multicast()
        // fc00::/7 唯一本地地址，相当于 IPv6 的私有网段。
        // （标准库的 `is_unique_local` / `is_unicast_link_local` 要 1.84 才稳定，
        //  工作区的 clippy MSRV 是 1.82，所以这里直接比前缀。）
        || (first & 0xfe00) == 0xfc00
        // fe80::/10 链路本地。
        || (first & 0xffc0) == 0xfe80
}

/// 解析结果里去掉本机 / 内网地址。
pub fn keep_public(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    addrs
        .into_iter()
        .filter(|a| !is_local_addr(a.ip()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn resolved(base: &str, raw: &str) -> Result<String, CoverError> {
        resolve_cover_url(base, raw).map(|u| u.to_string())
    }

    #[test]
    fn relative_and_absolute_references_resolve_against_the_mirror() {
        let base = "https://z-lib.gd";
        assert_eq!(
            resolved(base, "/covers/1.jpg").unwrap(),
            "https://z-lib.gd/covers/1.jpg"
        );
        assert_eq!(
            resolved(base, "https://cdn.example/c.jpg").unwrap(),
            "https://cdn.example/c.jpg"
        );
        // 协议相对写法继承镜像的 https。
        assert_eq!(
            resolved(base, "//cdn.example/c.jpg").unwrap(),
            "https://cdn.example/c.jpg"
        );
    }

    #[test]
    fn empty_references_are_rejected() {
        assert_eq!(
            resolved("https://z-lib.gd", ""),
            Err(CoverError::InvalidUrl)
        );
        assert_eq!(
            resolved("https://z-lib.gd", "   "),
            Err(CoverError::InvalidUrl)
        );
    }

    #[test]
    fn only_plain_https_urls_without_credentials_or_ports_are_allowed() {
        let base = "https://z-lib.gd";
        for bad in [
            "http://cdn.example/c.jpg",          // 明文
            "ftp://cdn.example/c.jpg",           // 其它协议
            "file:///etc/passwd",                // 本地文件
            "https://user:pw@cdn.example/c.jpg", // 账号密码
            "https://user@cdn.example/c.jpg",    // 只有用户名也不行
            "https://cdn.example:8443/c.jpg",    // 显式端口
            "javascript:alert(1)",
        ] {
            assert_eq!(resolved(base, bad), Err(CoverError::InvalidUrl), "{bad}");
        }
    }

    #[test]
    fn urls_naming_the_local_machine_or_network_are_rejected() {
        let base = "https://z-lib.gd";
        for bad in [
            "https://localhost/c.jpg",
            "https://LOCALHOST./c.jpg", // 大小写和末尾的点不能绕过
            "https://127.0.0.1/c.jpg",
            "https://[::1]/c.jpg",
            "https://10.0.0.5/c.jpg",
            "https://192.168.1.1/c.jpg",
            "https://169.254.169.254/latest/meta-data", // 云元数据
            "https://printer.local/c.jpg",
            "https://nas.lan/c.jpg",
            "https://svc.internal/c.jpg",
            "https://router.home.arpa/c.jpg",
            "https://app.localhost/c.jpg",
        ] {
            assert_eq!(resolved(base, bad), Err(CoverError::InvalidUrl), "{bad}");
        }
        // 名字里只是含有这些词、并不以它们结尾的公网域名不能误伤。
        assert!(resolved(base, "https://localhost-cdn.example/c.jpg").is_ok());
        assert!(resolved(base, "https://internal.example/c.jpg").is_ok());
    }

    #[test]
    fn local_address_classification_covers_private_ranges_and_v4_mapped_v6() {
        for local in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "0.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "ff02::1",
            // IPv4 映射的 IPv6：必须按里面的 IPv4 判断，否则 ::ffff:127.0.0.1 就能绕过。
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
        ] {
            assert!(is_local_addr(ip(local)), "{local} should be local");
        }
        // IPv6 前缀边界：fc00::/7 到 fdff 为止，fe80::/10 到 febf 为止。
        for local in ["fc00::", "fdff:ffff::1", "fe80::", "febf:ffff::1"] {
            assert!(is_local_addr(ip(local)), "{local} should be local");
        }
        for public in ["fbff::1", "fe00::1", "fec0::1", "2001:4860:4860::8888"] {
            assert!(!is_local_addr(ip(public)), "{public} should be public");
        }
        for public in [
            "8.8.8.8",
            "1.1.1.1",
            "172.15.0.1",
            "172.32.0.1",
            "100.63.0.1",
            "100.128.0.1",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            assert!(!is_local_addr(ip(public)), "{public} should be public");
        }
    }

    #[test]
    fn keep_public_drops_local_results_and_keeps_the_rest_in_order() {
        let sock = |s: &str| -> SocketAddr { s.parse().unwrap() };
        let kept = keep_public([
            sock("127.0.0.1:0"),
            sock("8.8.8.8:0"),
            sock("10.0.0.1:0"),
            sock("1.1.1.1:0"),
        ]);
        assert_eq!(kept, vec![sock("8.8.8.8:0"), sock("1.1.1.1:0")]);
        // 全部是内网地址：结果为空，解析器据此拒绝连接。
        assert!(keep_public([sock("192.168.0.1:0"), sock("[::1]:0")]).is_empty());
    }
}
