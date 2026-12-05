//! 格式无关的书籍元数据模型。对应 Go 版本 `internal/ebookmeta/meta.go`。

/// 一本书的格式无关元数据视图。读取时每个字符串都会清洗掉控制字符，
/// 所以可以安全打印。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metadata {
    pub title: String,
    pub title_sort: String,
    pub authors: Vec<String>,
    pub author_sort: String,
    pub publisher: String,
    pub languages: Vec<String>,
    pub tags: Vec<String>,
    pub series: String,
    pub series_index: f64,
    pub identifiers: Vec<Identifier>,
    pub published: String,
    pub description: String,
    /// 0（未设置）到 5 星，允许半星。
    pub rating: f64,
    /// 内嵌封面的媒体类型，没有封面或格式不支持封面时为空字符串。
    pub cover: String,
    /// EPUB 包声明为"唯一标识符"的那个 `dc:identifier` 的 scheme。包必须
    /// 保留一个唯一标识符——它的值可以改，但这个标识符本身不能被移除。
    /// 其它格式这个字段始终为空字符串。
    pub unique_scheme: String,
}

/// 一个带类型的书籍标识符，如 `isbn:9780000000000`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identifier {
    pub scheme: String,
    pub value: String,
}

impl Metadata {
    /// 返回 `scheme`（大小写不敏感）对应的值，没有则返回空字符串。
    pub fn identifier(&self, scheme: &str) -> &str {
        self.identifiers
            .iter()
            .find(|id| id.scheme.eq_ignore_ascii_case(scheme))
            .map(|id| id.value.as_str())
            .unwrap_or("")
    }

    /// 替换 `scheme` 的值；`value` 为空时移除该 scheme。
    pub fn set_identifier(&mut self, scheme: &str, value: &str) {
        let scheme = scheme.trim().to_lowercase();
        self.identifiers
            .retain(|id| !id.scheme.eq_ignore_ascii_case(&scheme));
        if !value.is_empty() {
            self.identifiers.push(Identifier {
                scheme,
                value: value.to_string(),
            });
        }
        self.identifiers.sort_by(|a, b| a.scheme.cmp(&b.scheme));
    }

    /// 对格式读取器填充的每个字段做清洗规范化。
    pub(crate) fn clean(&mut self) {
        self.title = clean_string(&self.title);
        self.title_sort = clean_string(&self.title_sort);
        self.authors = clean_list(&self.authors);
        self.author_sort = clean_string(&self.author_sort);
        self.publisher = clean_string(&self.publisher);
        self.languages = clean_list(&self.languages);
        self.tags = clean_list(&self.tags);
        self.series = clean_string(&self.series);
        if self.series_index < 0.0 {
            self.series_index = 0.0;
        }
        let old_ids = std::mem::take(&mut self.identifiers);
        for id in old_ids {
            let scheme = clean_string(&id.scheme);
            let value = clean_string(&id.value);
            if !scheme.is_empty() && !value.is_empty() && self.identifier(&scheme).is_empty() {
                self.set_identifier(&scheme, &value);
            }
        }
        self.published = clean_string(&self.published);
        self.description = clean_text(&self.description);
        self.rating = clamp_rating(self.rating);
    }
}

/// 要写入的图片封面数据。
#[derive(Debug, Clone)]
pub struct Cover {
    pub data: Vec<u8>,
    /// `image/jpeg`、`image/png`、`image/gif` 或 `image/webp`。
    pub media_type: String,
}

impl Cover {
    /// 这个封面媒体类型通常对应的文件扩展名（含点）。
    pub fn ext(&self) -> &'static str {
        cover_ext(&self.media_type)
    }
}

pub(crate) fn cover_ext(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => ".png",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        _ => ".jpg",
    }
}

/// 要更新的字段列表。`None` 表示保持原值；`Some(_)` 替换旧值，空值表示
/// 清空该字段。
#[derive(Debug, Clone, Default)]
pub struct Changes {
    pub title: Option<String>,
    pub title_sort: Option<String>,
    pub authors: Option<Vec<String>>,
    pub author_sort: Option<String>,
    pub publisher: Option<String>,
    pub languages: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub series: Option<String>,
    pub series_index: Option<f64>,
    /// scheme 映射到新值；空字符串表示移除该 scheme。
    pub identifiers: std::collections::BTreeMap<String, String>,
    pub published: Option<String>,
    pub description: Option<String>,
    pub rating: Option<f64>,
    pub cover: Option<Cover>,
}

impl Changes {
    /// 是否什么都没改变。
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.title_sort.is_none()
            && self.authors.is_none()
            && self.author_sort.is_none()
            && self.publisher.is_none()
            && self.languages.is_none()
            && self.tags.is_none()
            && self.series.is_none()
            && self.series_index.is_none()
            && self.identifiers.is_empty()
            && self.published.is_none()
            && self.description.is_none()
            && self.rating.is_none()
            && self.cover.is_none()
    }

    /// 把已设置的字段拷贝到 `m` 里。封面不在这里处理——每种格式各自
    /// 负责嵌入图片数据。
    pub fn apply(&self, m: &mut Metadata) {
        // 排序值描述的是旧标题/作者；标题或作者变了但没给新排序值时，
        // 旧的排序值应该被丢弃（它描述的是不再存在的旧值）。
        if self.title.is_some() && self.title_sort.is_none() {
            m.title_sort.clear();
        }
        if self.authors.is_some() && self.author_sort.is_none() {
            m.author_sort.clear();
        }
        if let Some(v) = &self.title {
            m.title = clean_string(v);
        }
        if let Some(v) = &self.title_sort {
            m.title_sort = clean_string(v);
        }
        if let Some(v) = &self.authors {
            m.authors = clean_list(v);
        }
        if let Some(v) = &self.author_sort {
            m.author_sort = clean_string(v);
        }
        if let Some(v) = &self.publisher {
            m.publisher = clean_string(v);
        }
        if let Some(v) = &self.languages {
            m.languages = clean_list(v);
        }
        if let Some(v) = &self.tags {
            m.tags = clean_list(v);
        }
        if let Some(v) = &self.series {
            m.series = clean_string(v);
        }
        if let Some(v) = self.series_index {
            m.series_index = v;
        }
        for (scheme, value) in &self.identifiers {
            m.set_identifier(&clean_string(scheme), &clean_string(value));
        }
        if let Some(v) = &self.published {
            m.published = clean_string(v);
        }
        if let Some(v) = &self.description {
            m.description = clean_text(v);
        }
        if let Some(v) = self.rating {
            m.rating = clamp_rating(v);
        }
    }
}

