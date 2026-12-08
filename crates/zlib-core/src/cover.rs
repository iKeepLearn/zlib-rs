//! 封面下载：把一个**不可信**的封面 URL 变成一段不超过上限的字节。
//!
//! 对应 Go 版本 `internal/zlib/cover.go` 的网络部分。解码、磁盘缓存不在这里
//! （见 `zlib-app` 的 `CoverService`）——这里只管"能不能安全地把它取回来"。
//!
//! # 为什么要单独一套 HTTP 客户端
//!
//! 封面 URL 来自镜像站的响应，而镜像是用户自己添加、未必可信的。如果用主客户端
//! （带 Cookie 存储、EAPI 请求头）去请求它：
//! - 恶意镜像可以把封面指到 `http://127.0.0.1:…`、`169.254.169.254`（云元数据）这类本机 /
//!   内网地址，让用户的机器替它发请求（SSRF）；
//! - 账号 Cookie 可能被带到第三方 CDN 域名。
//!
//! 所以封面走独立的客户端：**没有 Cookie 存储**，每一跳重定向都重新校验，
//! 只允许 `https`、不带账号密码、不带端口、主机不是本机 / 内网；没有配置代理时，
//! 连接前还会拦掉"域名解析到内网地址"的情况（DNS 重绑定）。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use futures::{Stream, StreamExt};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use reqwest::{Client as HttpClient, Url};

use crate::client::{Client, DEFAULT_USER_AGENT};

/// 封面字节上限。真实封面通常几十 KB；这个上限只是防止恶意服务器喂一个超大响应。
pub const MAX_COVER_BYTES: usize = 2 << 20;
/// 封面是顺手加载的装饰，慢的就放弃，不要让用户等。
const COVER_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_COVER_REDIRECTS: usize = 5;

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

// ---------------------------------------------------------------------------
// DNS 重绑定防护
// ---------------------------------------------------------------------------

/// 自定义 DNS 解析器：解析完先过滤掉本机 / 内网地址，reqwest 只会连返回的地址。
///
/// 检查和连接用的是**同一份**解析结果，所以不存在"检查时解析到公网、连接时又解析到内网"
/// 的时间窗口（DNS 重绑定）。
struct GuardedResolver;

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            // `ToSocketAddrs` 是阻塞调用，放到阻塞线程池里，别卡住异步运行时。
            let resolved = tokio::task::spawn_blocking(move || {
                (host.as_str(), 0).to_socket_addrs().map(Vec::from_iter)
            })
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)??;
            let public = keep_public(resolved);
            if public.is_empty() {
                return Err("cover host resolves to a local address".into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// 环境里是否配置了代理（reqwest 默认会读这些变量）。
///
/// 走代理时连接的是**代理**，解析的也是代理的主机名——而代理往往就在 127.0.0.1 上，
/// 这时如果还拦本机地址，所有封面都会失败。所以有代理就不装 DNS 拦截（目标主机名由
/// 代理去解析，字面检查仍然生效），与 Go 版本的取舍一致。
pub fn proxy_in_environment(get: impl Fn(&str) -> Option<String>) -> bool {
    [
        "ZLIB_PROXY",
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .iter()
    .any(|name| get(name).is_some_and(|v| !v.trim().is_empty()))
}

/// 构造封面专用的 HTTP 客户端。`proxy` 是用户显式配置的 `ZLIB_PROXY`。
pub(crate) fn build_cover_http(proxy: Option<&str>) -> Result<HttpClient, reqwest::Error> {
    let mut builder = HttpClient::builder()
        .user_agent(DEFAULT_USER_AGENT)
        .timeout(COVER_TIMEOUT)
        // 刻意不开 cookie_store：封面请求不能带上账号会话。
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_COVER_REDIRECTS {
                attempt.error("too many cover redirects")
            } else if validate_cover_url(attempt.url()).is_err() {
                // 重定向到内网 / 非 https 的地址：和直接请求它一样处理。
                attempt.error("invalid cover redirect")
            } else {
                attempt.follow()
            }
        }));

    if let Some(proxy_url) = proxy {
        builder = builder.proxy(reqwest::Proxy::all(proxy_url)?);
    } else if !proxy_in_environment(|name| std::env::var(name).ok()) {
        builder = builder.dns_resolver(GuardedResolver);
    }
    builder.build()
}

// ---------------------------------------------------------------------------
// 取回字节
// ---------------------------------------------------------------------------

