//! 域名探测：对应 Go 版本 `internal/zlib/domain_probe.go`。
//!
//! 只发起**无认证的 GET**，从不修改客户端配置的默认域名。重定向由本模块
//! 手动跟随（而不是交给 reqwest），这样才能精确区分三种情形：
//! 自我重定向（DiamWall 的典型表现）、普通重定向循环、正常的 3xx 跳转。
//! 探测结果的分类逻辑拆成纯函数（`is_diamwall_title` 等），不依赖网络即可测试。

use std::collections::HashSet;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION, SET_COOKIE};
use reqwest::redirect::Policy;
use serde::Serialize;
use url::Url;

use zlib_domain::{ALLOWED_DOMAIN_SUFFIXES, TrustedMirrors};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PROBE_REDIRECTS: usize = 3;
const MAX_PROBE_BODY_BYTES: usize = 64 << 10;
const PROBE_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 每个 Z-Library EAPI 主机都能在未登录时应答的端点。
pub const EAPI_DOMAINS_INFO_PATH: &str = "/eapi/info/domains";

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
    fn new(domain: &str) -> Self {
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

#[derive(Debug, Clone, Default)]
pub struct ProbeOptions {
    /// 覆盖 `ZLIB_PROXY`（空则不走代理）。
    pub proxy: Option<String>,
    /// 探测候选域名下的某个路径；`None` 探测根路径。
    pub path: Option<String>,
}

/// doctor 要检查的域名：先内置，再用户信任的镜像（去重）。
///
/// 用户信任的镜像由调用方显式给出（通常是从当前配置现算出来的 [`TrustedMirrors`]），
/// 不读任何全局状态：同一个集合永远得到同一个列表。
pub fn known_domains_with(mirrors: &TrustedMirrors) -> Vec<String> {
    merge_known_domains(&mirrors.origins())
}

/// 内置域名在前，用户镜像（`https://host` 形式）在后；已经出现过的不重复列出
/// （用户把内置域名也加进了镜像列表时就会发生）。
fn merge_known_domains(user_origins: &[String]) -> Vec<String> {
    let mut domains: Vec<String> = ALLOWED_DOMAIN_SUFFIXES
        .iter()
        .map(|s| format!("https://{s}"))
        .collect();
    for mirror in user_origins {
        if !domains.contains(mirror) {
            domains.push(mirror.clone());
        }
    }
    domains
}

/// 检查一个域名。任何分支都不会 panic，也不会修改全局状态。
pub async fn probe_domain(domain: &str, opts: &ProbeOptions) -> DomainCheck {
    let domain = domain.trim().trim_end_matches('/');
    let mut result = DomainCheck::new(domain);

    let mut current = match Url::parse(domain) {
        Ok(u) if (u.scheme() == "https" || u.scheme() == "http") && u.host_str().is_some() => u,
        _ => {
            result.detail = "domain must be an absolute HTTP URL".to_string();
            return result;
        }
    };
    if let Some(path) = opts.path.as_deref().filter(|p| !p.is_empty()) {
        // 只接受绝对路径：拒绝 "//evil.example/x" 这类能换掉 host 的写法。
        let joined = if path.starts_with('/') && !path.starts_with("//") {
            current.join(path).ok()
        } else {
            None
        };
        match joined {
            Some(u) if u.host_str() == current.host_str() => current = u,
            _ => {
                result.detail = "probe path must be an absolute URL path".to_string();
                return result;
            }
        }
    }
    let eapi_probe = opts
        .path
        .as_deref()
        .is_some_and(|p| p.starts_with("/eapi/"));

    let mut builder = reqwest::Client::builder()
        .user_agent(PROBE_USER_AGENT)
        .timeout(PROBE_TIMEOUT)
        .redirect(Policy::none());
    if let Some(proxy_url) = opts.proxy.as_deref().filter(|p| !p.trim().is_empty()) {
        match reqwest::Proxy::all(proxy_url) {
            Ok(proxy) => builder = builder.proxy(proxy),
            Err(e) => {
                result.status = DomainStatus::NetworkError;
                result.detail = e.to_string();
                return result;
            }
        }
    }
    let client = match builder.build() {
        Ok(c) => c,
        Err(e) => {
            result.status = DomainStatus::NetworkError;
            result.detail = e.to_string();
            return result;
        }
    };

    // DiamWall 的 `__diamwall` cookie 是“放行凭证”，只有当整条链路最终没有
    // 解析到真实应答时，它才是被拦截的证据（见 `blocked_or_loop`）。
    let mut saw_diamwall_cookie = false;
    let mut seen: HashSet<String> = HashSet::new();

    for redirects in 0.. {
        let current_url = current.to_string();
        result.final_url = current_url.clone();
        if !seen.insert(current_url.clone()) {
            return blocked_or_loop(
                result,
                saw_diamwall_cookie,
                "redirected to a previously visited URL",
            );
        }

        let accept = if eapi_probe {
            "application/json"
        } else {
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
        };
        let resp = match client
            .get(current.clone())
            .header(ACCEPT, accept)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                result.status = DomainStatus::NetworkError;
                result.detail = describe_reqwest_error(&e);
                return result;
            }
        };

        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|loc| current.join(loc).ok());
        if resp
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.to_ascii_lowercase().contains("__diamwall"))
        {
            saw_diamwall_cookie = true;
        }
        result.http_status = Some(status);
        result.final_url = resp.url().to_string();

        let body = match read_limited(resp).await {
            Ok(b) => b,
            Err(e) => {
                result.status = DomainStatus::NetworkError;
                result.detail = describe_reqwest_error(&e);
                return result;
            }
        };

        if is_diamwall_status(status)
            || (is_html_content_type(content_type.as_deref()) && is_diamwall_title(&body))
        {
            result.status = DomainStatus::DiamWallBlocked;
            result.detail = "DiamWall anti-bot response".to_string();
            return result;
        }
        if is_challenge_page(&String::from_utf8_lossy(&body)) {
            result.status = DomainStatus::Challenged;
            result.detail = "HTML challenge; EAPI unavailable".to_string();
            return result;
        }
        if (200..300).contains(&status) {
            if eapi_probe && serde_json::from_slice::<serde_json::Value>(&body).is_err() {
                result.status = DomainStatus::HttpError;
                result.detail = "EAPI returned non-JSON content".to_string();
                return result;
            }
            if opts.path.as_deref() == Some(EAPI_DOMAINS_INFO_PATH) {
                result.zlib_eapi = is_zlib_domains_answer(&body);
            }
            result.status = DomainStatus::Healthy;
            return result;
        }
        if !(300..400).contains(&status) {
            result.status = DomainStatus::HttpError;
            result.detail = format!("HTTP {status}");
            return result;
        }
        let Some(next) = location else {
            result.status = DomainStatus::HttpError;
            result.detail = format!("HTTP {status} without a valid Location header");
            return result;
        };
        if redirects >= MAX_PROBE_REDIRECTS {
            return blocked_or_loop(
                result,
                saw_diamwall_cookie,
                &format!("exceeded {MAX_PROBE_REDIRECTS} redirects"),
            );
        }
        current = next;
    }
    unreachable!("the redirect loop only exits through return")
}

