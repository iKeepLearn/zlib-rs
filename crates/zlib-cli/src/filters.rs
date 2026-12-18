//! 搜索筛选参数：`--ext`、`--language`、`--from-year`、`--to-year`、`--exact`、`--order`。
//! 对应 Go 版本的 `search_options.go`。
//!
//! 参数解析成领域类型 `SearchOptions` 的过程是纯函数，错误信息会列出所有合法取值——
//! 用户敲错 `--ext epbu` 时应该立刻知道该写什么，而不是得到一个空结果。

use anyhow::{Result, bail};
use clap::Args;
use zlib_domain::{Extension, Language, OrderOption, SearchOptions};

#[derive(Args, Debug, Default, Clone)]
pub struct SearchFilters {
    /// Filter by file format, e.g. epub or pdf (repeatable, or comma-separated).
    #[arg(
        long = "ext",
        visible_alias = "format",
        value_name = "FORMAT",
        value_delimiter = ','
    )]
    pub formats: Vec<String>,
    /// Filter by language, e.g. english or chinese (repeatable, or comma-separated).
    #[arg(long = "language", value_name = "LANGUAGE", value_delimiter = ',')]
    pub languages: Vec<String>,
    /// Earliest publication year (1000-9999).
    #[arg(long)]
    pub from_year: Option<u32>,
    /// Latest publication year (1000-9999).
    #[arg(long)]
    pub to_year: Option<u32>,
    /// Match the query exactly.
    #[arg(long)]
    pub exact: bool,
    /// Sort order: popular, bestmatch, date, titleA, title, year, filesize, filesizeA (also: newest, recent).
    #[arg(long, value_name = "ORDER")]
    pub order: Option<String>,
}

fn valid_values<T>(all: &[T], name: impl Fn(&T) -> &'static str) -> String {
    all.iter().map(name).collect::<Vec<_>>().join(", ")
}

/// 去重但保持用户给出的顺序。
fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

impl SearchFilters {
    /// 解析并校验；没有任何筛选条件时返回 `None`（不向服务端发送筛选参数）。
    pub fn to_options(&self) -> Result<Option<SearchOptions>> {
        let mut opts = SearchOptions {
            exact: self.exact,
            from_year: self.from_year,
            to_year: self.to_year,
            ..Default::default()
        };
        if let Err(message) = opts.validate() {
            bail!(message);
        }
        for raw in self.formats.iter().filter(|r| !r.trim().is_empty()) {
            match Extension::parse(raw) {
                Some(ext) => push_unique(&mut opts.extensions, ext),
                None => bail!(
                    "unknown format {raw:?}; valid formats: {}",
                    valid_values(&Extension::ALL, Extension::as_query_str)
                ),
            }
        }
        for raw in self.languages.iter().filter(|r| !r.trim().is_empty()) {
            match Language::parse(raw) {
                Some(lang) => push_unique(&mut opts.languages, lang),
                None => bail!(
                    "unknown language {raw:?}; valid languages: {}",
                    valid_values(&Language::ALL, Language::as_query_str)
                ),
            }
        }
        if let Some(raw) = self.order.as_deref().filter(|r| !r.trim().is_empty()) {
            match OrderOption::parse(raw) {
                Some(order) => opts.order = Some(order),
                None => bail!(
                    "unknown order {raw:?}; valid orders: {} (also: newest, recent)",
                    valid_values(&OrderOption::ALL, OrderOption::as_query_str)
                ),
            }
        }
        Ok((!opts.is_empty()).then_some(opts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filters() -> SearchFilters {
        SearchFilters::default()
    }

    #[test]
    fn no_filters_means_no_options_so_no_params_are_sent() {
        assert!(filters().to_options().unwrap().is_none());
        // 只有空白字符串也算没有。
        let f = SearchFilters {
            formats: vec!["  ".into()],
            languages: vec!["".into()],
            order: Some(" ".into()),
            ..filters()
        };
        assert!(f.to_options().unwrap().is_none());
    }

    #[test]
    fn formats_and_languages_parse_case_insensitively_and_deduplicate_in_order() {
        let f = SearchFilters {
            formats: vec!["EPUB".into(), ".pdf".into(), "epub".into()],
            languages: vec!["Chinese".into(), "english".into(), "CHINESE".into()],
            ..filters()
        };
        let opts = f.to_options().unwrap().unwrap();
        assert_eq!(opts.extensions, vec![Extension::Epub, Extension::Pdf]);
        assert_eq!(opts.languages, vec![Language::Chinese, Language::English]);
    }

    #[test]
    fn unknown_values_list_every_valid_choice() {
        let err = SearchFilters {
            formats: vec!["epbu".into()],
            ..filters()
        }
        .to_options()
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("\"epbu\"") && err.contains("epub") && err.contains("azw3"),
            "{err}"
        );
        let err = SearchFilters {
            languages: vec!["klingon".into()],
            ..filters()
        }
        .to_options()
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("klingon") && err.contains("chinese") && err.contains("hindi"),
            "{err}"
        );
        let err = SearchFilters {
            order: Some("sideways".into()),
            ..filters()
        }
        .to_options()
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("sideways") && err.contains("bestmatch") && err.contains("newest"),
            "{err}"
        );
    }

    #[test]
    fn order_and_exact_and_years_are_carried_through() {
        let f = SearchFilters {
            order: Some("titleA".into()),
            exact: true,
            from_year: Some(1990),
            to_year: Some(2000),
            ..filters()
        };
        let opts = f.to_options().unwrap().unwrap();
        assert_eq!(opts.order, Some(OrderOption::TitleAZ));
        assert!(opts.exact);
        assert_eq!((opts.from_year, opts.to_year), (Some(1990), Some(2000)));
    }

    #[test]
    fn invalid_year_ranges_are_rejected_with_the_shared_rule() {
        for (from, to) in [
            (Some(999), None),
            (None, Some(10_000)),
            (Some(2010), Some(2000)),
        ] {
            let err = SearchFilters {
                from_year: from,
                to_year: to,
                ..filters()
            }
            .to_options()
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("invalid year range") && err.contains("1000"),
                "{from:?} {to:?}: {err}"
            );
        }
    }

    #[test]
    fn a_single_filter_is_enough_to_produce_options() {
        assert!(
            SearchFilters {
                exact: true,
                ..filters()
            }
            .to_options()
            .unwrap()
            .is_some()
        );
        assert!(
            SearchFilters {
                from_year: Some(2000),
                ..filters()
            }
            .to_options()
            .unwrap()
            .is_some()
        );
    }

    #[test]
    fn clap_accepts_repeated_comma_separated_and_aliased_flags() {
        use clap::Parser;
        #[derive(Parser)]
        struct T {
            #[command(flatten)]
            f: SearchFilters,
        }
        let t = T::parse_from([
            "t",
            "--ext",
            "epub,pdf",
            "--format",
            "mobi",
            "--language",
            "english",
            "--language",
            "chinese,french",
        ]);
        let opts = t.f.to_options().unwrap().unwrap();
        assert_eq!(
            opts.extensions,
            vec![Extension::Epub, Extension::Pdf, Extension::Mobi]
        );
        assert_eq!(
            opts.languages,
            vec![Language::English, Language::Chinese, Language::French]
        );
    }
}
