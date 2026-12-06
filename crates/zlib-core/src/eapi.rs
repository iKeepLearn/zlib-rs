//! EAPI 协议细节。对应 Go 版本 `internal/zlib/eapi.go` + `eapi_book.go` +
//! `eapi_profile.go`。
//!
//! 关键协议事实（从 Go 源码核对，不是猜测）：
//! - 请求体是 `application/x-www-form-urlencoded`，不是 JSON；JSON 只出现在
//!   响应里。
//! - 认证通过两个自定义 header（`remix-userid` / `remix-userkey`）+ 同名
//!   Cookie 一起发送，不是 Bearer token。
//! - 搜索端点要求 `source: android` header，否则被拒绝（"Access denied"）。
//! - 响应信封统一是 `{"success": 0|1, "error": "...", ...}`；`success != 1`
//!   时 `error` 字段携带人类可读原因。
//! - 很多字段的类型在不同书籍上会变（数字 vs 字符串 vs 数组 vs 对象），
//!   Go 版本用 `any` 承接、再按运行时类型分发清洗；Rust 对应用
//!   `serde_json::Value` 做同样的事（`eapi_scalar_to_string`）。
//! - 一个已保存但失效的 remix_userkey，在"除登录外的任何已认证端点"上都会
//!   被拒绝为 HTTP 400 + `{"success":0,"error":"Invalid credentials"}`（或
//!   "Please login"）；这被识别为会话过期，而不是普通的请求失败。

use std::collections::HashMap;

use reqwest::{Client as HttpClient, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::ClientError;
use crate::model::{Book, DownloadHistoryItem, DownloadHistoryResult, SearchResult, UserProfile};

pub const EAPI_LOGIN_PATH: &str = "/eapi/user/login";
pub const EAPI_SEARCH_PATH: &str = "/eapi/book/search";

/// EAPI 单次响应体的上限（32 MiB），对应 Go 版本的 `maxEAPIResponse`：
/// 真实响应里最大的是几十本书的列表，远小于这个值；这里是防御性上限，
/// 防止一个恶意/故障镜像无限发送数据耗尽内存。
pub const MAX_EAPI_RESPONSE_BYTES: usize = 32 << 20;

/// EAPI 原始书籍信封。字段类型按 Go 版本 `eapiBook` 保留"可能是任意 JSON
/// 类型"的字段用 `Value`，在 `map_book` 里统一转换成字符串/数值。
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct RawBook {
    #[serde(default)]
    pub id: Value,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub hash: String,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub title: String,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub author: String,
    #[serde(default)]
    pub year: Value,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub publisher: String,
    #[serde(default)]
    pub identifier: Value,
    #[serde(default)]
    pub isbn: Value,
    #[serde(default)]
    pub isbn10: Value,
    #[serde(default)]
    pub isbn13: Value,
    #[serde(default)]
    pub categories: Value,
    #[serde(default)]
    pub category: Value,
    #[serde(default)]
    pub edition: Value,
    #[serde(default)]
    pub pages: Value,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub language: String,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub cover: String,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub extension: String,
    #[serde(default)]
    pub filesize: Value,
    #[serde(
        default,
        rename = "filesizeString",
        deserialize_with = "crate::lenient::string"
    )]
    pub filesize_string: String,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub href: String,
    #[serde(default, rename = "dl", deserialize_with = "crate::lenient::string")]
    pub download_path: String,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub description: String,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub date: String,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    pub downloaded_at: String,
    #[serde(default, rename = "interestScore")]
    pub interest_score: Value,
    #[serde(default, rename = "qualityScore")]
    pub quality_score: Value,
}

#[derive(Debug, Default, Deserialize)]
pub struct RawPagination {
    #[serde(default, deserialize_with = "crate::lenient::uint")]
    pub current: u32,
    #[serde(default, deserialize_with = "crate::lenient::uint")]
    pub total_pages: u32,
}

#[derive(Debug, Deserialize)]
struct EapiEnvelope<T> {
    success: i32,
    #[serde(default, deserialize_with = "crate::lenient::string")]
    error: String,
    #[serde(flatten)]
    data: T,
}

/// 只看 `success`/`error` 两个字段，用来判断一个非 2xx 响应体是否仍然是
/// EAPI 的标准信封（这样调用方可以展示服务端的真实原因，而不是裸的 HTTP
/// 状态码）。对应 Go 版本的 `isEAPIEnvelope`。
pub fn is_eapi_envelope(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Probe {
        success: Option<i32>,
    }
    serde_json::from_slice::<Probe>(body)
        .map(|p| p.success.is_some())
        .unwrap_or(false)
}

/// 对应 Go 版本的 `isEAPISessionRejection`：区分"这次提交的密码不对"
/// （登录端点本身）和"已保存的会话被拒绝"（其它所有端点）。
pub fn is_eapi_session_rejection(body: &[u8], path: &str, has_saved_key: bool) -> bool {
    if path == EAPI_LOGIN_PATH || !has_saved_key {
        return false;
    }
    #[derive(Deserialize)]
    struct Probe {
        success: Option<i32>,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        error: String,
    }
    let Ok(probe) = serde_json::from_slice::<Probe>(body) else {
        return false;
    };
    if probe.success != Some(0) {
        return false;
    }
    matches!(
        probe.error.trim().to_lowercase().as_str(),
        "invalid credentials" | "please login"
    )
}

