//! 终端显示宽度相关的文本工具。
//!
//! 书名、作者里常有 CJK 全角字符（每个占 2 列），按字节或 `char` 数截断会让列对不齐，
//! 甚至把字符劈成两半——所以所有截断/填充/换行都按显示宽度算（对应 Go 版本用的 `ansi.Truncate`/`ansi.Wrap`）。

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// 字符串的终端显示宽度。
pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

fn char_width(c: char) -> usize {
    UnicodeWidthChar::width(c).unwrap_or(0)
}

/// 折叠所有空白（含换行、制表符）为单个空格，并去掉首尾空白。
/// 对应 Go 的 `bookCell`：EAPI 的书名/简介里常带换行，会把表格行撑坏。
pub fn clean(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 截断到 `max` 列；被截断时末尾补 `…`（占 1 列）。永远不会劈开一个宽字符。
pub fn truncate(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = char_width(c);
        if used + w > max - 1 {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// 右侧补空格到 `w` 列（已超出则原样返回）。
pub fn pad(s: &str, w: usize) -> String {
    let current = width(s);
    if current >= w {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(w - current))
    }
}

/// 先截断再补齐：恰好 `w` 列（`w > 0` 时）。
pub fn fit(s: &str, w: usize) -> String {
    pad(&truncate(s, w), w)
}

/// 按列宽硬切分（不看空格），用于路径、域名这类没有自然断点的文本。
pub fn hard_wrap(s: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = char_width(c);
        if used + cw > w && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        line.push(c);
        used += cw;
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// 按词换行；比一行还长的词（或没有空格的 CJK 文本）退化为硬切分。
pub fn wrap(s: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in s.split_whitespace() {
        if width(word) > w {
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            let mut chunks = hard_wrap(word, w);
            if let Some(last) = chunks.pop() {
                lines.extend(chunks);
                line = last;
            }
            continue;
        }
        let needed = if line.is_empty() { 0 } else { 1 } + width(word);
        if width(&line) + needed > w {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// 把文本里的 URL 换成 `[URL hidden]`。下载直链带签名，请求错误里的 URL 可能带查询串，
/// 都不应出现在终端里（对应 Go 版本的 `safeText`）。
pub fn redact_urls(text: &str) -> String {
    text.split_whitespace()
        .map(|word| {
            if word.contains("://") {
                // 保留词尾的标点（如句号、右括号），让句子仍然通顺。
                let tail: String = word
                    .chars()
                    .rev()
                    .take_while(|c| matches!(c, '.' | ',' | ';' | ':' | ')' | ']' | '"' | '\''))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                format!("[URL hidden]{tail}")
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 字节数的可读形式（1024 进制）。
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_counts_display_columns_not_chars() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello world", 8), "hello w…");
        // 每个汉字 2 列：5 列放得下 2 个汉字 + 省略号。
        assert_eq!(truncate("你好世界", 5), "你好…");
        assert_eq!(width(&truncate("你好世界", 5)), 5);
        assert_eq!(truncate("abc", 0), "");
        assert_eq!(truncate("abc", 1), "…");
    }

    #[test]
    fn truncate_never_splits_a_wide_char() {
        for max in 0..12 {
            let t = truncate("a你b好c世d界", max);
            assert!(width(&t) <= max, "max={max} got {t:?} ({} cols)", width(&t));
        }
    }

    #[test]
    fn fit_pads_to_exact_width() {
        assert_eq!(width(&fit("你好", 8)), 8);
        assert_eq!(width(&fit("a very long title indeed", 8)), 8);
        assert_eq!(fit("ab", 4), "ab  ");
    }

    #[test]
    fn clean_collapses_all_whitespace() {
        assert_eq!(clean("  Dune\n\tMessiah  "), "Dune Messiah");
        assert_eq!(clean(""), "");
    }

    #[test]
    fn wrap_breaks_on_words_and_respects_width() {
        let lines = wrap("the quick brown fox jumps", 10);
        assert_eq!(lines, vec!["the quick", "brown fox", "jumps"]);
        assert!(lines.iter().all(|l| width(l) <= 10));
    }

    #[test]
    fn wrap_hard_splits_overlong_words_and_cjk() {
        let lines = wrap("abcdefghij", 4);
        assert_eq!(lines, vec!["abcd", "efgh", "ij"]);
        let cjk = wrap("你好世界你好世界", 6);
        assert!(cjk.iter().all(|l| width(l) <= 6), "{cjk:?}");
        assert_eq!(cjk.concat(), "你好世界你好世界");
    }

    #[test]
    fn wrap_handles_empty_input() {
        assert!(wrap("   ", 10).is_empty());
        assert!(hard_wrap("", 10).is_empty());
    }

    #[test]
    fn redact_urls_hides_signed_links_but_keeps_punctuation() {
        let s =
            redact_urls("Get \"https://x.example/dl?sig=abc\" failed (see https://y.example/p).");
        assert!(!s.contains("example"), "{s}");
        assert!(s.contains("[URL hidden]"));
        assert!(s.ends_with("."), "{s}");
        assert_eq!(redact_urls("no links here"), "no links here");
    }

    #[test]
    fn human_bytes_scales_units() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.0 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
    }
}
