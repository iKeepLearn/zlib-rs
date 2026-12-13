//! 元数据来源的核心领域类型：`Query`、`Candidate`、`Source` trait，以及
//! 一个带主机白名单的 HTTP 客户端构造器。对应 Go 版本
//! `internal/metasource/source.go`。
//!
//! 安全设计延续 `zlib-domain::trust`（域名信任规则）的思路：发往第三方元数据源的
//! 请求不带任何凭证，且重定向必须停留在显式允许的主机列表内——这和
//! `zlib-eapi::Client` 里"重定向策略必须显式声明"的理念是同一个原则在
//! 不同 crate 里的应用。

use std::time::Duration;

use reqwest::{Client as HttpClient, Url, redirect::Policy};
use serde::{Deserialize, Serialize};

use crate::isbn::normalize_isbn;

pub const USER_AGENT: &str = "zlib-metadata-lookup (+https://github.com/heartleo/zlib)";
/// 单次响应体读取上限（4 MiB），对应 Go 版本的 `maxBodyBytes`。
pub const MAX_BODY_BYTES: usize = 4 << 20;

/// 描述要查找的书籍。对应 Go 版本的 `Query`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Query {
    pub title: String,
    #[serde(default)]
    pub authors: Vec<String>,
    /// 合法的 ISBN-13，见 [`normalize_isbn`]。
    #[serde(default)]
    pub isbns: Vec<String>,
    /// `isbns` 里没有任何来源背书的那些（例如下载记录自带、未经确认的
    /// ISBN）。它们照常参与查找，但只有标题高度一致时才能确认匹配
    /// （见 `merge::score_candidate` 里的 `hint_title_similarity`）。
    #[serde(default)]
    pub unconfirmed: Vec<String>,
    /// 标题是否来自文件名或下载记录猜测的，而不是用户/文件本身确认的。
    /// 这类标题和"未确认 ISBN"往往同出一个来源记录，不能互相佐证。
    #[serde(default)]
    pub title_guessed: bool,
    pub publisher: String,
    pub year: String,
}

impl Query {
    /// 把 `isbn`（必须已经是合法的 ISBN-13）加入未确认列表，已存在时不重复添加。
    pub fn add_unconfirmed_isbn(&mut self, isbn: &str) {
        if isbn.is_empty() || self.isbns.iter().any(|v| v == isbn) {
            return;
        }
        self.isbns.push(isbn.to_string());
        self.unconfirmed.push(isbn.to_string());
    }

    /// 是否没有任何可供查找的信息。
    pub fn is_empty_query(&self) -> bool {
        self.isbns.is_empty()
            && crate::text::fold_text(&self.title).is_empty()
            && self.authors.is_empty()
    }
}

/// 一本书的标识符（ISBN、豆瓣 ID、Goodreads ID 等）。对应
/// Go 版本依赖的 `ebookmeta.Identifier`——这里内联一个最小定义，
/// 避免 `zlib-metasource` 对尚处骨架阶段的 `zlib-ebookmeta` 产生实质依赖；
/// 等 `zlib-ebookmeta` 的元数据模型稳定后，可以把这个类型换成从那边导入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identifier {
    pub scheme: String,
    pub value: String,
}

/// 一个来源描述的书籍，或多个来源合并后的结果。对应 Go 版本的 `Candidate`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Candidate {
    /// 贡献了这个候选结果的来源名称，按查找顺序排列。
    #[serde(default)]
    pub sources: Vec<String>,
    pub title: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub publisher: String,
    /// BCP 47 语言标签。
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// `YYYY`、`YYYY-MM` 或 `YYYY-MM-DD`。
    #[serde(default)]
    pub published: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub identifiers: Vec<Identifier>,
    #[serde(default)]
    pub cover_url: String,
    /// 书籍所属丛书名；`series_index` 是其在丛书中的位置，0 表示未知。
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub series_index: f64,
    /// 这个来源是否描述了一个具体版本（因此它的 ISBN 真的属于这本书）。
    /// 按书名搜索返回的是"作品级"结果，不涉及具体版本，ISBN/出版社/
    /// 出版日期这些版本相关字段不应该被信任。
    #[serde(default)]
    pub edition_level: bool,
    pub r#match: Match,
    pub score: f64,
    /// 封面优先级，数值越小越优先；不对外序列化（纯内部排序用）。
    #[serde(skip)]
    pub cover_rank: i32,
}