/// 把一个运行时类型不确定的 EAPI 字段转换成字符串，对应 Go 版本的
/// `eapiString`。对象和数组返回空字符串：打印服务端选的键名对用户没有意义。
pub fn eapi_scalar_to_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// 把分类字段（可能是字符串/数组/对象）拼成一行可读文本，对应
/// `eapiCategoryText`。
pub fn eapi_category_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(eapi_category_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(map) => {
            for key in ["name", "title", "path"] {
                if let Some(v) = map.get(key) {
                    let text = eapi_category_text(v);
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn normalize_isbn(value: &str) -> String {
    value.replace(['-', ' '], "").to_uppercase()
}

fn valid_isbn10(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 {
        return false;
    }
    let mut sum = 0i32;
    for (i, &b) in bytes.iter().take(9).enumerate() {
        if !b.is_ascii_digit() {
            return false;
        }
        sum += (b - b'0') as i32 * (10 - i as i32);
    }
    let check = bytes[9];
    if check == b'X' {
        sum += 10;
    } else if check.is_ascii_digit() {
        sum += (check - b'0') as i32;
    } else {
        return false;
    }
    sum % 11 == 0
}

fn valid_isbn13(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 13 {
        return false;
    }
    let mut sum = 0i32;
    for (i, &b) in bytes.iter().enumerate() {
        if !b.is_ascii_digit() {
            return false;
        }
        let weight = if i % 2 == 1 { 3 } else { 1 };
        sum += (b - b'0') as i32 * weight;
    }
    sum % 10 == 0
}

fn isbn10_from_core(core: &str) -> String {
    let bytes = core.as_bytes();
    let mut sum = 0i32;
    for (i, &b) in bytes.iter().take(9).enumerate() {
        sum += (b - b'0') as i32 * (10 - i as i32);
    }
    let check = (11 - sum % 11) % 11;
    if check == 10 {
        format!("{core}X")
    } else {
        format!("{core}{check}")
    }
}

fn isbn13_from_core(core: &str) -> String {
    let bytes = core.as_bytes();
    let mut sum = 0i32;
    for (i, &b) in bytes.iter().take(12).enumerate() {
        let weight = if i % 2 == 1 { 3 } else { 1 };
        sum += (b - b'0') as i32 * weight;
    }
    let check = (10 - sum % 10) % 10;
    format!("{core}{check}")
}

/// 把 EAPI 原始书籍信封映射成领域类型 `Book`，对应 Go 版本的
/// `mapEAPIBook`。这是整个协议层里最繁琐的一段：ISBN-10/13 的互相推导、
/// 多值 identifier 字段的拆分校验、下载直链的拼接规则，都原样保留，
/// 因为它们编码了对真实数据脏乱程度的理解，不是可以简化的样板代码。
pub fn map_eapi_book(domain: &str, item: &RawBook) -> Book {
    let id = eapi_scalar_to_string(&item.id);
    let mut isbn = eapi_scalar_to_string(&item.identifier);
    if isbn.is_empty() {
        isbn = eapi_scalar_to_string(&item.isbn);
    }
    let mut size = item.filesize_string.clone();
    if size.is_empty() {
        size = eapi_scalar_to_string(&item.filesize);
    }

    let mut isbn10 = normalize_isbn(&eapi_scalar_to_string(&item.isbn10));
    let mut isbn13 = normalize_isbn(&eapi_scalar_to_string(&item.isbn13));
    if !valid_isbn10(&isbn10) {
        isbn10.clear();
    }
    if !valid_isbn13(&isbn13) {
        isbn13.clear();
    }

    // identifier/isbn 字段可能是逗号/分号/竖线/换行分隔的多个值
    // （例如一个 ISBN-13 和它对应的 ISBN-10，或多个版本的 ISBN，或一个
    // 不是 ISBN 的 Amazon ASIN），逐个校验，跳过校验位不对的。
    let mut isbn10s = Vec::new();
    let mut isbn13s = Vec::new();
    for field in [
        eapi_scalar_to_string(&item.identifier),
        eapi_scalar_to_string(&item.isbn),
    ] {
        for raw_value in field.split([',', ';', '|', '\n']) {
            let normalized = normalize_isbn(raw_value.trim());
            if normalized.is_empty() {
                continue;
            }
            if valid_isbn10(&normalized) {
                isbn10s.push(normalized);
            } else if valid_isbn13(&normalized) {
                isbn13s.push(normalized);
            }
        }
    }
    if isbn13.is_empty() {
        if let Some(first) = isbn13s.first() {
            isbn13 = first.clone();
        }
    }
    // 卡片把两者并排显示成"一本书的一对"，所以 ISBN-10 必须属于选中的
    // ISBN-13；否则挑到的是另一个版本的 ISBN-10，要按核心号互相推导排除。
    for v in &isbn10s {
        if isbn10.is_empty()
            && (isbn13.is_empty() || isbn13_from_core(&format!("978{}", &v[..9])) == isbn13)
        {
            isbn10 = v.clone();
        }
    }
    if isbn10.is_empty() && isbn13.starts_with("978") && valid_isbn13(&isbn13) {
        isbn10 = isbn10_from_core(&isbn13[3..12]);
    }
    if isbn13.is_empty() && valid_isbn10(&isbn10) {
        isbn13 = isbn13_from_core(&format!("978{}", &isbn10[..9]));
    }

    let mut categories = eapi_category_text(&item.categories);
    if categories.is_empty() {
        categories = eapi_category_text(&item.category);
    }

    let mut pages = eapi_scalar_to_string(&item.pages);
    if pages == "0" {
        pages.clear();
    }

    let download_url = if !id.is_empty() && !item.hash.is_empty() {
        format!(
            "{domain}/eapi/book/{}/{}/file",
            urlencoding_path(&id),
            urlencoding_path(&item.hash)
        )
    } else {
        absolutize_url(domain, &item.download_path)
    };

    let authors = if item.author.is_empty() {
        Vec::new()
    } else {
        vec![item.author.clone()]
    };

    Book {
        id,
        hash: item.hash.clone(),
        isbn,
        isbn10,
        isbn13,
        url: absolutize_url(domain, &item.href),
        cover: item.cover.clone(),
        name: item.title.clone(),
        authors,
        publisher: item.publisher.clone(),
        year: eapi_scalar_to_string(&item.year),
        language: item.language.clone(),
        extension: item.extension.clone(),
        size,
        rating: eapi_scalar_to_string(&item.interest_score),
        quality: eapi_scalar_to_string(&item.quality_score),
        description: item.description.clone(),
        categories,
        edition: eapi_scalar_to_string(&item.edition),
        pages,
        download_url,
    }
}

/// 极简路径转义：EAPI 的 id/hash 在实践中只含字母数字，这里用
/// `url::form_urlencoded`/`percent_encoding` 等价的最小实现即可。
/// 完整实现建议直接依赖 `percent-encoding` crate 的 `utf8_percent_encode`
/// + `NON_ALPHANUMERIC`，这里内联一个足够安全的子集,避免引入整包依赖。
fn urlencoding_path(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32)
            }
        })
        .collect()
}

