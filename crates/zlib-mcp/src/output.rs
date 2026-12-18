//! 给 agent 看的输出：精简的结果结构、错误文字的清洗与提示。
//!
//! 对应 Go 版本 `mcp_output.go` 和 `mcp.go` 里的 `formatMCPError`。
//!
//! 两个原则：
//! 1. **省 token**。agent 选书、下载只需要 id、书名、作者、格式、大小这些；封面 URL、
//!    页面 URL、EAPI 下载路径都不返回。
//! 2. **错误文字不能泄漏、也不能带控制字符**。下载错误可能带签名的 CDN 链接或
//!    代理凭据，所以错误里的 URL 一律只保留 origin；控制字符会被剔除，防止
//!    远端返回的内容通过错误信息搞乱终端或日志。

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use zlib_app::{Advice, AppError};
use zlib_domain::{Book, DownloadHistoryItem, DownloadHistoryResult, SearchResult};

/// 选书和下载需要的最小字段集合。
pub fn compact_book(book: &Book) -> Value {
    // 没有 hash 的 id 下载不了，所以优先给 `id:hash`；拼不出来才退回裸 id。
    let id = book.composite_id();
    // Z-Library 对不知道年份的书给 "0"，对 agent 来说是噪音。
    let year = if book.year == "0" {
        ""
    } else {
        book.year.as_str()
    };

    let mut out = json!({ "id": id, "name": book.name });
    put_list(&mut out, "authors", &book.authors);
    put_text(&mut out, "publisher", &book.publisher);
    put_text(&mut out, "year", year);
    put_text(&mut out, "language", &book.language);
    put_text(&mut out, "extension", &book.extension);
    put_text(&mut out, "size", &book.size);
    put_text(&mut out, "rating", &book.rating);
    out
}

/// `get_book` 的输出：在精简字段之上加 ISBN、版本、页数、分类、简介。
pub fn compact_book_details(book: &Book) -> Value {
    let mut out = compact_book(book);
    put_text(&mut out, "isbn", &book.isbn);
    put_text(&mut out, "isbn_10", &book.isbn10);
    put_text(&mut out, "isbn_13", &book.isbn13);
    put_text(&mut out, "edition", &book.edition);
    put_text(&mut out, "pages", &book.pages);
    put_text(&mut out, "categories", &book.categories);
    put_text(&mut out, "description", &book.description);
    out
}

/// 书单（推荐 / 最受欢迎）。空列表也要输出 `[]` 而不是缺字段。
pub fn compact_books(books: &[Book]) -> Value {
    json!({ "books": books.iter().map(compact_book).collect::<Vec<_>>() })
}

/// 分页书单（搜索 / 收藏）。
pub fn compact_book_page(result: &SearchResult) -> Value {
    json!({
        "books": result.books.iter().map(compact_book).collect::<Vec<_>>(),
        "page": result.page,
        "total_pages": result.total_pages,
    })
}

/// 下载历史条目的 `id:hash` 引用。逻辑与 [`Book::composite_id`] 相同。
fn history_id(item: &DownloadHistoryItem) -> String {
    if item.id.is_empty() || item.hash.is_empty() || item.id.contains(':') {
        return item.id.clone();
    }
    format!("{}:{}", item.id, item.hash)
}

/// 下载历史页。`format` 不为空时只保留该扩展名的条目（不区分大小写、容忍前导 `.`）。
///
/// 过滤时遇到**不知道格式**的条目直接报错，而不是悄悄把它丢掉：悄悄丢掉会让 agent
/// 以为"历史里没有这种格式"，这是错误的结论。（Go 版本在过滤前会逐条补取详情；
/// Rust 版本还没有这个能力，所以这里把限制说清楚。）
pub fn compact_history_page(
    result: &DownloadHistoryResult,
    format: Option<&str>,
) -> Result<Value, String> {
    let wanted = format
        .map(|f| f.trim().trim_start_matches('.'))
        .filter(|f| !f.is_empty());

    let mut items = Vec::with_capacity(result.items.len());
    for item in &result.items {
        if let Some(wanted) = wanted {
            if item.extension.is_empty() {
                return Err(format!(
                    "cannot filter history entry {:?}: its file format is unknown; retry without `format`",
                    item.name
                ));
            }
            if !item.extension.eq_ignore_ascii_case(wanted) {
                continue;
            }
        }
        let mut entry = json!({ "id": history_id(item), "name": item.name });
        put_list(&mut entry, "authors", &item.authors);
        put_text(&mut entry, "extension", &item.extension);
        put_text(&mut entry, "size", &item.size);
        put_text(&mut entry, "date", &item.date);
        items.push(entry);
    }
    Ok(json!({ "items": items, "page": result.page, "total_pages": result.total_pages }))
}