fn blocked_or_loop(mut result: DomainCheck, saw_cookie: bool, detail: &str) -> DomainCheck {
    if saw_cookie {
        result.status = DomainStatus::DiamWallBlocked;
        result.detail = "DiamWall anti-bot redirect that never resolves".to_string();
    } else {
        result.status = DomainStatus::RedirectLoop;
        result.detail = detail.to_string();
    }
    result
}

async fn read_limited(mut resp: reqwest::Response) -> Result<Vec<u8>, reqwest::Error> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() >= MAX_PROBE_BODY_BYTES {
            body.truncate(MAX_PROBE_BODY_BYTES);
            break;
        }
    }
    Ok(body)
}

/// 去掉 reqwest 错误里的请求 URL（可能带查询串），只保留传输层原因。
fn describe_reqwest_error(err: &reqwest::Error) -> String {
    let mut text = if err.is_timeout() {
        "timeout".to_string()
    } else if err.is_connect() {
        "connection failed".to_string()
    } else {
        // reqwest 的顶层 Display 带请求 URL（可能含查询串），这里只给出分类，
        // 具体原因由下面的 source 链补充。
        "request failed".to_string()
    };
    let mut source = std::error::Error::source(err);
    while let Some(s) = source {
        text.push_str(": ");
        text.push_str(&s.to_string());
        source = s.source();
    }
    text
}