pub fn absolutize_url(base: &str, href: &str) -> String {
    if href.is_empty() {
        return String::new();
    }
    if href.starts_with("http://") || href.starts_with("https://") {
        href.to_string()
    } else {
        format!("{base}{href}")
    }
}

/// EAPI 请求执行器：构造 form-urlencoded 请求体、认证 header、`source`
/// header，解析信封，分类会话过期/反爬拦截/HTTP 状态错误。
///
/// 这是 `Client` 内部使用的底层函数；`Client` 的公开方法（login/search/...)
/// 只负责把结构化参数转成 `(key, value)` 对的列表（允许同一个 key 重复，
/// 用于 languages[]/extensions[] 这类多值参数），再把这里返回的 JSON 字节
/// 解析成具体的响应结构体。
pub struct EapiRequest<'a> {
    pub http: &'a HttpClient,
    pub domain: &'a str,
    pub cookies: &'a HashMap<String, String>,
}

impl<'a> EapiRequest<'a> {
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        form: Option<&[(&str, String)]>,
    ) -> Result<Vec<u8>, ClientError> {
        let endpoint = format!("{}{}", self.domain, path);
        let mut builder = self.http.request(method.clone(), &endpoint);

        if method == Method::GET {
            if let Some(form) = form {
                builder = builder.query(form);
            }
        } else if let Some(form) = form {
            // `form` 是一个 (key, value) 对的切片而不是 HashMap：EAPI 的
            // `languages[]`/`extensions[]` 需要同一个 key 出现多次表达多个
            // 值，这是 application/x-www-form-urlencoded 的标准多值语义
            // （等价于 HTML 表单里多个同名 checkbox）。`reqwest::form` 和
            // `query` 都接受任何 `Serialize` 为 pairs 的类型，一个 pair 的
            // 切片原生支持重复 key——不需要特殊处理。
            builder = builder
                .header("Content-Type", "application/x-www-form-urlencoded")
                .form(form);
        }

        builder = builder.header("Accept", "application/json");
        // 搜索端点没有这个 header 会被拒绝为 "Access denied"，与是否带凭证
        // 无关；其它端点不检查它，但统一带上没有副作用。
        builder = builder.header("source", "android");

        if let Some(user_id) = self.cookies.get("remix_userid") {
            builder = builder.header("remix-userid", user_id);
        }
        if let Some(user_key) = self.cookies.get("remix_userkey") {
            builder = builder.header("remix-userkey", user_key);
        }

        let resp = builder.send().await.map_err(ClientError::network_from)?;
        let status = resp.status();
        let url = resp.url().to_string();

        let body = resp.bytes().await.map_err(ClientError::network_from)?;
        if body.len() > MAX_EAPI_RESPONSE_BYTES {
            return Err(ClientError::DownloadFailed(format!(
                "EAPI response too large (over {} MiB)",
                MAX_EAPI_RESPONSE_BYTES >> 20
            )));
        }

        if status.as_u16() == 513 || status.as_u16() == 517 {
            return Err(ClientError::BotProtection {
                status_code: status.as_u16(),
                url,
            });
        }

        let has_saved_key = self.cookies.contains_key("remix_userkey");
        if is_eapi_session_rejection(&body, path, has_saved_key) {
            return Err(ClientError::SessionExpired);
        }

        if !(StatusCode::OK..StatusCode::MULTIPLE_CHOICES).contains(&status)
            && !is_eapi_envelope(&body)
        {
            return Err(ClientError::HttpStatus {
                status: status.as_u16(),
                url,
            });
        }

        Ok(body.to_vec())
    }
}

/// 解析搜索响应信封。
pub fn parse_search_response(
    domain: &str,
    body: &[u8],
    requested_page: u32,
) -> Result<SearchResult, ClientError> {
    #[derive(Deserialize)]
    struct Data {
        #[serde(default, deserialize_with = "crate::lenient::books")]
        books: Vec<RawBook>,
        #[serde(default, deserialize_with = "crate::lenient::or_default")]
        pagination: RawPagination,
    }
    let envelope: EapiEnvelope<Data> = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if envelope.success != 1 {
        let err = if envelope.error.is_empty() {
            "search was rejected".to_string()
        } else {
            envelope.error
        };
        return Err(ClientError::EapiRejected(err));
    }
    let books = envelope
        .data
        .books
        .iter()
        .map(|b| map_eapi_book(domain, b))
        .collect();
    // 服务端省略 pagination.current 时回退到请求的页码，否则交互式翻页器
    // 会卡住：page=0 让"上一页"被 page>1 的判断禁用，"下一页"又重新请求第 1 页。
    let current = if envelope.data.pagination.current == 0 {
        requested_page
    } else {
        envelope.data.pagination.current
    };
    Ok(SearchResult {
        books,
        page: current,
        total_pages: envelope.data.pagination.total_pages,
    })
}

