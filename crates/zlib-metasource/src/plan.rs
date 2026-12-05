//! 元数据候选的变更规划：对比候选结果与文件现有元数据，决定要提议哪些
//! 字段变更，以及匹配确信度决定每条变更默认是否被采用。对应 Go 版本
//! `internal/metasource/plan.go`。
//!
//! 这是"把查找结果变成真正要写回文件的改动"这件事的核心逻辑——不是简单
//! 地把候选结果整个覆盖过去：
//! - 候选没有、或与现有值相同的字段不提议改动。
//! - 标签是"合并"不是"替换"：候选的标签追加到现有标签里，不丢弃已有的。
//! - 只有确信的匹配（ISBN 匹配且标题也吻合）才默认勾选"版本相关"字段
//!   （出版社/出版日期/语言/标识符）——它们在同一本书的不同版本之间会变,
//!   一个仅靠标题匹配的候选很可能描述的是另一个版本。
//! - ISBN 匹配但标题不符的候选，整条都不默认勾选，并标注"可能是另一本书"。

use std::collections::HashSet;

use crate::isbn::normalize_isbn;
use crate::source::{Candidate, Match, series_text};

/// 这个 crate 目前不直接依赖 `zlib-ebookmeta::Metadata`（避免引入跨 crate
/// 的强耦合，metasource 的定位是"不知道 CLI/文件格式"的纯领域逻辑）。
/// `CurrentMetadata` 是调用方（`zlib-app`）从真实的
/// `zlib_ebookmeta::Metadata` 转换出的最小只读视图，只包含 `Plan` 需要
/// 比较的字段。
#[derive(Debug, Clone, Default)]
pub struct CurrentMetadata {
    pub title: String,
    pub authors: Vec<String>,
    pub series: String,
    pub series_index: f64,
    pub publisher: String,
    pub languages: Vec<String>,
    pub tags: Vec<String>,
    pub published: String,
    pub description: String,
    pub cover: String,
    /// `scheme -> value`，对应文件已有的标识符。
    pub identifiers: Vec<(String, String)>,
}

impl CurrentMetadata {
    pub fn identifier(&self, scheme: &str) -> &str {
        self.identifiers
            .iter()
            .find(|(s, _)| s.eq_ignore_ascii_case(scheme))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }
}

/// 字段名常量的命名空间。不是一个会被实例化的类型——只用作
/// `Field::TITLE` 这种常量访问；之前的版本声明了一个从未被构造过的
/// `pub struct Field(pub String)` 元组结构体，是多余的死代码，这里改成
/// 一个空结构体（仅承载关联常量，不持有数据）。
pub struct Field;

impl Field {
    pub const TITLE: &'static str = "title";
    pub const AUTHORS: &'static str = "authors";
    pub const SERIES: &'static str = "series";
    pub const PUBLISHER: &'static str = "publisher";
    pub const LANGUAGES: &'static str = "languages";
    pub const TAGS: &'static str = "tags";
    pub const PUBLISHED: &'static str = "published";
    pub const DESCRIPTION: &'static str = "description";
    /// 候选的封面图片。字节数据需要按需下载（`FieldCover` 只携带 URL），
    /// 对应 Go 版本的注释。
    pub const COVER: &'static str = "cover";
}

/// 一条提议的变更，以及它是否应该在没有用户干预时默认生效。
#[derive(Debug, Clone)]
pub struct Change {
    pub field: String,
    /// 展示文本；`old` 为空字符串表示该字段原本为空。
    pub old: String,
    pub new: String,
    /// 文件原本没有这个字段的值。替换文件已有的值永远需要一次明确决定
    /// （对应 `Fill`）。
    pub fill: bool,
    /// 匹配不确定时对这一行的提示；确信的匹配下为空字符串。
    pub note: Option<&'static str>,
    /// 是否默认被选中（未经用户干预就会生效）。
    pub preselect: bool,
    /// 封面变更的图片来源 URL；非封面变更为空字符串。
    pub cover_url: String,
    /// 这个变更对应的标识符 scheme（仅当 `field` 是 `"identifier:xxx"`
    /// 形式时有值），用于 [`build_changes`] 定位具体写入哪个 scheme。
    #[allow(unused)]
    identifier_scheme: Option<String>,
    /// 这条变更要写入的具体值（标题/作者列表以 JSON 简单编码等由
    /// [`build_changes`] 按 `field` 解读，这里统一存成字符串/列表的
    /// 原始值，避免定义一整套枚举只为了内部传递）。
    value: ChangeValue,
}