/// DiamWall 对被拒请求使用的非标准状态码：513 “Verifying your browser”、517 “Access Denied”。
pub fn is_diamwall_status(status: u16) -> bool {
    status == 513 || status == 517
}

/// HTML 内容类型？未声明或无法解析时按 HTML 处理——没带类型的拦截页也要能抓到；
/// 明确声明为非 HTML（尤其是 EAPI 的 application/json）则完全不扫描。
pub fn is_html_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type.map(str::trim).filter(|c| !c.is_empty()) else {
        return true;
    };
    let media = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "text/html" || media == "application/xhtml+xml"
}

/// 只认 `<title>` 里含 diamwall 的页面。裸子串搜索会误伤正常内容：搜索页会把
/// 查询词回显进结果，书名/简介也可能含这个词。
pub fn is_diamwall_title(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("<title") {
        let after = &rest[start + "<title".len()..];
        // `<title` 后必须紧跟 `>` 或空白，排除 `<titles>` 之类。
        if !after.starts_with(['>', ' ', '\t', '\n', '\r']) {
            rest = after;
            continue;
        }
        let Some(open_end) = after.find('>') else {
            return false;
        };
        let content = &after[open_end + 1..];
        let Some(close) = content.find("</title>") else {
            return false;
        };
        // Go 版本的正则 `<title[^>]*>[^<]*diamwall[^<]*</title>`：标题内不能再含 `<`。
        let title = &content[..close];
        return !title.contains('<') && title.contains("diamwall");
    }
    false
}

/// 形如 `'<40 位十六进制>','c_token=` 的浏览器挑战页（小于 20000 字节）。
pub fn is_challenge_page(html: &str) -> bool {
    if html.len() >= 20_000 {
        return false;
    }
    let marker = "','c_token=";
    let mut from = 0;
    while let Some(pos) = html[from..].find(marker) {
        let abs = from + pos;
        let before = &html.as_bytes()[..abs];
        if before.len() >= 41
            && before[before.len() - 41] == b'\''
            && before[before.len() - 40..]
                .iter()
                .all(u8::is_ascii_hexdigit)
        {
            return true;
        }
        from = abs + marker.len();
    }
    false
}