/// 解析单本书详情信封。
pub fn parse_book_response(
    domain: &str,
    body: &[u8],
    fallback_id: &str,
    fallback_hash: &str,
) -> Result<Book, ClientError> {
    #[derive(Deserialize)]
    struct Data {
        #[serde(default, deserialize_with = "crate::lenient::or_default")]
        book: RawBook,
    }
    let envelope: EapiEnvelope<Data> = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if envelope.success != 1 {
        let err = if envelope.error.is_empty() {
            "book request was rejected".to_string()
        } else {
            envelope.error
        };
        return Err(ClientError::EapiRejected(err));
    }
    let mut raw = envelope.data.book;
    if eapi_scalar_to_string(&raw.id).is_empty() {
        raw.id = Value::String(fallback_id.to_string());
    }
    if raw.hash.is_empty() {
        raw.hash = fallback_hash.to_string();
    }
    Ok(map_eapi_book(domain, &raw))
}

/// 解析登录响应信封，返回 `(remix_userid, remix_userkey)`。
pub fn parse_login_response(body: &[u8]) -> Result<(String, String), ClientError> {
    #[derive(Deserialize, Default)]
    struct UserData {
        #[serde(default)]
        id: Value,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        remix_userkey: String,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        remix_user_key: String,
    }
    #[derive(Deserialize)]
    struct Data {
        #[serde(default, deserialize_with = "crate::lenient::or_default")]
        user: UserData,
    }
    let envelope: EapiEnvelope<Data> = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if envelope.success != 1 {
        let err = if envelope.error.is_empty() {
            "login was rejected".to_string()
        } else {
            envelope.error
        };
        return Err(ClientError::LoginFailed(format!(
            "{err}; import a Netscape cookie file with zlib login --cookies if this account cannot use EAPI password login"
        )));
    }
    let user_id = eapi_scalar_to_string(&envelope.data.user.id);
    let key = if !envelope.data.user.remix_userkey.is_empty() {
        envelope.data.user.remix_userkey
    } else {
        envelope.data.user.remix_user_key
    };
    if user_id.is_empty() || key.is_empty() {
        return Err(ClientError::LoginFailed(
            "EAPI response did not contain remix credentials".to_string(),
        ));
    }
    Ok((user_id, key))
}

/// 解析用户资料信封。
pub fn parse_profile_response(body: &[u8]) -> Result<UserProfile, ClientError> {
    #[derive(Deserialize, Default)]
    struct UserData {
        #[serde(default)]
        id: Value,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        name: String,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        email: String,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        kindle_email: String,
        #[serde(default, rename = "isPremium")]
        premium: Value,
        #[serde(default)]
        confirmed: Value,
        #[serde(default)]
        donations_active: Value,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        donations_expire: String,
        #[serde(
            default,
            rename = "personalDomains",
            deserialize_with = "crate::lenient::strings"
        )]
        personal_domains: Vec<String>,
        #[serde(default)]
        downloads_today: Value,
        #[serde(default)]
        downloads_limit: Value,
        #[serde(default, rename = "dailyDownloadsCount")]
        daily_downloads_count: Value,
        #[serde(default, rename = "dailyDownloadLimit")]
        daily_download_limit: Value,
    }
    #[derive(Deserialize)]
    struct Data {
        #[serde(default)]
        user: Option<UserData>,
    }
    let envelope: EapiEnvelope<Data> = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if envelope.success != 1 {
        let err = if envelope.error.is_empty() {
            "profile request was rejected".to_string()
        } else {
            envelope.error
        };
        return Err(ClientError::EapiRejected(err));
    }
    let user = envelope.data.user.ok_or_else(|| {
        ClientError::EapiRejected("EAPI profile response is missing user".to_string())
    })?;

    let today = if !user.downloads_today.is_null() {
        &user.downloads_today
    } else {
        &user.daily_downloads_count
    };
    let limit = if !user.downloads_limit.is_null() {
        &user.downloads_limit
    } else {
        &user.daily_download_limit
    };
    let daily: i64 = eapi_scalar_to_string(today).parse().unwrap_or(0);
    let allowed: i64 = eapi_scalar_to_string(limit).parse().unwrap_or(0);
    let remaining = (allowed - daily).max(0);
    let quota_known = !limit.is_null();

    Ok(UserProfile {
        download_limit: crate::model::DownloadLimit {
            daily_amount: daily,
            daily_allowed: allowed,
            daily_remaining: remaining,
        },
        id: eapi_scalar_to_string(&user.id),
        name: user.name,
        email: user.email,
        kindle_email: user.kindle_email,
        premium: eapi_flag(&user.premium),
        confirmed: eapi_flag(&user.confirmed),
        donations_active: eapi_flag(&user.donations_active),
        donations_expire: user.donations_expire,
        personal_domains: user.personal_domains,
        quota_known,
    })
}

fn eapi_flag(value: &Value) -> Option<bool> {
    match value {
        Value::Null => None,
        Value::Bool(b) => Some(*b),
        _ => eapi_scalar_to_string(value)
            .parse::<i64>()
            .ok()
            .map(|n| n != 0),
    }
}