/// 从字节流里收集数据，累计超过 `max` 就立刻放弃。
///
/// 不能"先全部读完再看大小"：恶意服务器可以不停地发数据，把内存撑爆。
pub async fn collect_capped<S, B, E>(stream: S, max: usize) -> Result<Vec<u8>, CoverError>
where
    S: Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
{
    futures::pin_mut!(stream);
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| CoverError::Unavailable)?;
        if data.len().saturating_add(chunk.as_ref().len()) > max {
            return Err(CoverError::TooLarge);
        }
        data.extend_from_slice(chunk.as_ref());
    }
    Ok(data)
}

impl Client {
    /// 取回封面的原始字节（不解码）。**不带账号 Cookie 和 EAPI 请求头**，只共享用户配置的代理。
    pub async fn fetch_cover(&self, raw: &str) -> Result<Vec<u8>, CoverError> {
        let url = resolve_cover_url(self.domain(), raw)?;
        let response = self.cover_http().get(url).send().await.map_err(|e| {
            // 只记主机名，不记整条 URL（路径里可能带令牌）。
            tracing::debug!(error = %e.without_url(), "cover request failed");
            CoverError::Unavailable
        })?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(CoverError::Unavailable);
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_COVER_BYTES as u64)
        {
            return Err(CoverError::TooLarge);
        }
        collect_capped(response.bytes_stream(), MAX_COVER_BYTES).await
    }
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

    #[test]
    fn any_configured_proxy_disables_the_dns_guard() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(!proxy_in_environment(env(&[])));
        assert!(proxy_in_environment(env(&[(
            "ZLIB_PROXY",
            "socks5://127.0.0.1:1080"
        )])));
        assert!(proxy_in_environment(env(&[(
            "https_proxy",
            "http://proxy:3128"
        )])));
        // 空白值等于没设置：客户端常会为留空的配置项传一个空变量。
        assert!(!proxy_in_environment(env(&[("HTTPS_PROXY", "  ")])));
    }

    #[tokio::test]
    async fn the_resolver_guard_refuses_a_name_that_resolves_to_loopback() {
        // `localhost` 一定解析到本机地址：守卫必须拒绝，而不是把它交给连接层。
        let resolver = GuardedResolver;
        let name: Name = "localhost".parse().unwrap();
        let err = resolver.resolve(name).await.err().expect("must be refused");
        assert!(err.to_string().contains("local address"), "{err}");
    }

    fn chunks(parts: &[&'static [u8]]) -> impl Stream<Item = Result<&'static [u8], ()>> {
        futures::stream::iter(parts.iter().copied().map(Ok))
    }

    #[tokio::test]
    async fn collect_capped_returns_everything_when_within_the_limit() {
        assert_eq!(
            collect_capped(chunks(&[b"ab", b"cd", b"e"]), 5)
                .await
                .unwrap(),
            b"abcde"
        );
        assert_eq!(collect_capped(chunks(&[]), 5).await.unwrap(), b"");
    }

    #[tokio::test]
    async fn collect_capped_stops_as_soon_as_the_limit_is_crossed() {
        assert_eq!(
            collect_capped(chunks(&[b"abc", b"def"]), 5).await,
            Err(CoverError::TooLarge)
        );
        // 恰好等于上限是允许的，多一个字节才算超。
        assert!(collect_capped(chunks(&[b"abcde"]), 5).await.is_ok());
        assert_eq!(
            collect_capped(chunks(&[b"abcdef"]), 5).await,
            Err(CoverError::TooLarge)
        );
    }

    #[tokio::test]
    async fn collect_capped_does_not_keep_reading_an_endless_stream() {
        // 恶意服务器可以一直发数据。超限必须立刻返回，而不是把流读完——这里的流永不结束。
        let endless = futures::stream::repeat_with(|| Ok::<_, ()>(vec![0u8; 1024]));
        assert_eq!(
            collect_capped(endless, 10 * 1024).await,
            Err(CoverError::TooLarge)
        );
    }

    #[tokio::test]
    async fn a_stream_error_is_reported_as_unavailable() {
        let s = futures::stream::iter(vec![Ok(b"ab".as_slice()), Err(()), Ok(b"cd".as_slice())]);
        assert_eq!(collect_capped(s, 100).await, Err(CoverError::Unavailable));
    }

    #[test]
    fn the_cover_client_builds_with_and_without_an_explicit_proxy() {
        assert!(build_cover_http(None).is_ok());
        assert!(build_cover_http(Some("http://127.0.0.1:8080")).is_ok());
        // 代理地址写错：构造时就报错，而不是等到第一次取封面。
        assert!(build_cover_http(Some("not a proxy url")).is_err());
    }
}
