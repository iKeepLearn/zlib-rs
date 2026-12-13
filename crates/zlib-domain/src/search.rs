//! 搜索：检索条件（语言、格式、排序、年份范围）与搜索结果。
//! 对应 Go 版本 `internal/zlib/constants.go` 与 `model.go` 里的 `SearchResult`。
//!
//! 注：`as_query_str` 同时是"EAPI 查询参数的取值"和"命令行/配置里的稳定名字"。
//! 它本质上属于线上格式，后续批次会把它迁到适配器里；这一批刻意不动，避免扩大改动面。

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::book::Book;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchResult {
    pub books: Vec<Book>,
    pub page: u32,
    pub total_pages: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Extension {
    Txt,
    Pdf,
    Fb2,
    Epub,
    Lit,
    Mobi,
    Rtf,
    Djv,
    Djvu,
    Azw,
    Azw3,
}

impl Extension {
    pub const ALL: [Extension; 11] = [
        Extension::Txt,
        Extension::Pdf,
        Extension::Fb2,
        Extension::Epub,
        Extension::Lit,
        Extension::Mobi,
        Extension::Rtf,
        Extension::Djv,
        Extension::Djvu,
        Extension::Azw,
        Extension::Azw3,
    ];

    /// 解析用户输入的格式：不区分大小写，允许前导点（`.epub`）。
    pub fn parse(raw: &str) -> Option<Extension> {
        let wanted = raw.trim().trim_start_matches('.').to_ascii_lowercase();
        Self::ALL.into_iter().find(|e| e.as_query_str() == wanted)
    }

    /// EAPI 的 `extensions[]` 查询参数期望小写字符串。
    pub fn as_query_str(&self) -> &'static str {
        match self {
            Extension::Txt => "txt",
            Extension::Pdf => "pdf",
            Extension::Fb2 => "fb2",
            Extension::Epub => "epub",
            Extension::Lit => "lit",
            Extension::Mobi => "mobi",
            Extension::Rtf => "rtf",
            Extension::Djv => "djv",
            Extension::Djvu => "djvu",
            Extension::Azw => "azw",
            Extension::Azw3 => "azw3",
        }
    }
}

impl fmt::Display for Extension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_query_str().to_uppercase())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OrderOption {
    Popular,
    Newest,
    Recent,
    BestMatch,
    Date,
    TitleAZ,
    TitleZA,
    Year,
    FileSizeDesc,
    FileSizeAsc,
}

impl OrderOption {
    pub const ALL: [OrderOption; 10] = [
        OrderOption::BestMatch,
        OrderOption::Popular,
        OrderOption::Newest,
        OrderOption::Recent,
        OrderOption::Date,
        OrderOption::Year,
        OrderOption::TitleAZ,
        OrderOption::TitleZA,
        OrderOption::FileSizeDesc,
        OrderOption::FileSizeAsc,
    ];

    /// 解析用户输入的排序：接受 API 取值（`bestmatch`、`titleA`、`filesizeA`…，不区分大小写，
    /// 各取值转小写后互不相同，所以不会有歧义），以及 `newest` / `recent` 两个好记的别名。
    pub fn parse(raw: &str) -> Option<OrderOption> {
        let wanted = raw.trim().to_ascii_lowercase();
        match wanted.as_str() {
            "newest" => return Some(OrderOption::Newest),
            "recent" => return Some(OrderOption::Recent),
            _ => {}
        }
        Self::ALL
            .into_iter()
            .find(|o| o.as_query_str().to_ascii_lowercase() == wanted)
    }

    pub fn as_query_str(&self) -> &'static str {
        match self {
            OrderOption::Popular => "popular",
            OrderOption::Newest => "date_created",
            OrderOption::Recent => "date_updated",
            OrderOption::BestMatch => "bestmatch",
            OrderOption::Date => "date",
            OrderOption::TitleAZ => "titleA",
            OrderOption::TitleZA => "title",
            OrderOption::Year => "year",
            OrderOption::FileSizeDesc => "filesize",
            OrderOption::FileSizeAsc => "filesizeA",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Language {
    English,
    Chinese,
    Russian,
    French,
    German,
    Spanish,
    Japanese,
    Korean,
    Italian,
    Portuguese,
    Arabic,
    Dutch,
    Polish,
    Turkish,
    Hindi,
}

impl Language {
    pub const ALL: [Language; 15] = [
        Language::English,
        Language::Chinese,
        Language::Russian,
        Language::French,
        Language::German,
        Language::Spanish,
        Language::Japanese,
        Language::Korean,
        Language::Italian,
        Language::Portuguese,
        Language::Arabic,
        Language::Dutch,
        Language::Polish,
        Language::Turkish,
        Language::Hindi,
    ];

    /// 解析用户输入的语言名：不区分大小写（`English`、`chinese`）。
    pub fn parse(raw: &str) -> Option<Language> {
        let wanted = raw.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|l| l.as_query_str() == wanted)
    }

    pub fn as_query_str(&self) -> &'static str {
        match self {
            Language::English => "english",
            Language::Chinese => "chinese",
            Language::Russian => "russian",
            Language::French => "french",
            Language::German => "german",
            Language::Spanish => "spanish",
            Language::Japanese => "japanese",
            Language::Korean => "korean",
            Language::Italian => "italian",
            Language::Portuguese => "portuguese",
            Language::Arabic => "arabic",
            Language::Dutch => "dutch",
            Language::Polish => "polish",
            Language::Turkish => "turkish",
            Language::Hindi => "hindi",
        }
    }
}