/// 解析下载历史信封。
pub fn parse_history_response(
    domain: &str,
    body: &[u8],
    requested_page: u32,
) -> Result<DownloadHistoryResult, ClientError> {
    #[derive(Deserialize)]
    struct Data {
        #[serde(default, deserialize_with = "crate::lenient::books")]
        books: Vec<RawBook>,
        #[serde(default, deserialize_with = "crate::lenient::or_default")]
        pagination: RawPagination,
    }
    let envelope: EapiEnvelope<Data> = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if envelope.success != 1 {
        let err = if envelope.error.is_empty() {
            "history request was rejected".to_string()
        } else {
            envelope.error
        };
        return Err(ClientError::EapiRejected(err));
    }
    let items = envelope
        .data
        .books
        .iter()
        .map(|raw| {
            let book = map_eapi_book(domain, raw);
            let date = if !raw.date.is_empty() {
                raw.date.clone()
            } else {
                raw.downloaded_at.clone()
            };
            DownloadHistoryItem {
                id: book.id,
                hash: book.hash,
                name: book.name,
                authors: book.authors,
                url: book.url,
                download_url: book.download_url,
                extension: book.extension,
                size: book.size,
                date,
                isbn: book.isbn,
                isbn10: book.isbn10,
                isbn13: book.isbn13,
            }
        })
        .collect();
    let current = if envelope.data.pagination.current == 0 {
        requested_page
    } else {
        envelope.data.pagination.current
    };
    Ok(DownloadHistoryResult {
        items,
        page: current,
        total_pages: envelope.data.pagination.total_pages,
    })
}

/// 解析 `id:hash` 格式的书籍引用，对应 Go 版本的 `parseEAPIBookRef`。
pub fn parse_book_ref(raw: &str) -> Result<(String, String), ClientError> {
    let trimmed = raw.trim();
    let Some((id, hash)) = trimmed.split_once(':') else {
        return Err(ClientError::EapiRejected(
            "EAPI book ID must use id:hash format".to_string(),
        ));
    };
    if id.is_empty() || hash.is_empty() || hash.contains(':') {
        return Err(ClientError::EapiRejected(
            "EAPI book ID must use id:hash format".to_string(),
        ));
    }
    Ok((id.to_string(), hash.to_string()))
}

/// 解析一个"书籍信息流"信封：推荐书单（`/eapi/user/book/recommended`）和
/// 最受欢迎书单（`/eapi/book/most-popular`）共享同一个响应形状
/// `{"success", "error", "books": [...]}`，不带分页——对应 Go 版本的
/// `bookFeedContext`，它们俩都委托给这一个私有函数。
///
/// Go 版本在这里额外校验每本书都必须有 id 和 hash，否则整个请求报错
/// （而不是静默跳过缺字段的条目）：书单结果如果缺 hash，用户拿着裸 ID
/// 调 `zlib download` 会直接失败，宁可让问题在取列表时就暴露出来。
pub fn parse_book_feed_response(domain: &str, body: &[u8]) -> Result<Vec<Book>, ClientError> {
    #[derive(Deserialize)]
    struct Data {
        #[serde(default, deserialize_with = "crate::lenient::books")]
        books: Vec<RawBook>,
    }
    let envelope: EapiEnvelope<Data> = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if envelope.success != 1 {
        let err = if envelope.error.is_empty() {
            "book list request was rejected".to_string()
        } else {
            envelope.error
        };
        return Err(ClientError::EapiRejected(err));
    }
    let mut books = Vec::with_capacity(envelope.data.books.len());
    for raw in &envelope.data.books {
        let book = map_eapi_book(domain, raw);
        if book.id.is_empty() || book.hash.is_empty() {
            return Err(ClientError::EapiRejected(
                "EAPI book list entry is missing id or hash".to_string(),
            ));
        }
        books.push(book);
    }
    Ok(books)
}

/// 解析收藏列表信封（`/eapi/user/book/saved`）。形状与搜索/下载历史一致
/// （分页 + books 数组），对应 Go 版本的 `SavedBooksContext`。
pub fn parse_saved_books_response(
    domain: &str,
    body: &[u8],
    requested_page: u32,
) -> Result<SearchResult, ClientError> {
    #[derive(Deserialize)]
    struct Data {
        #[serde(default, deserialize_with = "crate::lenient::books")]
        books: Vec<RawBook>,
        #[serde(default, deserialize_with = "crate::lenient::or_default")]
        pagination: RawPagination,
    }
    let envelope: EapiEnvelope<Data> = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if envelope.success != 1 {
        let err = if envelope.error.is_empty() {
            "saved books request was rejected".to_string()
        } else {
            envelope.error
        };
        return Err(ClientError::EapiRejected(err));
    }
    let books = envelope
        .data
        .books
        .iter()
        .map(|b| map_eapi_book(domain, b))
        .collect();
    let current = if envelope.data.pagination.current == 0 {
        requested_page
    } else {
        envelope.data.pagination.current
    };
    Ok(SearchResult {
        books,
        page: current,
        total_pages: envelope.data.pagination.total_pages,
    })
}

/// 解析 `/eapi/book/{id}/{hash}/file` 的响应，返回（可能是相对的）下载直链。
/// 服务端会在 `file.downloadLink`、`downloadLink`、`url`、`link` 里任选一个给出，
/// 其余可能缺失也可能是 `null`——按顺序取第一个非空的。
pub fn parse_file_link_response(body: &[u8]) -> Result<String, ClientError> {
    #[derive(Deserialize, Default)]
    struct FileLink {
        #[serde(
            default,
            rename = "downloadLink",
            deserialize_with = "crate::lenient::string"
        )]
        download_link: String,
    }
    #[derive(Deserialize)]
    struct Data {
        success: i32,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        error: String,
        #[serde(default, deserialize_with = "crate::lenient::or_default")]
        file: FileLink,
        #[serde(
            default,
            rename = "downloadLink",
            deserialize_with = "crate::lenient::string"
        )]
        download_link: String,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        url: String,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        link: String,
    }
    let data: Data = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if data.success != 1 {
        let err = if data.error.is_empty() {
            "file request was rejected".to_string()
        } else {
            data.error
        };
        return Err(ClientError::EapiRejected(err));
    }
    [
        data.file.download_link,
        data.download_link,
        data.url,
        data.link,
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .ok_or_else(|| ClientError::DownloadFailed("EAPI returned no file link".to_string()))
}