#[derive(Debug, Clone)]
enum ChangeValue {
    Text(String),
    List(Vec<String>),
    SeriesIndex(String, f64),
    Identifier(String, String),
    None,
}

/// 匹配不确定时的提示文案。
pub const NOTE_CHECK_EDITION: &str = "check edition";
pub const NOTE_OTHER_BOOK: &str = "may be another book";

/// 一个字段是否在同一本书的不同版本之间会变化——这类字段只有确信的匹配
/// 才默认采用。
fn is_edition_field(field: &str) -> bool {
    field == Field::PUBLISHER
        || field == Field::PUBLISHED
        || field == Field::LANGUAGES
        || field.starts_with("identifier:")
}

/// 一个来源允许写入的标识符 scheme。`uuid` 从不在这个列表里：它标识的是
/// 具体这一份文件，不该从目录数据里覆盖。
const WRITABLE_IDENTIFIERS: &[&str] = &[
    "isbn",
    "google",
    "openlibrary",
    "goodreads",
    "douban",
    "weread",
];

pub fn writable_identifier(scheme: &str) -> bool {
    WRITABLE_IDENTIFIERS.contains(&scheme.trim().to_lowercase().as_str())
}

fn fold_eq(a: &str, b: &str) -> bool {
    crate::text::fold_text(a) == crate::text::fold_text(b)
}

fn same_list(a: &[String], b: &[String], key: impl Fn(&str) -> String) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| key(x) == key(y))
}

/// `cand` 是否只是 `cur` 的一个精度更低的版本（如 "2003" 对 "2003-08-26"）。
fn less_specific_same(cur: &str, cand: &str) -> bool {
    !cur.is_empty() && cand.len() < cur.len() && cur.starts_with(cand)
}

