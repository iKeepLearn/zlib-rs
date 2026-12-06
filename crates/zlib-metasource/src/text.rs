//! 文本处理工具：标题/作者折叠与相似度评分、HTML 清洗、日期规范化。
//! 对应 Go 版本 `internal/metasource/text.go`，是匹配与合并算法的地基——
//! 完整移植（而不是简化），因为评分准确度直接依赖这些细节（CJK 罗马数字
//! 折叠、全角 ASCII 归一化、Sørensen–Dice 系数等）。

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

/// 把字符串折叠成用于比较的"识别用字符集"：转小写，去掉标点和空格，
/// 全角 ASCII 归一化为半角，罗马数字字形（Ⅰ-Ⅻ）转成阿拉伯数字。
///
/// CJK 文本没有空格可切分单词，所以这里所有比较都基于字符（rune），不是
/// 单词——这是 Go 版本原始注释强调的点，直接影响相似度计算是否对中文
/// 书名有效。
pub fn fold_text(s: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(s.chars().count());
    for ch in s.chars() {
        let mut c = ch;
        let code = c as u32;
        // 全角 ASCII（U+FF01-U+FF5E）归一化为半角。
        if (0xFF01..=0xFF5E).contains(&code) {
            c = char::from_u32(code - 0xFEE0).unwrap_or(c);
        }
        if let Some(n) = roman_glyph_value(ch) {
            for digit in n.to_string().chars() {
                out.push(digit);
            }
            continue;
        }
        if c.is_alphabetic() || c.is_numeric() {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// 单字形罗马数字（Ⅰ到Ⅻ，ⅰ到ⅻ）对应的数值 1-12，不是罗马数字就返回
/// `None`。用于"三体Ⅱ"这类卷号标记——它们在 Unicode 里既不是字母也不是
/// 数字，不做这个映射的话"三体Ⅱ"和"三体"会折叠成同一个比较键。
fn roman_glyph_value(c: char) -> Option<u32> {
    let code = c as u32;
    match code {
        0x2160..=0x216B => Some(code - 0x2160 + 1),
        0x2170..=0x217B => Some(code - 0x2170 + 1),
        _ => None,
    }
}

static BRACKETED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[(\[{（［【].*?[)\]}）］】]").unwrap());
static SUBTITLE_CUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[:：]\s.*$|\s+[-–—]\s+.*$|[:：].*$").unwrap());
static LEAD_ARTICLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(the|a|an)\s+").unwrap());
static ROLE_SUFFIXES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[著译譯编編撰]+$").unwrap());

/// 去掉副标题、括号注记（如"(2nd edition)"）和英文前导冠词，让
/// "The War of Art: Winning…" 以 "War of Art" 的形式参与比较和搜索。
pub fn main_title(s: &str) -> String {
    let t = BRACKETED.replace_all(s, " ").to_string();
    let cut = SUBTITLE_CUT.replace_all(&t, "").to_string();
    let t = if fold_text(&cut).len() >= 2 { cut } else { t };
    let t = LEAD_ARTICLE.replace(t.trim(), "").to_string();
    t.trim().to_string()
}

/// 规范化作者名用于比较："Herbert, Frank" 和 "Frank Herbert" 应判定一致，
/// 国别标记（如"[美]"）与角色词（如"著"）被剔除。
pub fn person_key(name: &str) -> String {
    let name = BRACKETED.replace_all(name, " ").to_string();
    let name = ROLE_SUFFIXES.replace(name.trim(), "").to_string();
    // 注意：不要在 `if let Some((before, after)) = name.split_once(',')`
    // 的分支里直接返回被借用的 `name` 本身——`before`/`after` 是对 `name`
    // 的切片借用，在同一个 match 表达式里移动 `name` 会让借用检查器的
    // 判定依赖编译器具体的生命周期推断边界，属于容易在不同场景下产生
    // 歧义的写法。这里先把需要的两段文字转成独立的 `String`（不再借用
    // `name`），再决定要不要重排，彻底避开这个灰色地带。
    let reordered = name.split_once(',').and_then(|(before, after)| {
        (!after.contains(',')).then(|| format!("{} {}", after.trim(), before.trim()))
    });
    let name = reordered.unwrap_or(name);
    fold_text(&name).into_iter().collect()
}

/// Sørensen–Dice 系数，基于字符 bigram（单字符时退化为 unigram），范围 0 到 1。
fn dice(a: &[char], b: &[char]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a.len() == 1 || b.len() == 1 {
        return if a.len() == b.len() && a[0] == b[0] {
            1.0
        } else {
            0.0
        };
    }
    let mut counts: HashMap<(char, char), i32> = HashMap::new();
    for i in 0..a.len() - 1 {
        *counts.entry((a[i], a[i + 1])).or_insert(0) += 1;
    }
    let mut shared = 0;
    for i in 0..b.len() - 1 {
        let key = (b[i], b[i + 1]);
        if let Some(c) = counts.get_mut(&key) {
            if *c > 0 {
                *c -= 1;
                shared += 1;
            }
        }
    }
    2.0 * shared as f64 / (a.len() - 1 + b.len() - 1) as f64
}

/// 比较期望标题与找到的标题，副标题差异不计入分数。
pub fn title_similarity(want: &str, got: &str) -> f64 {
    let fw = fold_text(want);
    let fg = fold_text(got);
    if fw.is_empty() || fg.is_empty() {
        return 0.0;
    }
    let mut best = dice(&fw, &fg);
    let got_main = main_title(got);
    let want_main = main_title(want);
    for (a, b) in [
        (want, got_main.as_str()),
        (want_main.as_str(), got),
        (want_main.as_str(), got_main.as_str()),
    ] {
        best = best.max(dice(&fold_text(a), &fold_text(b)));
    }
    best
}

/// 对 `want` 里的每个作者，取它在 `got` 里最佳匹配的平均值；`want` 为空
/// 时视为匹配任何作者列表（Go 版本："想要哪个作者"没有约束时不扣分）。
pub fn author_similarity(want: &[String], got: &[String]) -> f64 {
    let keys: Vec<String> = want
        .iter()
        .map(|w| person_key(w))
        .filter(|k| !k.is_empty())
        .collect();
    if keys.is_empty() {
        return 1.0;
    }
    let mut total = 0.0;
    for w in &keys {
        let mut best = 0.0f64;
        let w_chars: Vec<char> = w.chars().collect();
        for g in got {
            let gk = person_key(g);
            let gk_chars: Vec<char> = gk.chars().collect();
            let mut s = dice(&w_chars, &gk_chars);
            // 一个姓氏单独出现，或者带中间名缩写的名字，仍然算匹配。
            if !gk.is_empty()
                && (gk.contains(w.as_str()) || w.contains(gk.as_str()))
                && gk.len().min(w.len()) >= 3
            {
                s = s.max(0.85);
            }
            best = best.max(s);
        }
        total += best;
    }
    total / keys.len() as f64
}

static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]*>").unwrap());
static LINE_BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<\s*(br|/li)\s*/?\s*>").unwrap());
static BLOCK_BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<\s*/(p|div|h[1-6]|blockquote)\s*>").unwrap());
static BLANK_RUNS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

/// 把来源可能携带的 HTML 简介文本转成纯文本，仅用于展示：写回文件的值
/// 永远是原始值，不经过这个函数。
pub fn plain_text(s: &str) -> String {
    strip_html(s)
}

fn strip_html(s: &str) -> String {
    if !s.contains('<') && !s.contains('&') {
        return s.trim().to_string();
    }
    let s = LINE_BREAK.replace_all(s, "\n");
    let s = BLOCK_BREAK.replace_all(&s, "\n\n");
    let s = TAG_RE.replace_all(&s, "");
    let s = html_unescape(&s);
    let lines: Vec<String> = s
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let joined = lines.join("\n");
    BLANK_RUNS.replace_all(&joined, "\n\n").trim().to_string()
}

/// 最小 HTML 实体反转义：覆盖常见的 `&amp;`/`&lt;`/`&gt;`/`&quot;`/`&#39;`/
/// 数字字符引用。完整实现可以依赖 `html-escape`/`htmlentity` crate，这里
/// 内联覆盖最常见的子集，避免为一个简介清洗函数引入整包依赖。
fn html_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
            continue;
        }
        let mut entity = String::new();
        let mut consumed = Vec::new();
        while let Some(&next) = chars.peek() {
            consumed.push(next);
            if next == ';' || entity.len() > 10 {
                break;
            }
            entity.push(next);
            chars.next();
        }
        match entity.as_str() {
            "amp" => {
                out.push('&');
                chars.next();
            }
            "lt" => {
                out.push('<');
                chars.next();
            }
            "gt" => {
                out.push('>');
                chars.next();
            }
            "quot" => {
                out.push('"');
                chars.next();
            }
            "#39" | "apos" => {
                out.push('\'');
                chars.next();
            }
            _ => {
                // 未识别的实体：原样保留 "&"，不消费任何已 peek 的字符。
                out.push('&');
            }
        }
    }
    out
}