/// 解析删除下载历史的响应信封（没有额外数据，只看 success/error）。
/// 对应 Go 版本的 `DeleteDownloadHistoryContext`。
pub fn parse_delete_response(body: &[u8]) -> Result<(), ClientError> {
    #[derive(Deserialize)]
    struct Envelope {
        success: i32,
        #[serde(default, deserialize_with = "crate::lenient::string")]
        error: String,
    }
    let envelope: Envelope = serde_json::from_slice(body).map_err(ClientError::Json)?;
    if envelope.success != 1 {
        return Err(ClientError::EapiRejected(format!(
            "history deletion rejected: {}",
            envelope.error
        )));
    }
    Ok(())
}

/// 从一个书籍引用里提取纯数字 ID，对应 Go 版本
/// `DeleteDownloadHistoryContext` 里的校验：`ref` 可以是裸 ID 或
/// `id:hash`，但 `:` 前的部分必须全是数字字符——history 的删除端点
/// 只接受数字 ID，拒绝任何非数字字符而不是静默截断，避免把一个格式错误
/// 的引用悄悄发给服务端。
pub fn parse_numeric_book_id(raw: &str) -> Result<String, ClientError> {
    let trimmed = raw.trim();
    let id = trimmed.split_once(':').map(|(id, _)| id).unwrap_or(trimmed);
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(ClientError::EapiRejected(
            "history deletion requires a numeric book ID".to_string(),
        ));
    }
    Ok(id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_book_ref() {
        let (id, hash) = parse_book_ref("12345:abcd1234").unwrap();
        assert_eq!(id, "12345");
        assert_eq!(hash, "abcd1234");
    }

    #[test]
    fn rejects_ref_without_colon() {
        assert!(parse_book_ref("12345").is_err());
    }

    #[test]
    fn rejects_ref_with_extra_colon() {
        assert!(parse_book_ref("12345:ab:cd").is_err());
    }

    #[test]
    fn isbn13_roundtrips_from_isbn10_core() {
        // 978-0-13-468599-1 的 ISBN-10 是 0134685997（真实出版物校验值）。
        let isbn13 = isbn13_from_core("978013468599");
        assert_eq!(isbn13, "9780134685991");
        assert!(valid_isbn13(&isbn13));
    }

    #[test]
    fn category_text_prefers_name_field_in_object() {
        let value: Value = serde_json::json!({"name": "Fiction", "path": "123.456"});
        assert_eq!(eapi_category_text(&value), "Fiction");
    }

    #[test]
    fn category_text_joins_array() {
        let value: Value = serde_json::json!(["Fiction", "Thriller"]);
        assert_eq!(eapi_category_text(&value), "Fiction, Thriller");
    }

    #[test]
    fn session_rejection_detected_only_for_authenticated_non_login_paths() {
        let body = br#"{"success":0,"error":"Invalid credentials"}"#;
        assert!(is_eapi_session_rejection(body, "/eapi/book/search", true));
        assert!(!is_eapi_session_rejection(body, EAPI_LOGIN_PATH, true));
        assert!(!is_eapi_session_rejection(body, "/eapi/book/search", false));
    }

    #[test]
    fn eapi_envelope_detection() {
        assert!(is_eapi_envelope(br#"{"success":0,"error":"x"}"#));
        assert!(!is_eapi_envelope(b"<html>not json</html>"));
    }

    #[test]
    fn parses_numeric_book_id_from_bare_id() {
        assert_eq!(parse_numeric_book_id("12345").unwrap(), "12345");
    }

    #[test]
    fn parses_numeric_book_id_from_id_hash_form() {
        assert_eq!(parse_numeric_book_id("12345:abcdef").unwrap(), "12345");
    }

    #[test]
    fn rejects_non_numeric_book_id() {
        assert!(parse_numeric_book_id("abc123").is_err());
        assert!(parse_numeric_book_id("").is_err());
    }

    #[test]
    fn book_feed_rejects_entries_missing_hash() {
        // 服务端返回的书单条目缺 hash：Go 版本在这里直接报错而不是跳过，
        // 因为用户拿到的 ID 在没有 hash 的情况下无法用于下载。
        let body = br#"{"success":1,"books":[{"id":"1","hash":"","title":"X"}]}"#;
        let err = parse_book_feed_response("https://z-lib.gd", body).unwrap_err();
        assert!(matches!(err, ClientError::EapiRejected(_)));
    }

    #[test]
    fn book_feed_accepts_well_formed_entries() {
        let body = br#"{"success":1,"books":[{"id":"1","hash":"abc","title":"X"}]}"#;
        let books = parse_book_feed_response("https://z-lib.gd", body).unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].composite_id(), "1:abc");
    }

    #[test]
    fn delete_response_success_is_ok() {
        let body = br#"{"success":1}"#;
        assert!(parse_delete_response(body).is_ok());
    }

    #[test]
    fn delete_response_failure_carries_server_message() {
        let body = br#"{"success":0,"error":"not found"}"#;
        let err = parse_delete_response(body).unwrap_err();
        match err {
            ClientError::EapiRejected(msg) => assert!(msg.contains("not found")),
            other => panic!("expected EapiRejected, got {other:?}"),
        }
    }
}

/// 回归测试：真实服务器会在任意字段返回 `null`（或漂移的类型）。
/// 每个解析入口都必须容忍——一本书的一个坏字段不能让整页结果消失。
#[cfg(test)]
mod null_tolerance_tests {
    use super::*;
    use serde_json::json;

    const DOMAIN: &str = "https://z-lib.gd";