/// 列出候选 `cand` 相对 `cur` 会改变的字段。候选没有的字段、或与现有值
/// 相同的字段不出现在结果里。文件自己的唯一标识符和封面优先级不属于
/// 这个规划的职责范围。
pub fn plan(cur: &CurrentMetadata, cand: &Candidate) -> Vec<Change> {
    let mut out = Vec::new();

    if !cand.title.is_empty() && !fold_eq(&cur.title, &cand.title) {
        out.push(Change {
            field: Field::TITLE.to_string(),
            old: cur.title.clone(),
            new: cand.title.clone(),
            fill: cur.title.is_empty(),
            note: None,
            preselect: false,
            cover_url: String::new(),
            identifier_scheme: None,
            value: ChangeValue::Text(cand.title.clone()),
        });
    }

    if !cand.authors.is_empty() && !same_list(&cur.authors, &cand.authors, crate::text::person_key)
    {
        out.push(Change {
            field: Field::AUTHORS.to_string(),
            old: cur.authors.join(" & "),
            new: cand.authors.join(" & "),
            fill: cur.authors.is_empty(),
            note: None,
            preselect: false,
            cover_url: String::new(),
            identifier_scheme: None,
            value: ChangeValue::List(cand.authors.clone()),
        });
    }

    // 候选命名了文件已有的丛书名但没给出位置时，什么都不提议——不能把
    // 文件已有的位置信息丢掉。
    let cur_series = series_text(&cur.series, cur.series_index);
    let cand_series_same_name_no_index =
        fold_eq(&cur.series, &cand.series) && cand.series_index == 0.0;
    if !cand.series.is_empty()
        && !cand_series_same_name_no_index
        && !fold_eq(&cur_series, &cand.series_label())
    {
        out.push(Change {
            field: Field::SERIES.to_string(),
            old: cur_series.clone(),
            new: cand.series_label(),
            fill: cur.series.is_empty(),
            note: None,
            preselect: false,
            cover_url: String::new(),
            identifier_scheme: None,
            value: ChangeValue::SeriesIndex(cand.series.clone(), cand.series_index),
        });
    }

    if !cand.publisher.is_empty() && !fold_eq(&cur.publisher, &cand.publisher) {
        out.push(Change {
            field: Field::PUBLISHER.to_string(),
            old: cur.publisher.clone(),
            new: cand.publisher.clone(),
            fill: cur.publisher.is_empty(),
            note: None,
            preselect: false,
            cover_url: String::new(),
            identifier_scheme: None,
            value: ChangeValue::Text(cand.publisher.clone()),
        });
    }

    if !cand.languages.is_empty()
        && !same_list(&cur.languages, &cand.languages, |s| s.to_lowercase())
    {
        out.push(Change {
            field: Field::LANGUAGES.to_string(),
            old: cur.languages.join(", "),
            new: cand.languages.join(", "),
            fill: cur.languages.is_empty(),
            note: None,
            preselect: false,
            cover_url: String::new(),
            identifier_scheme: None,
            value: ChangeValue::List(cand.languages.clone()),
        });
    }

    if !cand.tags.is_empty() {
        // 标签是追加合并，不是替换：保留文件已有的标签。
        let mut merged = cur.tags.clone();
        let existing_lower: HashSet<String> = cur.tags.iter().map(|t| t.to_lowercase()).collect();
        for t in &cand.tags {
            if !existing_lower.contains(&t.to_lowercase()) {
                merged.push(t.clone());
            }
        }
        if merged.len() > cur.tags.len() {
            out.push(Change {
                field: Field::TAGS.to_string(),
                old: cur.tags.join(", "),
                new: merged.join(", "),
                fill: cur.tags.is_empty(),
                note: None,
                preselect: false,
                cover_url: String::new(),
                identifier_scheme: None,
                value: ChangeValue::List(merged),
            });
        }
    }

    // 作品级结果只知道作品首次出版的年份,这和这个具体版本的出版日期
    // 是两件事,不能相互替代。
    if !cand.published.is_empty()
        && cand.edition_level
        && cand.published != cur.published
        && !less_specific_same(&cur.published, &cand.published)
    {
        out.push(Change {
            field: Field::PUBLISHED.to_string(),
            old: cur.published.clone(),
            new: cand.published.clone(),
            fill: cur.published.is_empty(),
            note: None,
            preselect: false,
            cover_url: String::new(),
            identifier_scheme: None,
            value: ChangeValue::Text(cand.published.clone()),
        });
    }

    if !cand.description.is_empty() && !fold_eq(&cur.description, &cand.description) {
        out.push(Change {
            field: Field::DESCRIPTION.to_string(),
            old: cur.description.clone(),
            new: cand.description.clone(),
            fill: cur.description.is_empty(),
            note: None,
            preselect: false,
            cover_url: String::new(),
            identifier_scheme: None,
            value: ChangeValue::Text(cand.description.clone()),
        });
    }

    if !cand.cover_url.is_empty() {
        let host = url_host(&cand.cover_url).unwrap_or_else(|| "a catalogue".to_string());
        out.push(Change {
            field: Field::COVER.to_string(),
            old: cur.cover.clone(),
            new: format!("image from {host}"),
            fill: cur.cover.is_empty(),
            note: None,
            preselect: false,
            cover_url: cand.cover_url.clone(),
            identifier_scheme: None,
            value: ChangeValue::None,
        });
    }

    for &scheme in WRITABLE_IDENTIFIERS {
        let value = cand
            .identifiers
            .iter()
            .find(|id| id.scheme == scheme)
            .map(|id| id.value.clone())
            .unwrap_or_default();
        if value.is_empty() || (scheme == "isbn" && !cand.edition_level) {
            continue;
        }
        let mut old = cur.identifier(scheme).to_string();
        if scheme == "isbn" {
            let normalized = normalize_isbn(&old).unwrap_or_default();
            old = if normalized.is_empty() && !cur.identifier("isbn").is_empty() {
                // 文件自己写的值不是合法 ISBN，仍然展示原样。
                cur.identifier("isbn").to_string()
            } else {
                normalized
            };
        }
        if old == value {
            continue;
        }
        out.push(Change {
            field: format!("identifier:{scheme}"),
            old: cur.identifier(scheme).to_string(),
            new: value.clone(),
            fill: old.is_empty(),
            note: None,
            preselect: false,
            cover_url: String::new(),
            identifier_scheme: Some(scheme.to_string()),
            value: ChangeValue::Identifier(scheme.to_string(), value),
        });
    }

    // 匹配的确信程度决定哪些字段默认勾选：只有 ISBN 匹配且标题也吻合
    // （score >= 1）才是确信的；其它任何情况（包括完全没记录匹配方式的
    // 候选）都当作猜测处理——一个被写入的猜测值还会在以后的查找里被
    // 当成权威的 ISBN 使用，危害比"这次没有自动填上"大得多。
    let confirmed = cand.r#match == Match::Isbn && cand.score >= 1.0;
    let suspect = cand.r#match == Match::Isbn && cand.score < 1.0;
    for ch in &mut out {
        ch.preselect = ch.fill;
        if suspect {
            ch.preselect = false;
            ch.note = Some(NOTE_OTHER_BOOK);
        } else if !confirmed && is_edition_field(&ch.field) {
            ch.preselect = false;
            ch.note = Some(NOTE_CHECK_EDITION);
        }
    }

    out
}

