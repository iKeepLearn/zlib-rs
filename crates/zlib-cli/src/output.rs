//! 命令行输出：表格、资料、域名列表的文本渲染，以及 `--json` 的结构。
//!
//! 全部是纯函数（输入数据 → 字符串/JSON 值），所以格式可以用单元测试固定下来，
//! 而不用启动进程再去解析终端输出。
//!
//! JSON 结构与 Go 版本保持一致，已有的脚本/Agent 可以原样使用：
//! 书单是书的数组、搜索是 `{books, page, total_pages}`，**书的 `id` 一律输出 `id:hash`**
//! （`zlib download` 要的就是这个形式）。

use serde_json::{Value, json};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use zlib_core::{
    Book, DomainCheck, DownloadHistoryItem, DownloadHistoryResult, SearchResult, UserProfile,
};

const TITLE_WIDTH: usize = 40;
const AUTHORS_WIDTH: usize = 20;

/// 折叠空白：EAPI 的书名/作者里常带换行，会把表格行撑坏。
fn clean(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 按显示宽度截断（CJK 字符占 2 列），被截断时末尾加 `…`。
fn truncate(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

fn pad(s: &str, width: usize) -> String {
    format!("{s}{}", " ".repeat(width.saturating_sub(s.width())))
}

/// 左对齐的纯文本表格：表头 + 数据行，列之间两个空格，行尾空白去掉。
/// 不画边框——输出常被 `grep`/`awk`/管道处理，边框字符只会碍事。
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.width()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.width());
        }
    }
    let line = |cells: Vec<&str>| -> String {
        cells
            .iter()
            .enumerate()
            .map(|(i, c)| pad(c, widths[i]))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
    };
    let mut out = vec![line(headers.to_vec())];
    out.extend(
        rows.iter()
            .map(|r| line(r.iter().map(String::as_str).collect())),
    );
    out.join("\n")
}

fn dash_if_empty(s: &str) -> String {
    let s = clean(s);
    if s.is_empty() { "-".to_string() } else { s }
}

pub fn books_table(books: &[Book], full_title: bool) -> String {
    let rows: Vec<Vec<String>> = books
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let title = clean(&b.name);
            let year = clean(&b.year);
            vec![
                (i + 1).to_string(),
                dash_if_empty(&b.composite_id()),
                if full_title {
                    title
                } else {
                    truncate(&title, TITLE_WIDTH)
                },
                truncate(&clean(&b.authors.join(", ")), AUTHORS_WIDTH),
                if year.is_empty() || year == "0" {
                    "-".to_string()
                } else {
                    year
                },
                dash_if_empty(&b.extension.to_uppercase()),
                dash_if_empty(&b.size),
                dash_if_empty(&b.rating),
            ]
        })
        .collect();
    table(
        &[
            "#", "ID", "Title", "Authors", "Year", "Format", "Size", "Rating",
        ],
        &rows,
    )
}

pub fn history_table(items: &[DownloadHistoryItem], full_title: bool) -> String {
    let rows: Vec<Vec<String>> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let id = if it.id.is_empty() || it.hash.is_empty() {
                it.id.clone()
            } else {
                format!("{}:{}", it.id, it.hash)
            };
            let title = clean(&it.name);
            vec![
                (i + 1).to_string(),
                dash_if_empty(&id),
                if full_title {
                    title
                } else {
                    truncate(&title, TITLE_WIDTH)
                },
                truncate(&clean(&it.authors.join(", ")), AUTHORS_WIDTH),
                dash_if_empty(&it.extension.to_uppercase()),
                dash_if_empty(&it.size),
                dash_if_empty(&it.date),
            ]
        })
        .collect();
    table(
        &["#", "ID", "Title", "Authors", "Format", "Size", "Date"],
        &rows,
    )
}

/// 对齐的 “标签  值” 列表。
pub fn aligned(pairs: &[(&str, String)]) -> String {
    let width = pairs.iter().map(|(k, _)| k.width()).max().unwrap_or(0);
    pairs
        .iter()
        .map(|(k, v)| format!("{}  {v}", pad(k, width)))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn profile_text(p: &UserProfile) -> String {
    let yes_no =
        |v: Option<bool>, yes: &str, no: &str| v.map(|b| if b { yes } else { no }.to_string());
    let mut pairs: Vec<(&str, String)> = Vec::new();
    let mut add = |label: &'static str, value: Option<String>| {
        if let Some(v) = value.map(|v| clean(&v)).filter(|v| !v.is_empty()) {
            pairs.push((label, v));
        }
    };
    add("Name", Some(p.name.clone()));
    add("Email", Some(p.email.clone()));
    add("Kindle email", Some(p.kindle_email.clone()));
    add("Plan", yes_no(p.premium, "Premium", "Standard"));
    add("Email confirmed", yes_no(p.confirmed, "Yes", "No"));
    add("Donation", yes_no(p.donations_active, "Active", "Inactive"));
    add("Donation expires", Some(p.donations_expire.clone()));
    // quota_known 为 false 时 0/0 不代表“已用完”，而是“服务端没告诉我们”。
    let downloads = if p.quota_known {
        let l = &p.download_limit;
        format!(
            "{} / {} used ({} left)",
            l.daily_amount, l.daily_allowed, l.daily_remaining
        )
    } else {
        "unavailable".to_string()
    };
    add("Downloads today", Some(downloads));
    add("Personal domains", Some(p.personal_domains.join(", ")));
    aligned(&pairs)
}