    fn full_book() -> Value {
        json!({
            "id": 7, "hash": "abc123", "title": "Dune", "author": "Frank Herbert", "year": "1965",
            "publisher": "Chilton", "identifier": "9780441172719", "isbn": "0441172717",
            "isbn10": "0441172717", "isbn13": "9780441172719", "categories": ["Fiction"], "category": "Fiction",
            "edition": "1", "pages": "412", "language": "english", "cover": "https://cdn.example/c.jpg",
            "extension": "epub", "filesize": 1234567, "filesizeString": "1.2 MB", "href": "/book/7/abc123",
            "dl": "/eapi/book/7/abc123/file", "description": "Spice.", "date": "2020-01-01",
            "downloaded_at": "2020-01-02", "interestScore": 1.5, "qualityScore": 2
        })
    }

    /// 把某个字段换成 `value` 后的书。
    fn book_with(key: &str, value: Value) -> Value {
        let mut book = full_book();
        book[key] = value;
        book
    }

    fn envelope(book: Value) -> Vec<u8> {
        json!({ "success": 1, "books": [book], "pagination": { "current": 1, "total_pages": 3 } })
            .to_string()
            .into_bytes()
    }

    /// 所有列表入口：解析必须成功，而且**那一本书必须还在**。
    /// 只检查“不是 JSON 错误”是不够的：`lenient::books` 会跳过解析失败的条目，
    /// 字段回退成严格类型时书会被悄悄丢掉，结果仍然是 Ok(空列表)。
    /// `key` 为 `id`/`hash` 时，feed 会（有意地）拒绝缺 hash 的条目，所以只对其余字段检查 feed。
    fn assert_book_survives(body: &[u8], context: &str, key: Option<&str>) {
        let search = parse_search_response(DOMAIN, body, 1)
            .unwrap_or_else(|e| panic!("search ({context}): {e}"));
        assert_eq!(search.books.len(), 1, "search dropped the book ({context})");
        let history = parse_history_response(DOMAIN, body, 1)
            .unwrap_or_else(|e| panic!("history ({context}): {e}"));
        assert_eq!(
            history.items.len(),
            1,
            "history dropped the book ({context})"
        );
        let saved = parse_saved_books_response(DOMAIN, body, 1)
            .unwrap_or_else(|e| panic!("saved ({context}): {e}"));
        assert_eq!(saved.books.len(), 1, "saved dropped the book ({context})");
        if let Some(k) = key.filter(|k| *k != "id" && *k != "hash") {
            let feed = parse_book_feed_response(DOMAIN, body)
                .unwrap_or_else(|e| panic!("feed ({context}, {k}): {e}"));
            assert_eq!(feed.len(), 1, "feed dropped the book ({context})");
        }
    }

    #[test]
    fn every_known_book_field_is_covered_by_the_fixture() {
        // RawBook 新增字段时，如果忘了更新 full_book()，下面所有“逐字段置 null”的测试就会漏掉它。
        let keys: Vec<String> = serde_json::to_value(RawBook::default())
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        let fixture = full_book();
        for key in keys {
            assert!(fixture.get(&key).is_some(), "full_book() 缺少字段 {key}");
        }
    }

    #[test]
    fn each_book_field_null_on_its_own_keeps_the_book() {
        for key in full_book().as_object().unwrap().keys() {
            assert_book_survives(
                &envelope(book_with(key, Value::Null)),
                &format!("{key}: null"),
                Some(key),
            );
        }
    }

    #[test]
    fn all_book_fields_null_at_once_still_parses() {
        let mut book = full_book();
        for key in full_book().as_object().unwrap().keys() {
            book[key] = Value::Null;
        }
        assert_book_survives(&envelope(book), "all fields null", None);
    }

    #[test]
    fn drifted_types_keep_the_book_for_every_field() {
        for key in full_book().as_object().unwrap().keys() {
            for value in [
                json!(42),
                json!(true),
                json!({"a": 1}),
                json!([1, "x"]),
                json!(-1),
                json!(3.5),
            ] {
                assert_book_survives(
                    &envelope(book_with(key, value.clone())),
                    &format!("{key}: {value}"),
                    Some(key),
                );
            }
        }
    }

    #[test]
    fn a_book_with_null_fields_is_listed_not_dropped() {
        let book = json!({ "id": 7, "hash": "h", "title": "Dune", "author": null, "publisher": null, "year": null, "language": null,
                           "cover": null, "description": null, "extension": "epub", "filesizeString": null, "dl": null });
        let result = parse_search_response(DOMAIN, &envelope(book), 1).unwrap();
        assert_eq!(result.books.len(), 1);
        assert_eq!(result.books[0].name, "Dune");
        assert_eq!(result.books[0].composite_id(), "7:h");
        assert!(result.books[0].publisher.is_empty());
    }

    #[test]
    fn null_envelope_members_mean_empty_not_failure() {
        for body in [
            json!({ "success": 1, "error": null, "books": null, "pagination": null }),
            json!({ "success": 1, "books": null }),
            json!({ "success": 1, "pagination": { "current": null, "total_pages": null } }),
        ] {
            let bytes = body.to_string().into_bytes();
            assert_eq!(
                parse_search_response(DOMAIN, &bytes, 4)
                    .unwrap()
                    .books
                    .len(),
                0,
                "{body}"
            );
            assert!(parse_history_response(DOMAIN, &bytes, 1).is_ok(), "{body}");
            assert!(
                parse_saved_books_response(DOMAIN, &bytes, 1).is_ok(),
                "{body}"
            );
        }
    }

    #[test]
    fn missing_current_page_falls_back_to_the_requested_page_even_when_null() {
        let body = json!({ "success": 1, "books": [], "pagination": { "current": null, "total_pages": "7" } }).to_string().into_bytes();
        let result = parse_search_response(DOMAIN, &body, 4).unwrap();
        assert_eq!(
            (result.page, result.total_pages),
            (4, 7),
            "null 页码回退到请求页；字符串数字照样解析"
        );
    }