impl Candidate {
    /// 候选结果的 ISBN-13，没有则返回 `None`。
    pub fn isbn(&self) -> Option<&str> {
        self.identifiers
            .iter()
            .find(|id| id.scheme == "isbn")
            .map(|id| id.value.as_str())
    }

    /// 丛书名与位置的展示文本，如 "Name #2"；没有丛书名时为空字符串。
    pub fn series_label(&self) -> String {
        series_text(&self.series, self.series_index)
    }
}

pub fn series_text(name: &str, index: f64) -> String {
    if name.is_empty() {
        return String::new();
    }
    if index > 0.0 {
        format!("{name} #{}", format_series_index(index))
    } else {
        name.to_string()
    }
}

fn format_series_index(index: f64) -> String {
    if index == index.trunc() {
        format!("{}", index as i64)
    } else {
        format!("{index}")
    }
}

/// 候选结果与查询的关系分类。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Match {
    /// 还未评分。
    #[default]
    None,
    /// 与查询共享一个 ISBN。
    Isbn,
    /// 按标题与作者匹配。
    Title,
}

/// 查询时产生的 ISBN。对应 `QueryFromMetadata` 的用途——当从本地文件的
/// 元数据构造查询时使用；这里不依赖 `zlib-ebookmeta`（尚处骨架阶段），
/// 调用方自行从文件元数据里取出字段后调用这个构造函数。
pub fn query_from_file_metadata(
    title: &str,
    authors: &[String],
    isbn: Option<&str>,
    zlib_record_isbn: Option<&str>,
) -> Query {
    let mut q = Query {
        title: title.to_string(),
        authors: authors.to_vec(),
        ..Default::default()
    };
    if let Some(isbn) = isbn.and_then(normalize_isbn) {
        q.isbns.push(isbn);
    }
    // 下载记录自带但未经确认的 ISBN：匹配器会标记标题不符的命中，
    // 所以一个错误的 ISBN 不会被当作精确匹配。
    if let Some(isbn) = zlib_record_isbn.and_then(normalize_isbn) {
        q.add_unconfirmed_isbn(&isbn);
    }
    q
}

/// 一本书籍目录。对应 Go 版本的 `Source` 接口。
#[async_trait::async_trait]
pub trait Source: Send + Sync {
    fn name(&self) -> &str;
    /// 返回 `q` 的候选结果；什么都没找到不算错误。
    async fn identify(&self, q: &Query) -> Result<Vec<Candidate>, SourceError>;
}

/// 一个来源的失败，保留下来以便整次查找在报告它时不必整体失败。
#[derive(Debug, thiserror::Error)]
#[error("{origin}: {message}")]
pub struct SourceError {
    pub origin: String,
    pub message: String,
}

impl SourceError {
    pub fn new(origin: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
            message: message.into(),
        }
    }
}

/// 一个来源允许发往的主机列表。以 `.` 开头的条目匹配该域名及其所有子域；
/// 其它条目精确匹配一个 `host:port`，所以同一主机的另一个端口被视为不同
/// 服务器。对应 Go 版本的 `hostPolicy`。
#[derive(Debug, Clone)]
pub struct HostPolicy(Vec<String>);

impl HostPolicy {
    pub fn new(hosts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(hosts.into_iter().map(|h| h.into().to_lowercase()).collect())
    }

    pub fn allows(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or("").to_lowercase();
        let port_is_default = url.port().is_none();
        for h in &self.0 {
            if let Some(domain) = h.strip_prefix('.') {
                if port_is_default && (host.ends_with(domain) || host == domain) {
                    return true;
                }
            } else if host == *h {
                return true;
            }
        }
        false
    }
}

