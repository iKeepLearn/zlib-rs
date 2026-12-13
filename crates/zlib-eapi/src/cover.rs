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
//!
//! # 分工
//!
//! URL 的字面规则（只允许 https、不带账号端口、不是内网/本机地址）和 [`CoverError`]
//! 在 `zlib-domain::untrusted_url`：它们是纯函数，可以不联网独立测试。
//! 这里负责**必须联网才能做的那部分**：独立的 HTTP 客户端、连接时的 DNS 重绑定防护、
//! 带上限的取回。

use std::net::ToSocketAddrs;
use std::time::Duration;

use futures::{Stream, StreamExt};
use reqwest::Client as HttpClient;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;

use crate::client::{Client, DEFAULT_USER_AGENT};

// 纯规则住在 zlib-domain；这里重导出，让 `zlib_eapi::cover::resolve_cover_url` 等旧路径继续可用。
pub use zlib_domain::untrusted_url::{
    CoverError, is_local_addr, is_local_host, keep_public, resolve_cover_url, validate_cover_url,
};

/// 封面字节上限。真实封面通常几十 KB；这个上限只是防止恶意服务器喂一个超大响应。
pub const MAX_COVER_BYTES: usize = 2 << 20;
/// 封面是顺手加载的装饰，慢的就放弃，不要让用户等。
const COVER_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_COVER_REDIRECTS: usize = 5;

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

/// 要不要给封面客户端装 DNS 重绑定拦截。
///
/// 只有在**没有任何代理**的时候才装：走代理时连接的是**代理**，解析的是代理的主机名，
/// 而代理往往就在 127.0.0.1 上，这时再拦本机地址会让所有封面都失败；目标主机名由代理去解析，
/// URL 的字面检查仍然生效。这与 Go 版本的取舍一致。
/// 单独拎成一个纯函数，是为了能直接测它的真值表——`HttpClient` 构造出来之后看不出里面有没有装解析器。
///
/// - `proxy`：显式配置的代理（`ZLIB_PROXY`）；
/// - `proxy_in_effect`：请求最终会不会走代理（显式配置了，或环境里有标准代理变量）。
fn dns_guard_needed(proxy: Option<&str>, proxy_in_effect: bool) -> bool {
    proxy.is_none() && !proxy_in_effect
}

/// 构造封面专用的 HTTP 客户端。
///
/// - `proxy`：用户显式配置的代理（`ZLIB_PROXY`）；
/// - `proxy_in_effect`：请求最终会不会走代理。**由调用方告知，这里不再自己去读环境变量**——
///   以前这里直接 `std::env::var`，同一个"有没有代理"的问题在三个地方各回答一次，规则还不一致。
pub(crate) fn build_cover_http(
    proxy: Option<&str>,
    proxy_in_effect: bool,
) -> Result<HttpClient, reqwest::Error> {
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
    }
    if dns_guard_needed(proxy, proxy_in_effect) {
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

    // URL 字面规则与内网地址判断的测试在 `zlib-domain::untrusted_url`。
    // 这里只测必须依赖网络栈 / 异步运行时的部分。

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
        assert!(build_cover_http(None, false).is_ok());
        assert!(build_cover_http(None, true).is_ok());
        assert!(build_cover_http(Some("http://127.0.0.1:8080"), true).is_ok());
        // 代理地址写错：构造时就报错，而不是等到第一次取封面。
        assert!(build_cover_http(Some("not a proxy url"), true).is_err());
    }

    #[test]
    fn the_dns_guard_is_installed_only_when_no_proxy_is_in_effect() {
        // 真值表。失败模式：有代理时仍然装拦截，代理在 127.0.0.1 上，所有封面都会取不到；
        // 没代理时漏装拦截，则恶意镜像可以用域名指向内网地址（DNS 重绑定）。
        assert!(dns_guard_needed(None, false), "没有任何代理：必须装");
        assert!(!dns_guard_needed(None, true), "环境里有代理：不能装");
        assert!(
            !dns_guard_needed(Some("http://127.0.0.1:7890"), true),
            "显式代理：不能装"
        );
        // 调用方漏告知 `proxy_in_effect` 时，只要显式配置了代理也不能装。
        assert!(!dns_guard_needed(Some("http://127.0.0.1:7890"), false));
    }
}
