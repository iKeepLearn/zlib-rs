//! 查找编排：并行向多个来源发起查找，合并结果，暴露内置来源列表的解析
//! 与构造。对应 Go 版本 `internal/metasource/lookup.go`。
//!
//! 并发模型说明（与 Go 版本的差异）：Go 版本用 goroutine + channel +
//! "宽限期定时器"实现"等到至少一个来源有结果后，再给剩下的来源一点
//! 宽限时间"的语义。这里用 `tokio::time::timeout` 包裹整体查找的超时，
//! 用 `futures::future::join_all` 并发等待所有来源，取消/宽限的精细控制
//! 简化为一个统一的 `Options::timeout`——完整复刻 Go 版本的宽限期定时器
//! 需要 `tokio::select!` 在一个循环里手动管理，价值与复杂度不成比例，
//! 这里诚实简化并在文档里说明。

use std::sync::Arc;
use std::time::Duration;

use crate::merge::{DEFAULT_MAX_RESULTS, DEFAULT_MIN_SCORE, rank_and_merge};
use crate::source::{Candidate, Match, Query, Source, SourceError};
use crate::text::normalize_language;

/// 调整一次查找的行为；字段留空时使用默认值。
#[derive(Debug, Clone)]
pub struct Options {
    /// 整次查找的总超时。默认 30 秒。
    pub timeout: Duration,
    /// 低于这个分数的标题匹配会被丢弃。默认 0.45。
    pub min_score: f64,
    /// 每个来源返回的候选结果上限。默认 10。
    pub max_results: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            min_score: DEFAULT_MIN_SCORE,
            max_results: DEFAULT_MAX_RESULTS,
        }
    }
}

/// 查找的结果：每个来源各自排好序的候选结果（不同来源的结果不会被
/// 相互合并，只有同一个来源内部的重复结果会被合并），以及每个失败来源
/// 的错误。对应 Go 版本的 `Result`。
#[derive(Debug, Default)]
pub struct LookupResult {
    pub candidates: Vec<Candidate>,
    pub errors: Vec<SourceError>,
}

impl LookupResult {
    /// 把各来源的错误拼成一行，用于日志/展示。
    pub fn error_summary(&self) -> String {
        let mut parts: Vec<String> = self.errors.iter().map(|e| e.to_string()).collect();
        parts.sort();
        parts.join("; ")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error("nothing to look up: no title, author or ISBN")]
    NoQuery,
    #[error("every metadata source failed")]
    AllSourcesFailed,
}

/// 并发向每个来源发起查找，返回所有来源各自的候选结果（不跨来源合并）。
/// 空查询返回 [`LookupError::NoQuery`]；所有来源都失败且没有任何结果时
/// 返回 [`LookupError::AllSourcesFailed`]；仅仅是"没找到"不算错误，返回
/// 空结果。
pub async fn lookup(
    sources: &[Arc<dyn Source>],
    q: &Query,
    opt: Options,
) -> Result<LookupResult, LookupError> {
    if q.is_empty_query() {
        return Err(LookupError::NoQuery);
    }

    let futures = sources.iter().map(|s| {
        let s = s.clone();
        let q = q.clone();
        async move {
            let r = tokio::time::timeout(opt.timeout, s.identify(&q)).await;
            match r {
                Ok(inner) => inner,
                Err(_) => Err(SourceError::new(s.name(), "did not answer in time")),
            }
        }
    });
    let answers = futures::future::join_all(futures).await;

    let mut result = LookupResult::default();
    for (i, answer) in answers.into_iter().enumerate() {
        let name = sources[i].name();
        match answer {
            Err(e) => result.errors.push(e),
            Ok(cands) => {
                let own: Vec<Candidate> = cands
                    .into_iter()
                    .map(|mut c| {
                        c.sources = vec![name.to_string()];
                        clean_candidate(c)
                    })
                    .collect();
                let merged = rank_and_merge(q, own, opt.min_score, opt.max_results);
                for c in merged {
                    result.candidates.push(c);
                }
            }
        }
    }

    result.candidates.sort_by(|a, b| order_rows(q, a, b));

    if result.candidates.is_empty() && !sources.is_empty() && result.errors.len() == sources.len() {
        return Err(LookupError::AllSourcesFailed);
    }
    Ok(result)
}