/// doctor 的文本输出：只列出可用域名，`*` 标出当前域名。
pub fn doctor_text(available: &[DomainCheck], current: &str) -> String {
    let mut lines = vec!["Available domains".to_string()];
    for check in available {
        let mark = if check.domain == current { "*" } else { " " };
        lines.push(format!("{mark} {}", check.domain));
    }
    lines.join("\n")
}

/// 一个域名检查结果的简短原因，用在“没有可用域名”的报错里。
pub fn check_reason(check: &DomainCheck) -> String {
    let status = format!("{:?}", check.status);
    let detail = clean(&check.detail);
    if detail.is_empty() {
        status
    } else {
        format!("{status}: {detail}")
    }
}

/// 书的 JSON：`id` 输出成 `id:hash`（与 `zlib download` 接受的形式一致）。
pub fn book_json(book: &Book) -> Value {
    let mut value = serde_json::to_value(book).unwrap_or(Value::Null);
    let composite = book.composite_id();
    if let Some(object) = value.as_object_mut() {
        if !composite.is_empty() {
            object.insert("id".to_string(), Value::String(composite));
        }
    }
    value
}

pub fn books_json(books: &[Book]) -> Value {
    Value::Array(books.iter().map(book_json).collect())
}

pub fn search_json(result: &SearchResult) -> Value {
    json!({ "books": books_json(&result.books), "page": result.page, "total_pages": result.total_pages })
}

pub fn history_json(result: &DownloadHistoryResult) -> Value {
    serde_json::to_value(result).unwrap_or(Value::Null)
}