fn clamp_rating(r: f64) -> f64 {
    if r.is_nan() || r < 0.0 {
        return 0.0;
    }
    if r > 5.0 {
        return 5.0;
    }
    ((r * 2.0 + 0.5).floor()) / 2.0
}

/// 判断一个字符是否是双向文本格式控制符（LRM/RLM/ALM 以及
/// LRE/RLE/PDF/LRO/RLO 和 LRI/RLI/FSI/PDI 这组）。
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}')
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// 清洗单行字段用的文本：丢掉控制字符和双向格式控制符，折叠连续空白。
pub(crate) fn clean_string(s: &str) -> String {
    let mapped: String = s
        .chars()
        .filter_map(|c| match c {
            '\n' | '\t' | '\r' => Some(' '),
            c if c.is_control() || is_bidi_control(c) => None,
            c => Some(c),
        })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 多行文本（如简介）用的清洗：换行保留。
pub(crate) fn clean_text(s: &str) -> String {
    let s = s.replace("\r\n", "\n");
    let mapped: String = s
        .chars()
        .filter_map(|c| match c {
            '\n' | '\t' => Some(c),
            '\r' => Some('\n'),
            c if c.is_control() || is_bidi_control(c) => None,
            c => Some(c),
        })
        .collect();
    mapped.trim().to_string()
}

fn clean_list(items: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let cleaned = clean_string(item);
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

/// 清洗来自不可信来源的单行文本（公开 API，对应 Go 版本的 `CleanLine`）。
pub fn clean_line(s: &str) -> String {
    clean_string(s)
}

/// 清洗来自不可信来源的多行文本，如简介（公开 API，对应 `CleanText`）。
pub fn clean_text_public(s: &str) -> String {
    clean_text(s)
}

/// 渲染一个不带 ".0" 结尾的丛书位置数值。
pub(crate) fn format_index(f: f64) -> String {
    if f == f.trunc() {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// 读取一个丛书位置数值，无法解析时返回 0。
pub(crate) fn parse_index(s: &str) -> f64 {
    match s.trim().parse::<f64>() {
        Ok(f) if f.is_finite() && (0.0..=1e6).contains(&f) => f,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_lookup_is_case_insensitive() {
        let mut m = Metadata::default();
        m.set_identifier("ISBN", "9780441013593");
        assert_eq!(m.identifier("isbn"), "9780441013593");
    }

    #[test]
    fn set_identifier_with_empty_value_removes_it() {
        let mut m = Metadata::default();
        m.set_identifier("isbn", "9780441013593");
        m.set_identifier("isbn", "");
        assert_eq!(m.identifier("isbn"), "");
    }

    #[test]
    fn clean_string_collapses_whitespace_and_strips_control_chars() {
        assert_eq!(clean_string("  Dune \t Messiah  \n"), "Dune Messiah");
    }

    #[test]
    fn clean_text_keeps_newlines_but_strips_control_chars() {
        assert_eq!(
            clean_text("Line one\n\nLine two\r\n"),
            "Line one\n\nLine two"
        );
    }

    #[test]
    fn clamp_rating_rounds_to_nearest_half() {
        assert_eq!(clamp_rating(3.7), 3.5);
        assert_eq!(clamp_rating(3.8), 4.0);
    }

    #[test]
    fn clamp_rating_clamps_out_of_range() {
        assert_eq!(clamp_rating(-1.0), 0.0);
        assert_eq!(clamp_rating(9.0), 5.0);
        assert_eq!(clamp_rating(f64::NAN), 0.0);
    }

    #[test]
    fn apply_changes_clears_title_sort_when_title_changes_without_new_sort() {
        let mut m = Metadata {
            title_sort: "Old Sort".to_string(),
            ..Default::default()
        };
        let changes = Changes {
            title: Some("New Title".to_string()),
            ..Default::default()
        };
        changes.apply(&mut m);
        assert_eq!(m.title, "New Title");
        assert_eq!(m.title_sort, "");
    }

    #[test]
    fn apply_changes_keeps_title_sort_when_explicitly_given() {
        let mut m = Metadata {
            title_sort: "Old Sort".to_string(),
            ..Default::default()
        };
        let changes = Changes {
            title: Some("New Title".to_string()),
            title_sort: Some("New Sort".to_string()),
            ..Default::default()
        };
        changes.apply(&mut m);
        assert_eq!(m.title_sort, "New Sort");
    }

    #[test]
    fn format_index_drops_trailing_zero() {
        assert_eq!(format_index(2.0), "2");
        assert_eq!(format_index(2.5), "2.5");
    }

    #[test]
    fn is_empty_detects_truly_empty_changes() {
        assert!(Changes::default().is_empty());
        let changes = Changes {
            title: Some("X".to_string()),
            ..Default::default()
        };
        assert!(!changes.is_empty());
    }
}