/// 构造一个不携带凭证、设定总超时、且重定向被限制在允许主机列表内的
/// HTTP 客户端。对应 Go 版本的 `newHTTPClient`：每一跳都必须停留在
/// `scheme` 声明的协议和 `policy` 允许的主机上，最多跟随 5 次重定向。
pub fn new_http_client(timeout: Duration, policy: HostPolicy, scheme: &'static str) -> HttpClient {
    HttpClient::builder()
        .user_agent(USER_AGENT)
        .timeout(timeout)
        .redirect(Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many redirects");
            }
            let url = attempt.url().clone();
            if url.scheme() != scheme || !policy.allows(&url) {
                return attempt.error(format!(
                    "redirect to {} is not allowed",
                    url.host_str().unwrap_or("")
                ));
            }
            attempt.follow()
        }))
        .build()
        .expect("http client with explicit redirect policy must build")
}

/// 发起一次 GET 请求并把响应体解析成 `T`。读取上限 [`MAX_BODY_BYTES`]；
/// 429 映射为限流错误，404 映射为"未找到"，其它非 200 状态映射为通用错误。
pub async fn get_json<T: serde::de::DeserializeOwned>(
    client: &HttpClient,
    url: &str,
) -> Result<Option<T>, SourceError> {
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| SourceError::new("http", strip_url(&e)))?;

    let status = resp.status();
    if status.as_u16() == 429 {
        return Err(SourceError::new("http", "rate limited"));
    }
    if status.as_u16() == 404 {
        return Ok(None);
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| SourceError::new("http", strip_url(&e)))?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(SourceError::new("http", "response too large"));
    }
    if !status.is_success() {
        return Err(SourceError::new(
            "http",
            format!("unexpected HTTP status {status}"),
        ));
    }

    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| SourceError::new("http", format!("unreadable response: {e}")))
}

/// 从传输层错误里去掉请求 URL：它可能携带书名和作者，不应该出现在
/// 面向用户的错误消息里。对应 Go 版本的 `stripURL`。
fn strip_url(err: &reqwest::Error) -> String {
    // reqwest::Error 的 Display 实现本身有时会包含 URL；这里只取
    // 错误的"种类"描述（超时/连接失败等），不转述底层 URL。
    if err.is_timeout() {
        "request timed out".to_string()
    } else if err.is_connect() {
        "connection failed".to_string()
    } else if err.is_decode() {
        "could not decode response".to_string()
    } else {
        "request failed".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_policy_matches_subdomain() {
        let policy = HostPolicy::new([".openlibrary.org"]);
        let url = Url::parse("https://covers.openlibrary.org/b/id/1-L.jpg").unwrap();
        assert!(policy.allows(&url));
    }

    #[test]
    fn host_policy_matches_bare_domain() {
        let policy = HostPolicy::new([".openlibrary.org"]);
        let url = Url::parse("https://openlibrary.org/").unwrap();
        assert!(policy.allows(&url));
    }

    #[test]
    fn host_policy_rejects_unrelated_host() {
        let policy = HostPolicy::new([".openlibrary.org"]);
        let url = Url::parse("https://evil.example/").unwrap();
        assert!(!policy.allows(&url));
    }

    #[test]
    fn host_policy_exact_entry_does_not_match_subdomain() {
        let policy = HostPolicy::new(["openlibrary.org"]);
        let url = Url::parse("https://covers.openlibrary.org/").unwrap();
        assert!(!policy.allows(&url));
    }

    #[test]
    fn query_empty_detection() {
        let q = Query::default();
        assert!(q.is_empty_query());
        let q2 = Query {
            title: "Dune".to_string(),
            ..Default::default()
        };
        assert!(!q2.is_empty_query());
    }

    #[test]
    fn add_unconfirmed_isbn_does_not_duplicate() {
        let mut q = Query::default();
        q.add_unconfirmed_isbn("9780134685991");
        q.add_unconfirmed_isbn("9780134685991");
        assert_eq!(q.isbns.len(), 1);
        assert_eq!(q.unconfirmed.len(), 1);
    }

    #[test]
    fn series_label_formats_integer_index() {
        assert_eq!(series_text("Dune", 2.0), "Dune #2");
    }

    #[test]
    fn series_label_formats_fractional_index() {
        assert_eq!(series_text("Dune", 2.5), "Dune #2.5");
    }

    #[test]
    fn series_label_without_index() {
        assert_eq!(series_text("Dune", 0.0), "Dune");
    }
}