/// 紧凑的单行 JSON（与 Go 版本的 `json.Encoder` 一致，便于 `jq` 和 Agent 处理）。
pub fn json_line(value: &Value) -> String {
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zlib_core::DownloadLimit;

    fn book(i: u32) -> Book {
        Book {
            id: i.to_string(),
            hash: format!("h{i}"),
            name: format!("Book {i}"),
            authors: vec!["Ann".into(), "Bob".into()],
            year: "2001".into(),
            extension: "epub".into(),
            size: "1.5 MB".into(),
            rating: "4.5".into(),
            ..Default::default()
        }
    }

    #[test]
    fn table_aligns_columns_by_display_width_including_cjk() {
        let out = table(
            &["ID", "Title"],
            &[
                vec!["1".into(), "三体".into()],
                vec!["22".into(), "Dune".into()],
            ],
        );
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3);
        // 第二列在每一行都必须从同一个“显示列”开始（“三体”占 4 列，按字节或字符数对齐会错位）。
        let col = |line: &str, needle: &str| line[..line.find(needle).unwrap()].width();
        let header = col(lines[0], "Title");
        assert_eq!(col(lines[1], "三体"), header, "{out}");
        assert_eq!(col(lines[2], "Dune"), header, "{out}");
    }

    #[test]
    fn table_rows_have_no_trailing_whitespace() {
        let out = table(&["A", "B"], &[vec!["x".into(), "".into()]]);
        assert!(out.lines().all(|l| l == l.trim_end()), "{out:?}");
    }

    #[test]
    fn books_table_shows_composite_id_and_dashes_for_missing_values() {
        let mut b = book(7);
        b.year = "0".into();
        b.rating = String::new();
        let out = books_table(&[b], false);
        let row = out.lines().nth(1).unwrap();
        assert!(
            row.contains("7:h7") && row.contains("EPUB") && row.contains("1.5 MB"),
            "{row}"
        );
        assert!(row.contains("Ann, Bob"));
        // year 为 "0" 和 rating 为空都显示为 “-”。
        assert_eq!(
            row.matches(" - ").count() + row.ends_with(" -") as usize,
            2,
            "{row:?}"
        );
    }

    #[test]
    fn long_titles_are_truncated_unless_full_title_is_requested() {
        let mut b = book(1);
        b.name = "word ".repeat(30);
        let short = books_table(std::slice::from_ref(&b), false);
        assert!(short.contains('…'));
        let full = books_table(&[b.clone()], true);
        assert!(!full.contains('…') && full.contains(clean(&b.name).as_str()));
    }

    #[test]
    fn titles_with_newlines_do_not_break_the_row() {
        let mut b = book(1);
        b.name = "Line one\nLine two\tTabbed".into();
        let out = books_table(&[b], true);
        assert_eq!(
            out.lines().count(),
            2,
            "表头 + 一行数据，书名里的换行必须被折叠: {out:?}"
        );
        assert!(out.contains("Line one Line two Tabbed"));
    }

    #[test]
    fn truncate_never_exceeds_the_width_and_never_splits_wide_chars() {
        for max in 0..12 {
            let t = truncate("一二三四五六七八九十", max);
            assert!(t.width() <= max.max(1), "max={max} got {t:?}");
        }
        assert_eq!(truncate("short", 40), "short");
    }

    #[test]
    fn history_table_has_a_date_column() {
        let item = DownloadHistoryItem {
            id: "5".into(),
            hash: "h".into(),
            name: "N".into(),
            date: "2026-01-02".into(),
            extension: "pdf".into(),
            ..Default::default()
        };
        let out = history_table(&[item], false);
        assert!(out.lines().next().unwrap().ends_with("Date"));
        assert!(out.lines().nth(1).unwrap().contains("5:h") && out.contains("2026-01-02"));
    }

    #[test]
    fn profile_text_shows_quota_and_skips_absent_fields() {
        let p = UserProfile {
            download_limit: DownloadLimit {
                daily_amount: 7,
                daily_allowed: 10,
                daily_remaining: 3,
            },
            name: "Reader".into(),
            email: "me@example.com".into(),
            premium: Some(true),
            quota_known: true,
            ..Default::default()
        };
        let out = profile_text(&p);
        assert!(
            out.contains("Downloads today") && out.contains("7 / 10 used (3 left)"),
            "{out}"
        );
        assert!(out.contains("Premium") && out.contains("Reader"));
        assert!(
            !out.contains("Kindle email") && !out.contains("Donation"),
            "没有的字段不显示: {out}"
        );
    }

    #[test]
    fn unknown_quota_is_never_reported_as_used_up() {
        let out = profile_text(&UserProfile {
            quota_known: false,
            ..Default::default()
        });
        assert!(
            out.contains("unavailable") && !out.contains("0 / 0"),
            "{out}"
        );
    }

    #[test]
    fn doctor_text_marks_the_current_domain() {
        let check = |d: &str| DomainCheck {
            domain: d.into(),
            status: zlib_core::DomainStatus::Healthy,
            http_status: Some(200),
            final_url: d.into(),
            detail: String::new(),
            zlib_eapi: true,
        };
        let out = doctor_text(
            &[check("https://a.example"), check("https://b.example")],
            "https://b.example",
        );
        assert!(
            out.contains("  https://a.example") && out.contains("* https://b.example"),
            "{out}"
        );
    }

    #[test]
    fn book_json_uses_the_composite_id_like_the_go_version() {
        let v = book_json(&book(7));
        assert_eq!(v["id"], "7:h7");
        assert_eq!(v["name"], "Book 7");
        // 没有 hash 时保持原 id，不凭空拼出 “:”。
        let bare = Book {
            id: "9".into(),
            name: "x".into(),
            ..Default::default()
        };
        assert_eq!(book_json(&bare)["id"], "9");
    }

    #[test]
    fn search_json_matches_the_go_shape() {
        let r = SearchResult {
            books: vec![book(1)],
            page: 2,
            total_pages: 5,
        };
        let v = search_json(&r);
        assert_eq!(v["page"], 2);
        assert_eq!(v["total_pages"], 5);
        assert_eq!(v["books"][0]["id"], "1:h1");
    }

    #[test]
    fn an_empty_book_list_is_an_empty_array_not_null() {
        assert_eq!(books_json(&[]).to_string(), "[]");
        assert_eq!(
            search_json(&SearchResult::default())["books"].to_string(),
            "[]"
        );
    }

    #[test]
    fn json_output_is_a_single_line() {
        assert!(
            !json_line(&search_json(&SearchResult {
                books: vec![book(1), book(2)],
                page: 1,
                total_pages: 1
            }))
            .contains('\n')
        );
    }

    #[test]
    fn profile_json_omits_unset_flags_like_go() {
        let v = serde_json::to_value(UserProfile {
            quota_known: true,
            ..Default::default()
        })
        .unwrap();
        for key in [
            "premium",
            "confirmed",
            "donations_active",
            "email",
            "personal_domains",
        ] {
            assert!(v.get(key).is_none(), "{key} 未设置时应省略: {v}");
        }
        assert_eq!(v["quota_known"], true);
        assert!(
            v.get("daily_amount").is_some(),
            "额度字段与 Go 一样平铺在顶层"
        );
    }
}