    #[test]
    fn one_garbage_entry_does_not_hide_the_rest_of_the_page() {
        let body = json!({ "success": 1, "books": [null, 5, "oops", full_book()] })
            .to_string()
            .into_bytes();
        let result = parse_search_response(DOMAIN, &body, 1).unwrap();
        assert_eq!(result.books.len(), 1);
        assert_eq!(result.books[0].name, "Dune");
    }

    #[test]
    fn rejected_requests_report_the_server_reason_even_if_error_is_null() {
        let body = json!({ "success": 0, "error": null })
            .to_string()
            .into_bytes();
        match parse_search_response(DOMAIN, &body, 1) {
            Err(ClientError::EapiRejected(m)) => assert_eq!(m, "search was rejected"),
            other => panic!("{other:?}"),
        }
        let body = json!({ "success": 0, "error": "Too many requests" })
            .to_string()
            .into_bytes();
        match parse_history_response(DOMAIN, &body, 1) {
            Err(ClientError::EapiRejected(m)) => assert_eq!(m, "Too many requests"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn single_book_response_tolerates_null_book_and_fields() {
        let body = json!({ "success": 1, "book": null })
            .to_string()
            .into_bytes();
        let book = parse_book_response(DOMAIN, &body, "9", "fh").unwrap();
        assert_eq!(
            book.composite_id(),
            "9:fh",
            "整本书为 null：回退到请求时的 id:hash"
        );
        for key in full_book().as_object().unwrap().keys() {
            let body = json!({ "success": 1, "book": book_with(key, Value::Null) })
                .to_string()
                .into_bytes();
            assert!(
                parse_book_response(DOMAIN, &body, "9", "fh").is_ok(),
                "book.{key}: null"
            );
        }
    }

    #[test]
    fn profile_tolerates_null_strings_lists_and_flags() {
        let body = json!({ "success": 1, "user": {
            "id": 5, "name": null, "email": null, "kindle_email": null, "isPremium": null, "confirmed": null,
            "donations_active": null, "donations_expire": null, "personalDomains": null,
            "downloads_today": null, "downloads_limit": null, "dailyDownloadsCount": null, "dailyDownloadLimit": null
        }}).to_string().into_bytes();
        let profile = parse_profile_response(&body).unwrap();
        assert!(profile.name.is_empty() && profile.personal_domains.is_empty());
        assert!(
            !profile.quota_known,
            "额度字段全是 null：不能显示成“已用完”"
        );
    }

    #[test]
    fn profile_domains_list_skips_null_entries() {
        let body = json!({ "success": 1, "user": { "personalDomains": ["a.example", null, "", "b.example"] } }).to_string().into_bytes();
        assert_eq!(
            parse_profile_response(&body).unwrap().personal_domains,
            vec!["a.example", "b.example"]
        );
    }

    #[test]
    fn login_falls_back_to_the_second_key_name_when_the_first_is_null() {
        let body = json!({ "success": 1, "user": { "id": 5, "remix_userkey": null, "remix_user_key": "k" } }).to_string().into_bytes();
        assert_eq!(
            parse_login_response(&body).unwrap(),
            ("5".to_string(), "k".to_string())
        );
        // user 整个是 null：是“缺少凭据”，而不是 JSON 类型错误。
        let body = json!({ "success": 1, "user": null })
            .to_string()
            .into_bytes();
        assert!(
            matches!(parse_login_response(&body), Err(ClientError::LoginFailed(m)) if m.contains("remix credentials"))
        );
    }

    #[test]
    fn file_link_picks_the_first_non_null_non_empty_candidate() {
        let cases = [
            (
                json!({ "success": 1, "file": null, "downloadLink": null, "url": null, "link": "/dl/x" }),
                "/dl/x",
            ),
            (
                json!({ "success": 1, "file": { "downloadLink": null }, "url": "https://cdn.example/x" }),
                "https://cdn.example/x",
            ),
            (
                json!({ "success": 1, "file": { "downloadLink": "https://cdn.example/f" }, "url": "https://cdn.example/u" }),
                "https://cdn.example/f",
            ),
            (json!({ "success": 1, "downloadLink": "", "url": "u" }), "u"),
        ];
        for (body, want) in cases {
            assert_eq!(
                parse_file_link_response(body.to_string().as_bytes()).unwrap(),
                want,
                "{body}"
            );
        }
    }

    #[test]
    fn file_link_reports_a_clear_error_when_nothing_usable_is_returned() {
        let body = json!({ "success": 1, "file": null, "url": null }).to_string();
        assert!(
            matches!(parse_file_link_response(body.as_bytes()), Err(ClientError::DownloadFailed(m)) if m.contains("no file link"))
        );
        let body = json!({ "success": 0, "error": null }).to_string();
        assert!(
            matches!(parse_file_link_response(body.as_bytes()), Err(ClientError::EapiRejected(m)) if m == "file request was rejected")
        );
    }

    #[test]
    fn lenient_helpers_handle_edge_values() {
        #[derive(Deserialize)]
        struct T {
            #[serde(default, deserialize_with = "crate::lenient::uint")]
            n: u32,
        }
        for (json, want) in [
            (r#"{"n": null}"#, 0),
            (r#"{"n": "12"}"#, 12),
            (r#"{"n": 12.9}"#, 12),
            (r#"{"n": -3}"#, 0),
            (r#"{"n": 99999999999}"#, u32::MAX),
            (r#"{"n": "x"}"#, 0),
            (r#"{}"#, 0),
        ] {
            assert_eq!(serde_json::from_str::<T>(json).unwrap().n, want, "{json}");
        }
    }
}
