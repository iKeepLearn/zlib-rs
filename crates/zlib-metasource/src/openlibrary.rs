//! Open Library 数据源。对应 Go 版本 `internal/metasource/openlibrary.go`。
//!
//! 这是本次移植里唯一一个真正接入真实 API 的数据源——Open Library 是免密钥
//! 的公开服务，适合作为"这条链路真的能用"的验证对象。按 ISBN 查找返回的
//! 是具体版本（`edition_level = true`）；按书名/作者查找返回的是"作品"，
//! 不涉及具体版本，所以不带 ISBN、出版社或版本专属的出版日期。

use std::time::Duration;

use serde::Deserialize;

use crate::isbn::normalize_isbn;
use crate::source::{
    Candidate, HostPolicy, Identifier, Query, Source, SourceError, get_json, new_http_client,
};
use crate::text::{main_title, normalize_date, normalize_language};

const BASE_URL: &str = "https://openlibrary.org";
const SOURCE_NAME: &str = "Open Library";
/// 一次按书名搜索最多取回的作品数；对应 Go 版本的 `openLibraryMaxResults`。
const MAX_RESULTS_CEILING: usize = 100;

pub struct OpenLibrary {
    base: String,
    client: reqwest::Client,
    /// 本次查找的结果上限；0 表示使用默认值。
    limit: usize,
}

impl OpenLibrary {
    pub fn new(limit: usize) -> Self {
        Self::with_base(BASE_URL, limit)
    }

    /// 构造指向 `base` 的实例，供测试注入本地 mock 服务器地址。
    fn with_base(base: &str, limit: usize) -> Self {
        let host = reqwest::Url::parse(base)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
            .unwrap_or_default();
        // 两个分支都是字符串字面量，天然具有 'static 生命周期，不需要
        // 额外的转换函数——字面量常量本身就是 &'static str。
        let scheme = if base.starts_with("https") {
            "https"
        } else {
            "http"
        };
        let policy = HostPolicy::new([format!(".{host}")]);
        let client = new_http_client(Duration::from_secs(20), policy, scheme);
        Self {
            base: base.to_string(),
            client,
            limit,
        }
    }

    fn fetch_count(&self) -> usize {
        fetch_count(self.limit, MAX_RESULTS_CEILING)
    }
}

/// 结果上限的一半取整策略：取请求的两倍（去掉低质量匹配并合并版本后仍
/// 留有余量），但不超过 API 单次请求允许的最大值。对应 Go 版本的
/// `fetchCount`。
fn fetch_count(limit: usize, api_max: usize) -> usize {
    let limit = if limit == 0 {
        crate::merge::DEFAULT_MAX_RESULTS
    } else {
        limit
    };

    limit.saturating_mul(2).min(api_max)
}

#[async_trait::async_trait]
impl Source for OpenLibrary {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    async fn identify(&self, q: &Query) -> Result<Vec<Candidate>, SourceError> {
        if !q.isbns.is_empty() {
            let out = self.by_isbn(&q.isbns).await?;
            if !out.is_empty() {
                return Ok(out);
            }
        }
        if !crate::text::fold_text(&q.title).is_empty() {
            return self.by_title(q).await;
        }
        Ok(Vec::new())
    }
}