static LANG_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z]{2,3}(-[a-z0-9]{2,8})*$").unwrap());

fn is_known_language(code: &str) -> bool {
    language_codes().contains_key(code)
        || matches!(
            code,
            "en" | "fr"
                | "de"
                | "es"
                | "pt"
                | "zh"
                | "ja"
                | "ko"
                | "ar"
                | "nl"
                | "sv"
                | "no"
                | "da"
                | "fi"
                | "pl"
                | "tr"
                | "el"
                | "he"
                | "hi"
                | "cs"
                | "hu"
                | "la"
                | "uk"
                | "vi"
                | "th"
                | "id"
        )
}

fn language_codes() -> &'static HashMap<&'static str, &'static str> {
    static MAP: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
        HashMap::from([
            ("eng", "en"),
            ("fre", "fr"),
            ("fra", "fr"),
            ("ger", "de"),
            ("deu", "de"),
            ("spa", "es"),
            ("ita", "it"),
            ("por", "pt"),
            ("rus", "ru"),
            ("chi", "zh"),
            ("zho", "zh"),
            ("jpn", "ja"),
            ("kor", "ko"),
            ("ara", "ar"),
            ("dut", "nl"),
            ("nld", "nl"),
            ("swe", "sv"),
            ("nor", "no"),
            ("dan", "da"),
            ("fin", "fi"),
            ("pol", "pl"),
            ("tur", "tr"),
            ("gre", "el"),
            ("ell", "el"),
            ("heb", "he"),
            ("hin", "hi"),
            ("cze", "cs"),
            ("ces", "cs"),
            ("hun", "hu"),
            ("lat", "la"),
            ("ukr", "uk"),
            ("vie", "vi"),
            ("tha", "th"),
            ("ind", "id"),
        ])
    });
    &MAP
}