/// 空字符串字段不输出（`omitempty`）。
fn put_text(target: &mut Value, key: &str, text: &str) {
    if !text.is_empty() {
        target[key] = json!(text);
    }
}

fn put_list(target: &mut Value, key: &str, items: &[String]) {
    if !items.is_empty() {
        target[key] = json!(items);
    }
}

// ---------------------------------------------------------------------------
// 错误文字
// ---------------------------------------------------------------------------

static URL_IN_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[A-Za-z][A-Za-z0-9+.\-]*://[^\s"'<>]+"#).expect("static regex"));

/// 把文本里的每个 URL 缩成 origin（`scheme://host[:port]`）。
///
/// 下载错误可能带签名的 CDN 链接、代理地址里的账号密码；诊断问题只需要主机名。
/// 解析不了的 URL 整个换成 `[URL hidden]`，宁可多藏也不能漏。
pub fn redact_urls(text: &str) -> String {
    URL_IN_TEXT
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let raw = &caps[0];
            // URL 后面紧跟的句末标点（"dial http://host:8080: refused"）不属于 URL，
            // 带着它会让端口解析失败，所以先剥掉，处理完再接回去。
            let trimmed = raw.trim_end_matches(['.', ',', ';', ':', ')', ']', '}']);
            let tail = &raw[trimmed.len()..];
            match url::Url::parse(trimmed) {
                Ok(u) if u.host_str().is_some() => {
                    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
                    format!(
                        "{}://{}{}{}",
                        u.scheme(),
                        u.host_str().unwrap_or_default(),
                        port,
                        tail
                    )
                }
                _ => "[URL hidden]".to_string(),
            }
        })
        .into_owned()
}

/// 剔除控制字符（保留换行和制表符）。
pub fn safe_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// 清洗一段错误文字：去控制字符、URL 缩成 origin。
pub fn clean_error_text(text: &str) -> String {
    redact_urls(&safe_text(text))
}

const LOGIN_STEP: &str = "Ask the user to run `zlib login` in their terminal.";
const WEREAD_LOGIN_STEP: &str = "Ask the user to run `zlib weread login` in their terminal";

/// 把应用层错误写成 agent 能照着行动的文字。
///
/// 要点：告诉 agent **下一步该让用户做什么**（登录、换域名），并且**绝不让它去向
/// 用户要密码或 cookie**——凭据只通过用户自己终端里的 `zlib login` 提供。
///
/// "这个错误意味着该做什么"由 `zlib-app` 的 [`Advice`] 统一给出（命令行也用同一份分类）；
/// 这里只负责用 agent 能照着执行的语气把它写出来。`mcp_hint` 对 `Advice` 做穷尽的 `match`，
/// app 层新增建议时这里会编译失败，不会悄悄漏掉。
pub fn format_error(err: &AppError) -> String {
    let advice = err.advice();

    // 登录类错误：错误自己的文案是写给终端用户的（"run `zlib login` first"），
    // 直接转给 agent 会让它以为自己可以去执行登录，所以整句替换成"让用户去终端里登录"。
    match advice {
        Some(Advice::SignIn) => return format!("not logged in. {LOGIN_STEP}"),
        Some(Advice::SignInAgain) => {
            return format!("the saved session expired or was revoked. {LOGIN_STEP}");
        }
        _ => {}
    }

    let text = clean_error_text(&err.to_string());
    match advice.and_then(mcp_hint) {
        Some(hint) => format!("{text}. {hint}"),
        None => text,
    }
}