/// 搜索参数，对应 Go 版本的 `SearchOptions`。
#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub exact: bool,
    pub from_year: Option<u32>,
    pub to_year: Option<u32>,
    pub languages: Vec<Language>,
    pub extensions: Vec<Extension>,
    pub order: Option<OrderOption>,
}

impl SearchOptions {
    /// 年份的有效范围（与 Go 版一致）：四位数年份。
    pub const MIN_YEAR: u32 = 1000;
    pub const MAX_YEAR: u32 = 9999;

    /// 校验年份范围：每个年份都在 1000–9999 之间，且起始年份不晚于结束年份。
    /// 命令行和 TUI 共用这条规则，避免两个前端对“什么年份合法”各说各话。
    pub fn validate(&self) -> Result<(), String> {
        let in_range = |y: u32| (Self::MIN_YEAR..=Self::MAX_YEAR).contains(&y);
        let years_ok = self.from_year.is_none_or(in_range) && self.to_year.is_none_or(in_range);
        let ordered = match (self.from_year, self.to_year) {
            (Some(from), Some(to)) => from <= to,
            _ => true,
        };
        if years_ok && ordered {
            Ok(())
        } else {
            Err(format!(
                "invalid year range: years must be between {} and {}, with the earliest year first",
                Self::MIN_YEAR,
                Self::MAX_YEAR
            ))
        }
    }

    /// 没有任何筛选条件：不应该向服务端发送任何筛选参数。
    pub fn is_empty(&self) -> bool {
        !self.exact
            && self.from_year.is_none()
            && self.to_year.is_none()
            && self.languages.is_empty()
            && self.extensions.is_empty()
            && self.order.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_parse_case_insensitively_and_ignore_a_leading_dot() {
        assert_eq!(Extension::parse("epub"), Some(Extension::Epub));
        assert_eq!(Extension::parse(".EPUB"), Some(Extension::Epub));
        assert_eq!(Extension::parse(" Pdf "), Some(Extension::Pdf));
        assert_eq!(Extension::parse("exe"), None);
        assert_eq!(Extension::parse(""), None);
    }

    #[test]
    fn every_extension_language_and_order_round_trips_through_parse() {
        for e in Extension::ALL {
            assert_eq!(Extension::parse(e.as_query_str()), Some(e));
        }
        for l in Language::ALL {
            assert_eq!(Language::parse(l.as_query_str()), Some(l));
            assert_eq!(Language::parse(&l.as_query_str().to_uppercase()), Some(l));
        }
        for o in OrderOption::ALL {
            assert_eq!(OrderOption::parse(o.as_query_str()), Some(o), "{o:?}");
        }
    }

    #[test]
    fn order_parsing_keeps_the_two_title_orders_distinct() {
        // `title` 与 `titleA` 只差一个字母，`filesize` 与 `filesizeA` 同理：不能互相吞掉。
        assert_eq!(OrderOption::parse("title"), Some(OrderOption::TitleZA));
        assert_eq!(OrderOption::parse("titleA"), Some(OrderOption::TitleAZ));
        assert_eq!(OrderOption::parse("TITLEA"), Some(OrderOption::TitleAZ));
        assert_eq!(
            OrderOption::parse("filesize"),
            Some(OrderOption::FileSizeDesc)
        );
        assert_eq!(
            OrderOption::parse("filesizeA"),
            Some(OrderOption::FileSizeAsc)
        );
    }

    #[test]
    fn order_aliases_and_unknown_values() {
        assert_eq!(OrderOption::parse("newest"), Some(OrderOption::Newest));
        assert_eq!(OrderOption::parse("recent"), Some(OrderOption::Recent));
        assert_eq!(OrderOption::parse("bogus"), None);
        assert_eq!(OrderOption::parse(""), None);
    }

    #[test]
    fn languages_reject_unknown_names() {
        assert_eq!(Language::parse("Klingon"), None);
    }

    #[test]
    fn year_range_follows_the_go_rules() {
        let opts = |from, to| SearchOptions {
            from_year: from,
            to_year: to,
            ..Default::default()
        };
        assert!(opts(None, None).validate().is_ok());
        assert!(opts(Some(1000), Some(9999)).validate().is_ok());
        assert!(opts(Some(2000), None).validate().is_ok());
        assert!(
            opts(Some(2000), Some(2000)).validate().is_ok(),
            "起止相同是合法的"
        );
        for bad in [
            opts(Some(999), None),
            opts(None, Some(10000)),
            opts(Some(0), None),
            opts(Some(2010), Some(2000)),
        ] {
            let err = bad.validate().unwrap_err();
            assert!(
                err.contains("1000") && err.contains("9999") && err.contains("earliest year first"),
                "{err}"
            );
        }
    }

    #[test]
    fn empty_options_are_detected_so_no_filter_params_are_sent() {
        assert!(SearchOptions::default().is_empty());
        assert!(
            !SearchOptions {
                exact: true,
                ..Default::default()
            }
            .is_empty()
        );
        assert!(
            !SearchOptions {
                languages: vec![Language::French],
                ..Default::default()
            }
            .is_empty()
        );
        assert!(
            !SearchOptions {
                order: Some(OrderOption::Year),
                ..Default::default()
            }
            .is_empty()
        );
    }
}