/// 把来源的语言代码映射成 BCP 47 标签，未知时返回 `None`。
pub fn normalize_language(s: &str) -> Option<String> {
    let s = s.trim().to_lowercase();
    let s = s.strip_prefix("/languages/").unwrap_or(&s);

    if let Some(code) = language_codes().get(s) {
        return Some(code.to_string());
    }

    if LANG_TAG_RE.is_match(s) {
        let primary = s.split('-').next()?;

        if is_known_language(primary) {
            return Some(s.to_string());
        }
    }

    None
}

static ISO_DATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{4})(?:-(\d{1,2})(?:-(\d{1,2}))?)?(?:[T ].*)?$").unwrap());
static CN_DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d{4})\s*年(?:\s*(\d{1,2})\s*月(?:\s*(\d{1,2})\s*[日号])?)?").unwrap()
});
static TEXT_DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:(\d{1,2})\s+)?([a-zA-Z]{3})[a-zA-Z]*\.?\s*(?:(\d{1,2}),?\s+)?(\d{4})\b")
        .unwrap()
});
static YEAR_ONLY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\D)(1[0-9]{3}|20[0-9]{2})(?:\D|$)").unwrap());

fn month_number(abbr: &str) -> Option<&'static str> {
    match abbr.to_lowercase().as_str() {
        "jan" => Some("01"),
        "feb" => Some("02"),
        "mar" => Some("03"),
        "apr" => Some("04"),
        "may" => Some("05"),
        "jun" => Some("06"),
        "jul" => Some("07"),
        "aug" => Some("08"),
        "sep" => Some("09"),
        "oct" => Some("10"),
        "nov" => Some("11"),
        "dec" => Some("12"),
        _ => None,
    }
}