fn is_zlib_domains_answer(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .is_some_and(|v| {
            v.get("success").and_then(|s| s.as_i64()) == Some(1)
                && v.get("domains").is_some_and(|d| d.is_array())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diamwall_statuses_are_513_and_517_only() {
        assert!(is_diamwall_status(513));
        assert!(is_diamwall_status(517));
        assert!(!is_diamwall_status(403));
        assert!(!is_diamwall_status(200));
    }

    #[test]
    fn diamwall_title_requires_the_title_element() {
        assert!(is_diamwall_title(
            b"<html><head><TITLE>DiamWall - Verifying</TITLE></head></html>"
        ));
        assert!(is_diamwall_title(
            b"<title lang=en>Access denied | diamwall</title>"
        ));
        // 搜索页回显查询词、书名含该词：不能判为拦截。
        assert!(!is_diamwall_title(
            b"<title>Search</title><p>results for diamwall</p>"
        ));
        assert!(!is_diamwall_title(b"<titles>diamwall</titles>"));
        assert!(!is_diamwall_title(b"not html at all"));
    }

    #[test]
    fn content_type_html_detection_defaults_to_html_when_unknown() {
        assert!(is_html_content_type(None));
        assert!(is_html_content_type(Some("")));
        assert!(is_html_content_type(Some("text/html; charset=utf-8")));
        assert!(!is_html_content_type(Some("application/json")));
    }

    #[test]
    fn challenge_page_needs_a_40_hex_token_before_marker() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        assert!(is_challenge_page(&format!("x'{hash}','c_token=abc")));
        assert!(
            !is_challenge_page(&format!("x{hash}','c_token=abc")),
            "缺少起始引号"
        );
        assert!(!is_challenge_page("'xyz','c_token="), "长度不足 40 位");
        assert!(
            !is_challenge_page(&format!("{}'{hash}','c_token=", "a".repeat(20_000))),
            "超过 20000 字节不判定"
        );
    }

    #[test]
    fn zlib_answer_needs_success_and_domains_array() {
        assert!(is_zlib_domains_answer(br#"{"success":1,"domains":[]}"#));
        assert!(!is_zlib_domains_answer(b"{}"));
        assert!(!is_zlib_domains_answer(br#"{"success":0,"error":"x"}"#));
        assert!(!is_zlib_domains_answer(br#"{"success":1,"domains":"no"}"#));
    }

    #[tokio::test]
    async fn invalid_domain_and_bad_path_are_reported_without_network() {
        let check = probe_domain("not a url", &ProbeOptions::default()).await;
        assert_eq!(check.status, DomainStatus::InvalidDomain);

        let opts = ProbeOptions {
            path: Some("//evil.example/x".into()),
            proxy: None,
        };
        let check = probe_domain("https://z-lib.gd", &opts).await;
        assert_eq!(check.status, DomainStatus::InvalidDomain);
        assert!(check.detail.contains("absolute URL path"));
    }

    #[test]
    fn known_domains_lists_every_builtin_suffix_as_https() {
        let domains = known_domains_with(&TrustedMirrors::new());
        assert!(domains.len() >= ALLOWED_DOMAIN_SUFFIXES.len());
        assert!(domains.contains(&"https://z-lib.gd".to_string()));
        assert!(domains.iter().all(|d| d.starts_with("https://")));
    }

    fn mirrors(origins: &[&str]) -> TrustedMirrors {
        let owned: Vec<String> = origins.iter().map(|s| s.to_string()).collect();
        TrustedMirrors::from_origins(&owned).0
    }

    #[test]
    fn known_domains_with_no_mirrors_is_exactly_the_builtin_list() {
        let domains = known_domains_with(&TrustedMirrors::new());
        let builtin: Vec<String> = ALLOWED_DOMAIN_SUFFIXES
            .iter()
            .map(|s| format!("https://{s}"))
            .collect();
        assert_eq!(domains, builtin);
    }

    #[test]
    fn known_domains_with_appends_user_mirrors_after_the_builtin_ones_in_order() {
        let domains = known_domains_with(&mirrors(&["b.example", "a.example"]));
        let n = ALLOWED_DOMAIN_SUFFIXES.len();
        assert_eq!(domains.len(), n + 2);
        assert_eq!(domains[n], "https://b.example");
        assert_eq!(domains[n + 1], "https://a.example");
    }

    #[test]
    fn a_mirror_that_is_already_builtin_is_not_listed_twice() {
        // 失败模式：用户把内置域名也加进了镜像列表，doctor 会把它探测两遍。
        let domains = known_domains_with(&mirrors(&["z-lib.gd", "extra.example"]));
        let count = domains.iter().filter(|d| *d == "https://z-lib.gd").count();
        assert_eq!(count, 1);
        assert!(domains.contains(&"https://extra.example".to_string()));
    }

    #[test]
    fn known_domains_with_is_deterministic_for_the_same_mirror_set() {
        // 同一个输入永远给出同一个结果（没有任何隐藏的全局输入）。
        let explicit = mirrors(&["only-here.example"]);
        let first = known_domains_with(&explicit);
        let second = known_domains_with(&explicit);
        assert_eq!(first, second);
        assert!(first.contains(&"https://only-here.example".to_string()));
    }
}