/// MCP 对每条建议的说法，措辞与 Go 版本 `wereadErrorHint` 对齐
/// （登录那一步换成"让用户在终端里运行"）。`None` 表示不追加提示，只给错误本身。
fn mcp_hint(advice: Advice) -> Option<String> {
    Some(match advice {
        // 登录类建议在 `format_error` 里整句处理，不会走到这里。
        Advice::SignIn | Advice::SignInAgain => return None,
        Advice::SwitchDomain => "This mirror is behind DiamWall; call `check_domains` (or run \
             `zlib doctor`) and set ZLIB_DOMAIN to a reachable domain."
            .to_string(),
        // 域名不在允许列表里，是我们自己拒绝访问，不是被对方拦截——这里**不能**说 DiamWall。
        // 以前也没有提示，保持原样。
        Advice::UseAllowedDomain => return None,
        Advice::CheckConnection => {
            "Check the connection, or call `check_domains` to find a reachable domain.".to_string()
        }
        Advice::WeReadSignIn => format!("{WEREAD_LOGIN_STEP} and scan the QR code with WeChat."),
        Advice::WeReadSignInAgain => format!(
            "WeRead no longer accepts the saved login. {WEREAD_LOGIN_STEP} to sign in again, then repeat the import."
        ),
        Advice::WeReadVerifyOnPhone => {
            "Open WeRead on your phone, complete any prompt there, then retry later.".to_string()
        }
        Advice::WeReadCheckShelf => {
            "Check the WeRead shelf on your phone before importing again; a retry can count as another import. \
             Do not retry automatically."
                .to_string()
        }
        Advice::WeReadFreeShelfSpace => {
            "Without a paid membership WeRead keeps at most 200 imported books; \
             remove some from the shelf, or wait if the message names a time limit."
                .to_string()
        }
        Advice::WeReadWait => "Wait a while before importing again.".to_string(),
        Advice::WeReadCheckFile => {
            "Check that the file opens in an ebook reader, or convert it to EPUB.".to_string()
        }
        Advice::WeReadShrinkFile => {
            "Convert a large TXT file to EPUB, or compress or split the book.".to_string()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zlib_app::WeReadError;
    use zlib_domain::{DomainError, RemoteError, UnreachableKind};

    fn book() -> Book {
        Book {
            id: "123".into(),
            hash: "abcdef".into(),
            name: "Dune".into(),
            authors: vec!["Frank Herbert".into()],
            publisher: "Ace".into(),
            year: "1965".into(),
            language: "english".into(),
            extension: "epub".into(),
            size: "1.2 MB".into(),
            rating: "4.8".into(),
            // 下面这些是"省 token"要去掉的：agent 选书用不上。
            url: "https://z-lib.example/book/123/abcdef".into(),
            cover: "https://z-lib.example/cover/123.jpg".into(),
            download_url: "/eapi/book/123/abcdef/file".into(),
            ..Book::default()
        }
    }

    #[test]
    fn compact_book_gives_the_composite_id_and_drops_urls_and_covers() {
        let v = compact_book(&book());
        assert_eq!(v["id"], "123:abcdef");
        assert_eq!(v["name"], "Dune");
        assert_eq!(v["authors"], json!(["Frank Herbert"]));
        assert_eq!(v["extension"], "epub");
        for dropped in ["url", "cover", "download_url", "hash", "description"] {
            assert!(v.get(dropped).is_none(), "{dropped} should not be returned");
        }
    }

    #[test]
    fn compact_book_omits_empty_fields_and_the_placeholder_year() {
        let sparse = Book {
            id: "9".into(),
            name: "X".into(),
            year: "0".into(),
            ..Book::default()
        };
        let v = compact_book(&sparse);
        // 没有 hash 时退回裸 id。
        assert_eq!(v["id"], "9");
        assert!(v.get("year").is_none());
        assert!(v.get("authors").is_none());
        assert!(v.get("publisher").is_none());
    }

    #[test]
    fn compact_book_details_adds_the_extra_fields_only_when_present() {
        let mut b = book();
        b.isbn13 = "9780441172719".into();
        b.pages = "412".into();
        b.description = "A desert planet.".into();
        let v = compact_book_details(&b);
        assert_eq!(v["isbn_13"], "9780441172719");
        assert_eq!(v["pages"], "412");
        assert_eq!(v["description"], "A desert planet.");
        assert!(v.get("isbn_10").is_none());
        assert!(v.get("edition").is_none());
    }

    #[test]
    fn empty_book_lists_still_carry_an_array() {
        assert_eq!(compact_books(&[]), json!({ "books": [] }));
        let page = compact_book_page(&SearchResult {
            books: vec![],
            page: 1,
            total_pages: 0,
        });
        assert_eq!(page, json!({ "books": [], "page": 1, "total_pages": 0 }));
    }

    fn history() -> DownloadHistoryResult {
        let item = |id: &str, ext: &str| DownloadHistoryItem {
            id: id.into(),
            hash: "h".into(),
            name: format!("book {id}"),
            extension: ext.into(),
            date: "2026-01-02".into(),
            ..DownloadHistoryItem::default()
        };
        DownloadHistoryResult {
            items: vec![item("1", "epub"), item("2", "PDF"), item("3", "epub")],
            page: 1,
            total_pages: 2,
        }
    }

    #[test]
    fn history_page_without_a_filter_returns_everything_with_composite_ids() {
        let v = compact_history_page(&history(), None).unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 3);
        assert_eq!(v["items"][0]["id"], "1:h");
        assert_eq!(v["total_pages"], 2);
    }

    #[test]
    fn history_format_filter_is_case_insensitive_and_tolerates_a_leading_dot() {
        let v = compact_history_page(&history(), Some(".Pdf")).unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "2:h");
        // 空白过滤器等同于没有过滤器。
        assert_eq!(
            compact_history_page(&history(), Some("  ")).unwrap()["items"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn history_filter_refuses_to_guess_when_an_entry_has_no_known_format() {
        let mut h = history();
        h.items[1].extension.clear();
        // 悄悄丢掉会让 agent 误以为"历史里没有这种格式"。
        let err = compact_history_page(&h, Some("epub")).unwrap_err();
        assert!(err.contains("format is unknown"), "{err}");
        // 不过滤时不受影响。
        assert!(compact_history_page(&h, None).is_ok());
    }

    #[test]
    fn redact_urls_keeps_only_the_origin() {
        let text =
            "download failed: GET https://cdn.example/f/book.epub?sig=SECRET&exp=1 returned 403";
        let out = redact_urls(text);
        assert_eq!(out, "download failed: GET https://cdn.example returned 403");
        assert!(!out.contains("SECRET"));
    }

    #[test]
    fn redact_urls_drops_proxy_credentials_and_keeps_the_port() {
        let out = redact_urls("proxy http://user:hunter2@proxy.local:8080/path failed");
        assert_eq!(out, "proxy http://proxy.local:8080 failed");
        assert!(!out.contains("hunter2"));
    }

    #[test]
    fn redact_urls_keeps_sentence_punctuation_after_the_url() {
        // 句末的冒号 / 句号不属于 URL，不能让它把端口解析搞坏。
        assert_eq!(
            redact_urls("dial http://host:8080: connection refused"),
            "dial http://host:8080: connection refused"
        );
        assert_eq!(
            redact_urls("see https://a.example/x."),
            "see https://a.example."
        );
    }

    #[test]
    fn redact_urls_hides_urls_it_cannot_parse_and_leaves_plain_text_alone() {
        // 解析得出但没有主机（没有 origin 可留）：整个藏起来。
        assert_eq!(redact_urls("file:///etc/passwd"), "[URL hidden]");
        // 只有 `://` 后面没有内容，不构成 URL，原样保留。
        assert_eq!(redact_urls("bad http:// thing"), "bad http:// thing");
        assert_eq!(redact_urls("nothing to hide here"), "nothing to hide here");
    }

    #[test]
    fn safe_text_strips_control_characters_but_keeps_newlines_and_tabs() {
        assert_eq!(
            safe_text("a\u{1b}[31mred\u{7}\nb\tc\u{0}"),
            "a[31mred\nb\tc"
        );
    }

    #[test]
    fn login_errors_tell_the_agent_to_ask_the_user_never_for_credentials() {
        let not_logged_in = format_error(&AppError::Remote(RemoteError::NotLoggedIn));
        assert!(not_logged_in.contains("zlib login"), "{not_logged_in}");
        assert!(not_logged_in.contains("Ask the user"), "{not_logged_in}");
        let expired = format_error(&AppError::Remote(RemoteError::SessionExpired));
        assert!(
            expired.contains("expired") && expired.contains("zlib login"),
            "{expired}"
        );
    }

    #[test]
    fn bot_protection_errors_point_at_check_domains_and_hide_the_full_url() {
        let err = AppError::Remote(RemoteError::BotProtection {
            status_code: 513,
            url: "https://z-lib.example/eapi/x?token=SECRET".into(),
        });
        let text = format_error(&err);
        assert!(text.contains("check_domains"), "{text}");
        assert!(text.contains("https://z-lib.example"), "{text}");
        assert!(!text.contains("SECRET"), "{text}");
    }

    #[test]
    fn an_unreachable_server_points_at_check_domains_for_every_kind_of_failure() {
        // 以前这条路径要构造一个真实的 `reqwest::Error` 才能测，所以没有测试。
        // 现在连接失败是带分类的语义错误，不需要任何 HTTP 库就能覆盖每一种原因。
        for kind in [
            UnreachableKind::Timeout,
            UnreachableKind::HandshakeTimeout,
            UnreachableKind::Dns,
            UnreachableKind::Other,
        ] {
            let err = AppError::Remote(RemoteError::Unreachable {
                host: "z-lib.example".into(),
                kind,
                message:
                    "error sending request for url (https://z-lib.example/eapi/x?token=SECRET)"
                        .into(),
                detail: "connection refused".into(),
            });
            let text = format_error(&err);
            assert!(text.contains("check_domains"), "{kind:?}: {text}");
            assert!(!text.contains("SECRET"), "{kind:?}: {text}");
        }
    }

    #[test]
    fn a_refused_domain_is_not_reported_as_a_diamwall_block() {
        // 域名不在允许列表里，是我们自己拒绝访问；说成"被 DiamWall 拦截"会把 agent 带偏。
        let err = AppError::Remote(RemoteError::Domain(DomainError::DomainNotAllowed(
            "evil.example".into(),
        )));
        let text = format_error(&err);
        assert!(!text.contains("DiamWall"), "{text}");
        assert!(text.contains("evil.example"), "{text}");
    }

    #[test]
    fn weread_errors_carry_the_matching_next_step() {
        let unconfirmed = format_error(&AppError::WeRead(WeReadError::ImportUnconfirmed(
            "timeout".into(),
        )));
        assert!(
            unconfirmed.contains("Do not retry automatically"),
            "{unconfirmed}"
        );

        let not_logged_in = format_error(&AppError::WeRead(WeReadError::NotLoggedIn));
        assert!(
            not_logged_in.contains("zlib weread login"),
            "{not_logged_in}"
        );
        assert!(not_logged_in.contains("Ask the user"), "{not_logged_in}");

        assert!(format_error(&AppError::WeRead(WeReadError::ImportLimit(None))).contains("200"));
        // 没有专门提示的错误：只给错误本身，不硬编提示。
        let other = format_error(&AppError::WeRead(WeReadError::Other("odd".into())));
        assert_eq!(other, "odd");
    }

    #[test]
    fn other_errors_are_cleaned_but_otherwise_passed_through() {
        let err = AppError::InvalidInput("bad\u{7} thing at https://h.example/a?k=SECRET".into());
        assert_eq!(format_error(&err), "bad thing at https://h.example");
    }
}