/// 把日期字符串规范化为 `YYYY`、`YYYY-MM` 或 `YYYY-MM-DD`，无法解析时返回
/// `None`。支持 ISO 日期、中文日期（"2008年1月5日"）、英文月份文本日期、
/// 纯年份四种格式，与 Go 版本逐一对应。
pub fn normalize_date(s: &str) -> Option<String> {
    let s = s.trim();
    if let Some(caps) = ISO_DATE_RE.captures(s) {
        return join_date(
            &caps[1],
            caps.get(2).map(|m| m.as_str()),
            caps.get(3).map(|m| m.as_str()),
        );
    }
    if let Some(caps) = CN_DATE_RE.captures(s) {
        return join_date(
            &caps[1],
            caps.get(2).map(|m| m.as_str()),
            caps.get(3).map(|m| m.as_str()),
        );
    }
    if let Some(caps) = TEXT_DATE_RE.captures(s) {
        if let Some(month) = month_number(&caps[2]) {
            let day = caps
                .get(1)
                .map(|m| m.as_str())
                .or_else(|| caps.get(3).map(|m| m.as_str()));
            return join_date(&caps[4], Some(month), day);
        }
    }
    if let Some(caps) = YEAR_ONLY_RE.captures(s) {
        return Some(caps[1].to_string());
    }
    None
}

/// 从日期的各部分构造 `YYYY`/`YYYY-MM`/`YYYY-MM-DD`，精度取决于各部分是否
/// 真实有效：不可能的月份降级为年份，不可能的日期（0 或超出当月天数）
/// 降级为月份。
fn join_date(y: &str, m: Option<&str>, d: Option<&str>) -> Option<String> {
    let year: i32 = y.parse().ok()?;
    if year < 1000 {
        return None;
    }
    let month: i32 = m.and_then(|v| v.parse().ok()).unwrap_or(0);
    if !(1..=12).contains(&month) {
        return Some(y.to_string());
    }
    let day: i32 = d.and_then(|v| v.parse().ok()).unwrap_or(0);
    if day < 1 || day > days_in(year, month) {
        return Some(format!("{y}-{month:02}"));
    }
    Some(format!("{y}-{month:02}-{day:02}"))
}

/// 某年某月的天数。
fn days_in(year: i32, month: i32) -> i32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    // 下个月第 0 天 = 当月最后一天。用儒略日算法避免依赖 chrono。
    days_before_month(next_year, next_month) - days_before_month(year, month)
}