fn order_rows(q: &Query, a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let a_isbn = a.r#match == Match::Isbn;
    let b_isbn = b.r#match == Match::Isbn;
    if a_isbn != b_isbn {
        return if a_isbn {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    b.score
        .partial_cmp(&a.score)
        .unwrap_or(Ordering::Equal)
        .then_with(|| {
            crate::merge::score_candidate(q, b)
                .1
                .partial_cmp(&crate::merge::score_candidate(q, a).1)
                .unwrap_or(Ordering::Equal)
        })
        .then_with(|| a.title.cmp(&b.title))
}

/// 对候选结果的每个文本字段做清洗（去控制字符），对应 Go 版本的
/// `cleanCandidate`。Go 版本用反射遍历任意结构体字段来做这件事（"没有
/// 字段清单要维护"）；Rust 没有运行时反射，这里改成对 `Candidate` 已知
/// 字段逐一清洗的显式实现——字段列表需要跟着 `Candidate` 的定义同步
/// 维护，这是放弃反射后的真实代价，在文档里诚实记录，而不是假装两者
/// 等价。
fn clean_candidate(mut c: Candidate) -> Candidate {
    fn clean_line(s: &str) -> String {
        s.chars()
            .filter(|ch| !ch.is_control() || *ch == '\n')
            .collect()
    }
    c.title = clean_line(&c.title);
    c.authors = c.authors.iter().map(|s| clean_line(s)).collect();
    c.publisher = clean_line(&c.publisher);
    c.languages = c.languages.iter().map(|s| clean_line(s)).collect();
    c.tags = c.tags.iter().map(|s| clean_line(s)).collect();
    c.published = clean_line(&c.published);
    // description 保留换行（简介的段落结构），只清掉其它控制字符。
    c.description = clean_line(&c.description);
    c.cover_url = clean_line(&c.cover_url);
    c.series = clean_line(&c.series);
    for id in &mut c.identifiers {
        id.scheme = clean_line(&id.scheme);
        id.value = clean_line(&id.value);
    }
    c.sources = c.sources.iter().map(|s| clean_line(s)).collect();
    c
}

/// 内置来源的名字常量。
pub const NAME_OPEN_LIBRARY: &str = "openlibrary";
pub const NAME_GOOGLE: &str = "google";
pub const NAME_GOODREADS: &str = "goodreads";
pub const NAME_DOUBAN: &str = "douban";
pub const NAME_WEREAD: &str = "weread";

/// 内置来源名称，按展示顺序排列。
pub const KNOWN_SOURCE_NAMES: &[&str] = &[
    NAME_OPEN_LIBRARY,
    NAME_GOOGLE,
    NAME_GOODREADS,
    NAME_DOUBAN,
    NAME_WEREAD,
];

/// 没有指定来源、且没有配置 Google Books API Key 时使用的默认来源。
pub const DEFAULT_SOURCE_NAMES: &[&str] = &[NAME_OPEN_LIBRARY];

/// 按书籍的语言选择默认来源：中文书用豆瓣（它覆盖中文书最好），其它
/// 语言用 Open Library，配置了 Google Books API Key 时追加 Google Books
/// （没有 Key 时它共享一个受限配额，常被拒绝）。微信读书永远不是默认
/// 来源：它会把书名发给腾讯，使用用户自己的 API Key，必须是用户主动
/// 启用的。
pub fn default_source_names_for(chinese: bool, google_key: bool) -> Vec<&'static str> {
    if chinese {
        return vec![NAME_DOUBAN];
    }
    let mut names = DEFAULT_SOURCE_NAMES.to_vec();
    if google_key {
        names.push(NAME_GOOGLE);
    }
    names
}

/// 一本书是否是中文书：语言标记为中文，或标题/首位作者写的是汉字。
/// 假名和韩文字母会排除日文/韩文书。对应 Go 版本的 `ChineseBook`：
/// 很多书的语言标记是错的，所以同时看文字本身。
pub fn chinese_book(languages: &[String], title: &str, authors: &[String]) -> bool {
    for l in languages {
        if let Some(code) = normalize_language(l) {
            if code == "zh" || code.starts_with("zh-") {
                return true;
            }
        }
    }
    if has_han(title) {
        return true;
    }
    authors.first().map(|a| has_han(a)).unwrap_or(false)
}

fn has_han(s: &str) -> bool {
    s.chars().any(|c| {
        let code = c as u32;
        (0x4E00..=0x9FFF).contains(&code) // CJK 统一表意文字基本区
    })
}

/// 校验一个逗号分隔的来源列表，返回按规范顺序排列、去重后的结果。
/// 未知名称是错误，这样保存的列表不会悄悄携带一个打错的名字。
pub fn normalize_source_list(list: &str) -> Result<String, String> {
    let mut asked: Vec<String> = Vec::new();
    for part in list.split(',') {
        let n = part.trim().to_lowercase();
        if n.is_empty() {
            continue;
        }
        if !KNOWN_SOURCE_NAMES.contains(&n.as_str()) {
            return Err(format!(
                "unknown source {n:?} (use {})",
                KNOWN_SOURCE_NAMES.join(", ")
            ));
        }
        asked.push(n);
    }
    let out: Vec<&str> = KNOWN_SOURCE_NAMES
        .iter()
        .filter(|n| asked.iter().any(|a| a == *n))
        .copied()
        .collect();
    Ok(out.join(","))
}

/// 解析一个逗号分隔的来源列表（如 "douban,openlibrary"）成名称，没有
/// 命中任何已知名称时返回空列表（不回退到默认值——那是
/// [`parse_source_names`] 的职责）。
pub fn explicit_source_names(list: &str) -> Vec<String> {
    let mut names = Vec::new();
    for part in list.split(',') {
        let n = part.trim().to_lowercase();
        if !n.is_empty() && !names.contains(&n) {
            names.push(n);
        }
    }
    names
}

/// 同 [`explicit_source_names`]，但列表为空时回退到 [`DEFAULT_SOURCE_NAMES`]。
pub fn parse_source_names(list: &str) -> Vec<String> {
    let explicit = explicit_source_names(list);
    if !explicit.is_empty() {
        return explicit;
    }
    DEFAULT_SOURCE_NAMES.iter().map(|s| s.to_string()).collect()
}

/// 内置来源需要的配置。零值会用默认（无凭证的）传输构造来源。
#[derive(Default)]
pub struct SourceConfig {
    pub google_key: Option<String>,
    pub weread_key: Option<String>,
    pub max_results: usize,
}

/// 按名字构造一组内置来源。目前只有 Open Library 有真实实现；其余名称
/// （Google/Goodreads/Douban/WeRead）构造一个总是返回"未实现"错误的占位
/// 来源，这样配置里的名字仍然有效，调用方能在查找结果的错误列表里看到
/// 明确的提示，而不是在构造阶段就 panic 或静默跳过。
pub fn new_sources(names: &[String], cfg: &SourceConfig) -> Vec<Arc<dyn Source>> {
    let mut out: Vec<Arc<dyn Source>> = Vec::new();
    for n in names {
        match n.as_str() {
            NAME_OPEN_LIBRARY => {
                out.push(Arc::new(crate::openlibrary::OpenLibrary::new(
                    cfg.max_results,
                )));
            }
            _ if KNOWN_SOURCE_NAMES.contains(&n.as_str()) => {
                out.push(Arc::new(NotImplementedSource { name: n.clone() }));
            }
            other => {
                out.push(Arc::new(UnknownSource {
                    name: other.to_string(),
                }));
            }
        }
    }
    out
}

/// 一个已知但尚未实现的来源（Google Books/Goodreads/豆瓣/微信读书）。
struct NotImplementedSource {
    name: String,
}

#[async_trait::async_trait]
impl Source for NotImplementedSource {
    fn name(&self) -> &str {
        &self.name
    }
    async fn identify(&self, _q: &Query) -> Result<Vec<Candidate>, SourceError> {
        Err(SourceError::new(
            &self.name,
            "not implemented in this Rust port yet (see README for the extension point)",
        ))
    }
}

/// 一个不在内置名单里的来源名字。
struct UnknownSource {
    name: String,
}

#[async_trait::async_trait]
impl Source for UnknownSource {
    fn name(&self) -> &str {
        &self.name
    }
    async fn identify(&self, _q: &Query) -> Result<Vec<Candidate>, SourceError> {
        Err(SourceError::new(
            &self.name,
            format!("unknown source (use {})", KNOWN_SOURCE_NAMES.join(", ")),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_source_list_sorts_into_canonical_order() {
        let result = normalize_source_list("google,openlibrary").unwrap();
        assert_eq!(result, "openlibrary,google");
    }

    #[test]
    fn normalize_source_list_rejects_unknown_name() {
        assert!(normalize_source_list("wikipedia").is_err());
    }

    #[test]
    fn parse_source_names_falls_back_to_default() {
        assert_eq!(parse_source_names(""), vec![NAME_OPEN_LIBRARY.to_string()]);
    }

    #[test]
    fn chinese_book_detects_han_characters_in_title() {
        assert!(chinese_book(&[], "三体", &[]));
        assert!(!chinese_book(&[], "Dune", &[]));
    }

    #[test]
    fn chinese_book_detects_language_tag() {
        assert!(chinese_book(&["zh".to_string()], "Untitled", &[]));
    }

    #[test]
    fn default_sources_add_google_only_with_key() {
        assert_eq!(
            default_source_names_for(false, false),
            vec![NAME_OPEN_LIBRARY]
        );
        assert_eq!(
            default_source_names_for(false, true),
            vec![NAME_OPEN_LIBRARY, NAME_GOOGLE]
        );
    }

    #[test]
    fn default_sources_for_chinese_book_is_douban() {
        assert_eq!(default_source_names_for(true, true), vec![NAME_DOUBAN]);
    }

    #[tokio::test]
    async fn lookup_rejects_empty_query() {
        let sources: Vec<Arc<dyn Source>> = vec![];
        let err = lookup(&sources, &Query::default(), Options::default())
            .await
            .unwrap_err();
        assert!(matches!(err, LookupError::NoQuery));
    }

    #[tokio::test]
    async fn lookup_with_no_sources_and_nonempty_query_returns_empty_result() {
        let sources: Vec<Arc<dyn Source>> = vec![];
        let q = Query {
            title: "Dune".to_string(),
            ..Default::default()
        };
        let result = lookup(&sources, &q, Options::default()).await.unwrap();
        assert!(result.candidates.is_empty());
        assert!(result.errors.is_empty());
    }

    struct FailingSource;
    #[async_trait::async_trait]
    impl Source for FailingSource {
        fn name(&self) -> &str {
            "failing"
        }
        async fn identify(&self, _q: &Query) -> Result<Vec<Candidate>, SourceError> {
            Err(SourceError::new("failing", "boom"))
        }
    }

    #[tokio::test]
    async fn lookup_reports_all_sources_failed() {
        let sources: Vec<Arc<dyn Source>> = vec![Arc::new(FailingSource)];
        let q = Query {
            title: "Dune".to_string(),
            ..Default::default()
        };
        let err = lookup(&sources, &q, Options::default()).await.unwrap_err();
        assert!(matches!(err, LookupError::AllSourcesFailed));
    }

    struct SucceedingSource;
    #[async_trait::async_trait]
    impl Source for SucceedingSource {
        fn name(&self) -> &str {
            "succeeding"
        }
        async fn identify(&self, _q: &Query) -> Result<Vec<Candidate>, SourceError> {
            Ok(vec![Candidate {
                title: "Dune".to_string(),
                ..Default::default()
            }])
        }
    }

    #[tokio::test]
    async fn lookup_one_source_failing_one_succeeding_is_not_all_failed() {
        let sources: Vec<Arc<dyn Source>> =
            vec![Arc::new(FailingSource), Arc::new(SucceedingSource)];
        let q = Query {
            title: "Dune".to_string(),
            ..Default::default()
        };
        let result = lookup(&sources, &q, Options::default()).await.unwrap();
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.candidates.len(), 1);
    }
}