fn url_host(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// 把 `plan` 里被 `selected` 选中的变更，整理成一组字段级的赋值描述，
/// 供调用方（`zlib-app`）转成真正的 `zlib_ebookmeta::Changes`。
///
/// 这里不直接返回 `zlib_ebookmeta::Changes`——理由同 [`CurrentMetadata`]：
/// `zlib-metasource` 不直接依赖 `zlib-ebookmeta`。返回一个中间表示
/// [`BuiltChanges`]，调用方在知道两个 crate 真实类型的那一层（`zlib-app`）
/// 再做最后的转换。封面变更被排除在外：它的图片字节需要调用方按
/// `cover_url` 另行下载，对应 Go 版本的注释。
pub fn build_changes(plan: &[Change], selected: impl Fn(&Change) -> bool) -> Option<BuiltChanges> {
    let mut out = BuiltChanges::default();
    let mut any = false;
    for ch in plan {
        if !selected(ch) {
            continue;
        }
        any = true;
        match (&ch.value, ch.field.as_str()) {
            (ChangeValue::Text(v), Field::TITLE) => out.title = Some(v.clone()),
            (ChangeValue::List(v), Field::AUTHORS) => out.authors = Some(v.clone()),
            (ChangeValue::SeriesIndex(name, index), Field::SERIES) => {
                out.series = Some(name.clone());
                out.series_index = Some(*index);
            }
            (ChangeValue::Text(v), Field::PUBLISHER) => out.publisher = Some(v.clone()),
            (ChangeValue::List(v), Field::LANGUAGES) => out.languages = Some(v.clone()),
            (ChangeValue::List(v), Field::TAGS) => out.tags = Some(v.clone()),
            (ChangeValue::Text(v), Field::PUBLISHED) => out.published = Some(v.clone()),
            (ChangeValue::Text(v), Field::DESCRIPTION) => out.description = Some(v.clone()),
            (ChangeValue::Identifier(scheme, value), _) => {
                out.identifiers.push((scheme.clone(), value.clone()));
            }
            _ => {}
        }
    }
    if !any {
        return None;
    }
    Some(out)
}

/// `build_changes` 的中间结果：字段名到新值的映射，不依赖
/// `zlib-ebookmeta` 的具体类型。
#[derive(Debug, Clone, Default)]
pub struct BuiltChanges {
    pub title: Option<String>,
    pub authors: Option<Vec<String>>,
    pub series: Option<String>,
    pub series_index: Option<f64>,
    pub publisher: Option<String>,
    pub languages: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub published: Option<String>,
    pub description: Option<String>,
    pub identifiers: Vec<(String, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Identifier;

    fn base_cur() -> CurrentMetadata {
        CurrentMetadata::default()
    }

    fn confirmed_isbn_candidate(title: &str) -> Candidate {
        Candidate {
            title: title.to_string(),
            r#match: Match::Isbn,
            score: 1.0,
            edition_level: true,
            ..Default::default()
        }
    }

    #[test]
    fn plan_proposes_title_when_file_has_none() {
        let cur = base_cur();
        let cand = confirmed_isbn_candidate("Dune");
        let changes = plan(&cur, &cand);
        let title_change = changes.iter().find(|c| c.field == Field::TITLE).unwrap();
        assert_eq!(title_change.new, "Dune");
        assert!(title_change.fill);
        assert!(
            title_change.preselect,
            "a confirmed match should preselect a fill"
        );
    }

    #[test]
    fn plan_skips_title_when_already_matching() {
        let cur = CurrentMetadata {
            title: "Dune".to_string(),
            ..Default::default()
        };
        let cand = confirmed_isbn_candidate("DUNE"); // 大小写不同，折叠后应视为相同
        let changes = plan(&cur, &cand);
        assert!(!changes.iter().any(|c| c.field == Field::TITLE));
    }

    #[test]
    fn suspect_isbn_match_deselects_everything_and_notes_other_book() {
        let cur = base_cur();
        let mut cand = confirmed_isbn_candidate("Dune");
        cand.score = 0.5; // ISBN 匹配但标题不符
        let changes = plan(&cur, &cand);
        assert!(!changes.is_empty());
        for ch in &changes {
            assert!(
                !ch.preselect,
                "a suspect match must not preselect any field"
            );
            assert_eq!(ch.note, Some(NOTE_OTHER_BOOK));
        }
    }

    #[test]
    fn title_only_match_does_not_preselect_edition_fields() {
        let cur = base_cur();
        let cand = Candidate {
            title: "Dune".to_string(),
            publisher: "Ace Books".to_string(),
            r#match: Match::Title,
            score: 0.9,
            edition_level: true,
            ..Default::default()
        };
        let changes = plan(&cur, &cand);
        let publisher_change = changes
            .iter()
            .find(|c| c.field == Field::PUBLISHER)
            .unwrap();
        assert!(
            !publisher_change.preselect,
            "unconfirmed match must not preselect edition-specific fields"
        );
        assert_eq!(publisher_change.note, Some(NOTE_CHECK_EDITION));
        // 标题本身不是 "版本相关" 字段，确信度不足也应该默认勾选（它是 Fill）。
        let title_change = changes.iter().find(|c| c.field == Field::TITLE).unwrap();
        assert!(
            title_change.preselect,
            "title is not an edition field and the file has no title yet"
        );
    }

    #[test]
    fn tags_are_merged_not_replaced() {
        let cur = CurrentMetadata {
            tags: vec!["Fiction".to_string()],
            ..Default::default()
        };
        let cand = Candidate {
            tags: vec!["Fiction".to_string(), "Science Fiction".to_string()],
            r#match: Match::Isbn,
            score: 1.0,
            ..Default::default()
        };
        let changes = plan(&cur, &cand);
        let tags_change = changes.iter().find(|c| c.field == Field::TAGS).unwrap();
        assert_eq!(tags_change.new, "Fiction, Science Fiction");
    }

    #[test]
    fn identifier_change_proposed_when_different_from_current() {
        let cur = base_cur();
        let cand = Candidate {
            identifiers: vec![Identifier {
                scheme: "isbn".to_string(),
                value: "9780441013593".to_string(),
            }],
            edition_level: true,
            r#match: Match::Isbn,
            score: 1.0,
            ..Default::default()
        };
        let changes = plan(&cur, &cand);
        assert!(
            changes
                .iter()
                .any(|c| c.field == "identifier:isbn" && c.new == "9780441013593")
        );
    }

    #[test]
    fn build_changes_only_includes_selected_entries() {
        let cur = base_cur();
        let cand = confirmed_isbn_candidate("Dune");
        let changes = plan(&cur, &cand);
        let built = build_changes(&changes, |c| c.field == Field::TITLE).unwrap();
        assert_eq!(built.title, Some("Dune".to_string()));
        assert!(built.authors.is_none());
    }

    #[test]
    fn build_changes_returns_none_when_nothing_selected() {
        let cur = base_cur();
        let cand = confirmed_isbn_candidate("Dune");
        let changes = plan(&cur, &cand);
        let built = build_changes(&changes, |_| false);
        assert!(built.is_none());
    }
}