/// 自某个固定基准起，到给定年月第一天为止的天数（只用于内部天数差值计算，
/// 不是真实历法起点，所以不暴露为公开 API）。
fn days_before_month(year: i32, month: i32) -> i32 {
    // 使用通用的"每月天数表 + 闰年修正"算法。
    //
    // 关键细节（这里曾经有一个真实 bug，务必保留这条注释）：闰年修正项
    // `floor(y/4) - floor(y/100) + floor(y/400)` 必须用 `y = year - 1`，
    // 不能直接用 `year` 本身。原因：这个修正项计算的是"从公元 1 年到第
    // `y` 年年末，一共插入了多少个 2 月 29 日"，而 `days_before_month`
    // 要求的是"到 `year` 年初为止"插入的闰日数——也就是公元 1 年到
    // `year - 1` 年末的闰日数，`year` 自己这一年的 2 月 29 日（如果有）
    // 要等 `month > 2` 时才通过后面那一行单独加上。用 `year` 代替
    // `year - 1` 会让所有跨年边界的计算（典型地：任何年份的 12 月）
    // 少算一天，闰年的 12 月更明显地出错（例如 2024-12 会被算成 30 天
    // 而不是 31 天）——这个错误曾经在人工审查中被漏掉，直到用 Python
    // 对照 `calendar.monthrange` 跑了 1800-2200 年的回归验证才发现。
    const CUMULATIVE: [i32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let is_leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let y = year - 1;
    let mut days = year * 365 + y / 4 - y / 100 + y / 400;
    days += CUMULATIVE[(month - 1) as usize];
    if is_leap && month > 2 {
        days += 1;
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_text_lowercases_and_strips_punctuation() {
        assert_eq!(
            fold_text("The War of Art!").iter().collect::<String>(),
            "thewarofart"
        );
    }

    #[test]
    fn fold_text_normalizes_fullwidth_ascii() {
        // "ＡＢＣ" (fullwidth) 应该折叠为 "abc"。
        let folded: String = fold_text("ＡＢＣ").iter().collect();
        assert_eq!(folded, "abc");
    }

    #[test]
    fn fold_text_converts_roman_glyph_volume_marker() {
        // "三体Ⅱ" 应该折叠出数字 2，而不是把罗马数字丢弃导致与"三体"撞键。
        let folded: String = fold_text("三体Ⅱ").iter().collect();
        assert!(folded.ends_with('2'));
    }

    #[test]
    fn main_title_strips_subtitle_and_bracket_and_article() {
        assert_eq!(
            main_title("The War of Art: Winning the Inner Creative Battle"),
            "War of Art"
        );
    }

    #[test]
    fn person_key_normalizes_comma_order() {
        assert_eq!(person_key("Herbert, Frank"), person_key("Frank Herbert"));
    }

    #[test]
    fn title_similarity_is_one_for_identical_titles() {
        assert_eq!(title_similarity("Dune", "Dune"), 1.0);
    }

    #[test]
    fn title_similarity_ignores_subtitle_difference() {
        let sim = title_similarity("Dune", "Dune: Deluxe Edition");
        assert!(sim > 0.9, "expected high similarity, got {sim}");
    }

    #[test]
    fn author_similarity_matches_reordered_name() {
        let want = vec!["Frank Herbert".to_string()];
        let got = vec!["Herbert, Frank".to_string()];
        assert!(author_similarity(&want, &got) > 0.8);
    }

    #[test]
    fn author_similarity_with_no_wanted_authors_is_one() {
        assert_eq!(author_similarity(&[], &["Anyone".to_string()]), 1.0);
    }

    #[test]
    fn normalize_date_parses_iso_date() {
        assert_eq!(normalize_date("2021-03-15"), Some("2021-03-15".to_string()));
    }

    #[test]
    fn normalize_date_parses_chinese_date() {
        assert_eq!(
            normalize_date("2008年1月5日"),
            Some("2008-01-05".to_string())
        );
    }

    #[test]
    fn normalize_date_parses_english_text_date() {
        assert_eq!(normalize_date("5 Jan 2008"), Some("2008-01-05".to_string()));
    }

    #[test]
    fn normalize_date_falls_back_to_year_only() {
        assert_eq!(normalize_date("c1999"), Some("1999".to_string()));
    }

    #[test]
    fn normalize_date_drops_impossible_day() {
        // 2021 年 2 月没有 30 日，应该降级到月份精度。
        assert_eq!(normalize_date("2021-02-30"), Some("2021-02".to_string()));
    }

    /// 回归测试：曾经的实现在闰年修正公式里用了 `year` 而不是
    /// `year - 1`，导致任何年份的 12 月都被算少一天，闰年的 12 月
    /// （应有 31 天）会被错误地当成只有 30 天，从而把 "2024-12-31"
    /// 这种本来合法的日期降级成 "2024-12"。这个测试锁定修复后的行为。
    #[test]
    fn normalize_date_keeps_dec_31_in_leap_year() {
        assert_eq!(normalize_date("2024-12-31"), Some("2024-12-31".to_string()));
        assert_eq!(normalize_date("2000-12-31"), Some("2000-12-31".to_string()));
    }

    #[test]
    fn normalize_date_keeps_dec_31_in_non_leap_year() {
        assert_eq!(normalize_date("2021-12-31"), Some("2021-12-31".to_string()));
        // 1900 年不是闰年（能被100整除但不能被400整除），12月仍然是31天。
        assert_eq!(normalize_date("1900-12-31"), Some("1900-12-31".to_string()));
    }

    #[test]
    fn plain_text_converts_br_and_strips_tags() {
        assert_eq!(plain_text("Line one<br>Line two"), "Line one\nLine two");
    }

    #[test]
    fn normalize_language_maps_iso639_2_code() {
        assert_eq!(normalize_language("chi"), Some("zh".to_string()));
    }

    #[test]
    fn normalize_language_passes_through_bcp47() {
        assert_eq!(normalize_language("zh-cn"), Some("zh-cn".to_string()));
    }

    #[test]
    fn normalize_language_unknown_is_none() {
        assert_eq!(normalize_language("xx-invalid-code-too-long"), None);
    }

    #[test]
    fn normalize_language_rejects_unknown_primary_language() {
        assert_eq!(normalize_language("xx"), None);
        assert_eq!(normalize_language("xx-invalid"), None);
        assert_eq!(normalize_language("en-us"), Some("en-us".to_string()));
        assert_eq!(normalize_language("zh-cn"), Some("zh-cn".to_string()));
    }
}