#[derive(Debug, Default, Deserialize)]
struct OlAuthorName {
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct OlPublisherName {
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct OlSubjectName {
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct OlIdentifiers {
    #[serde(default)]
    openlibrary: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OlCover {
    #[serde(default)]
    large: String,
    #[serde(default)]
    medium: String,
}

#[derive(Debug, Default, Deserialize)]
struct OlEdition {
    #[serde(default)]
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default, rename = "publish_date")]
    publish_date: String,
    #[serde(default)]
    authors: Vec<OlAuthorName>,
    #[serde(default)]
    publishers: Vec<OlPublisherName>,
    #[serde(default)]
    subjects: Vec<OlSubjectName>,
    #[serde(default)]
    identifiers: OlIdentifiers,
    #[serde(default)]
    cover: OlCover,
}

impl OpenLibrary {
    async fn by_isbn(&self, isbns: &[String]) -> Result<Vec<Candidate>, SourceError> {
        let keys: Vec<String> = isbns.iter().map(|isbn| format!("ISBN:{isbn}")).collect();
        let bibkeys = keys.join(",");
        let url = format!(
            "{}/api/books?bibkeys={}&format=json&jscmd=data",
            self.base,
            urlencode(&bibkeys)
        );
        let data: Option<std::collections::HashMap<String, OlEdition>> =
            get_json(&self.client, &url).await?;
        let Some(data) = data else {
            return Ok(Vec::new());
        };

        let mut out = Vec::new();
        // 用 keys 的顺序而不是 HashMap 的遍历顺序，保证结果顺序与查询一致。
        for key in &keys {
            let Some(e) = data.get(key) else { continue };
            if e.title.trim().is_empty() {
                continue;
            }
            let mut title = clean(&e.title);
            let subtitle = clean(&e.subtitle);
            if !subtitle.is_empty() {
                title = format!("{title}: {subtitle}");
            }

            let mut c = Candidate {
                edition_level: true,
                title,
                published: normalize_date(&e.publish_date).unwrap_or_default(),
                cover_url: first_non_empty(&[&e.cover.large, &e.cover.medium]),
                ..Default::default()
            };
            c.authors = clean_list(e.authors.iter().map(|a| a.name.clone()).collect());
            if let Some(p) = e.publishers.first() {
                c.publisher = clean(&p.name);
            }
            c.tags = clean_list(e.subjects.iter().map(|s| s.name.clone()).collect());

            // 这条记录是通过这个 ISBN 找到的，所以它就是这个版本的 ISBN。
            let isbn_value = key.strip_prefix("ISBN:").unwrap_or(key);
            if let Some(normalized) = normalize_isbn(isbn_value) {
                c.identifiers.push(Identifier {
                    scheme: "isbn".to_string(),
                    value: normalized,
                });
            }
            if let Some(ol_id) = e.identifiers.openlibrary.first() {
                c.identifiers.push(Identifier {
                    scheme: "openlibrary".to_string(),
                    value: clean(ol_id),
                });
            }
            out.push(c);
        }
        Ok(out)
    }

    async fn by_title(&self, q: &Query) -> Result<Vec<Candidate>, SourceError> {
        let main = main_title(&q.title);
        let mut url = format!(
            "{}/search.json?title={}&limit={}&fields=key,title,subtitle,author_name,first_publish_year,subject,language,cover_i",
            self.base,
            urlencode(&main),
            self.fetch_count(),
        );
        if let Some(author) = q.authors.first() {
            url.push_str("&author=");
            url.push_str(&urlencode(author));
        }

        let res: Option<OlSearch> = get_json(&self.client, &url).await?;
        let Some(res) = res else {
            return Ok(Vec::new());
        };

        let mut out = Vec::new();
        for d in res.docs {
            if d.title.trim().is_empty() {
                continue;
            }
            let mut title = clean(&d.title);
            let subtitle = clean(&d.subtitle);
            if !subtitle.is_empty() {
                title = format!("{title}: {subtitle}");
            }
            let mut c = Candidate {
                title,
                authors: clean_list(d.author_name),
                tags: clean_list(d.subject),
                ..Default::default()
            };
            if d.first_publish_year > 0 {
                c.published = d.first_publish_year.to_string();
            }
            if d.language.len() == 1 {
                if let Some(l) = normalize_language(&d.language[0]) {
                    c.languages = vec![l];
                }
            }
            if let Some(cover_id) = d.cover_i {
                if cover_id > 0 {
                    c.cover_url = format!(
                        "https://covers.openlibrary.org/b/id/{cover_id}-L.jpg?default=false"
                    );
                }
            }
            if let Some(id) = d.key.strip_prefix("/works/") {
                if !id.is_empty() {
                    c.identifiers.push(Identifier {
                        scheme: "openlibrary-work".to_string(),
                        value: clean(id),
                    });
                }
            }
            out.push(c);
        }
        Ok(out)
    }
}

#[derive(Debug, Default, Deserialize)]
struct OlSearchDoc {
    #[serde(default)]
    key: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default, rename = "author_name")]
    author_name: Vec<String>,
    #[serde(default, rename = "first_publish_year")]
    first_publish_year: i64,
    #[serde(default)]
    subject: Vec<String>,
    #[serde(default)]
    language: Vec<String>,
    #[serde(default, rename = "cover_i")]
    cover_i: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct OlSearch {
    #[serde(default)]
    docs: Vec<OlSearchDoc>,
}

fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn clean_list(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let cleaned = clean(&item);
        if cleaned.is_empty() {
            continue;
        }
        let key = cleaned.to_lowercase();
        if seen.insert(key) {
            out.push(cleaned);
        }
    }
    out
}

fn first_non_empty(vals: &[&str]) -> String {
    vals.iter()
        .find(|v| !v.is_empty())
        .map(|v| v.to_string())
        .unwrap_or_default()
}

fn urlencode(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else if c == ' ' {
                "+".to_string()
            } else {
                let mut buf = [0u8; 4];
                let bytes = c.encode_utf8(&mut buf).as_bytes();
                bytes.iter().map(|b| format!("%{b:02X}")).collect()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_count_doubles_limit_within_api_max() {
        assert_eq!(fetch_count(5, 100), 10);
    }

    #[test]
    fn fetch_count_is_capped_by_api_max() {
        assert_eq!(fetch_count(80, 100), 100);
    }

    #[test]
    fn fetch_count_handles_large_limits() {
        assert_eq!(fetch_count(80, 100), 100);
        assert_eq!(fetch_count(99999, 100), 100);
        assert_eq!(fetch_count(0, 100), 20);
    }

    #[test]
    fn fetch_count_falls_back_to_default_for_zero_or_absurd_limit() {
        assert_eq!(fetch_count(0, 100), 2 * crate::merge::DEFAULT_MAX_RESULTS);
        assert_eq!(fetch_count(99999, 100), 100);
    }

    #[test]
    fn urlencode_escapes_spaces_and_special_chars() {
        assert_eq!(urlencode("Dune: A Novel"), "Dune%3A+A+Novel");
    }

    #[test]
    fn clean_list_dedupes_case_insensitively() {
        let out = clean_list(vec![
            "Fiction".to_string(),
            "fiction".to_string(),
            "Adventure".to_string(),
        ]);
        assert_eq!(out, vec!["Fiction".to_string(), "Adventure".to_string()]);
    }

    /// 这是一个针对真实 openlibrary.org 的网络集成测试，默认不运行
    /// （`cargo test` 不会执行，需要显式 `cargo test -- --ignored` 并确保
    /// 有网络访问）。它的价值是在本地或 CI 里手动验证这条链路真的能打到
    /// 真实服务并解析出合理的结果，而不是仅仅停留在"类型检查通过"。
    #[tokio::test]
    #[ignore = "hits the real openlibrary.org API; run explicitly with --ignored"]
    async fn identify_by_isbn_against_real_api() {
        let source = OpenLibrary::new(5);
        let q = Query {
            isbns: vec!["9780441013593".to_string()],
            title: "Dune".to_string(),
            ..Default::default()
        };
        let result = source
            .identify(&q)
            .await
            .expect("real API call should succeed");
        assert!(
            !result.is_empty(),
            "Dune's well-known ISBN should return at least one candidate"
        );
        assert!(result[0].edition_level);
    }
}
