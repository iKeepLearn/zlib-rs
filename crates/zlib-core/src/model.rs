//! 领域模型，对应 Go 版本 `internal/zlib/model.go`。
//!
//! 这些是 EAPI 原始响应映射之后的"干净"类型——调用方（zlib-app/zlib-cli）
//! 只接触这些类型，不接触 `eapi.rs` 里原始的、字段类型不确定的信封结构。

use serde::{Deserialize, Serialize};

/// 对应 Go 版本的 `Book`。`id` 字段在序列化时会被重写成 `id:hash` 形式
/// （见 `Book::composite_id`），对应 Go 版本 `Book.MarshalJSON` 的用途：
/// 任何打印书籍列表的命令都不会漏掉 hash，导致用户拿着裸 ID 调用
/// `zlib download` 却缺少必需的 `:hash` 部分。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Book {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hash: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isbn: String,
    #[serde(default, skip_serializing_if = "String::is_empty", rename = "isbn_10")]
    pub isbn10: String,
    #[serde(default, skip_serializing_if = "String::is_empty", rename = "isbn_13")]
    pub isbn13: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cover: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub year: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub extension: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub size: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rating: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub quality: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub categories: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub edition: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pages: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        rename = "download_url"
    )]
    pub download_url: String,
}

impl Book {
    /// `id:hash` 组合引用，供 `zlib download <book-id>` 使用。对应 Go 版本
    /// `Book.MarshalJSON` 里 "打印时把 hash 拼进 id" 的行为，但在 Rust 里
    /// 做成一个显式方法而不是重载序列化逻辑，调用意图更清楚。
    pub fn composite_id(&self) -> String {
        if self.id.is_empty() || self.hash.is_empty() || self.id.contains(':') {
            return self.id.clone();
        }
        format!("{}:{}", self.id, self.hash)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchResult {
    pub books: Vec<Book>,
    pub page: u32,
    pub total_pages: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadLimit {
    pub daily_amount: i64,
    pub daily_allowed: i64,
    pub daily_remaining: i64,
}

/// 对应 `UserProfile`：刻意不包含任何认证凭证字段。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserProfile {
    #[serde(flatten)]
    pub download_limit: DownloadLimit,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub email: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        rename = "kindle_email"
    )]
    pub kindle_email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "donations_active"
    )]
    pub donations_active: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        rename = "donations_expire"
    )]
    pub donations_expire: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        rename = "personal_domains"
    )]
    pub personal_domains: Vec<String>,
    /// 对应 Go 版本的 `QuotaKnown`：MCP 工具描述里特别提醒"只有这个字段为真
    /// 且 daily_remaining 为 0 时才能认为配额耗尽"，避免调用方在字段缺失时
    /// 把 0 误判为"配额已用完"。
    #[serde(rename = "quota_known")]
    pub quota_known: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadHistoryItem {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hash: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    pub url: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        rename = "download_url"
    )]
    pub download_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub extension: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub size: String,
    pub date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isbn: String,
    #[serde(default, skip_serializing_if = "String::is_empty", rename = "isbn_10")]
    pub isbn10: String,
    #[serde(default, skip_serializing_if = "String::is_empty", rename = "isbn_13")]
    pub isbn13: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadHistoryResult {
    pub items: Vec<DownloadHistoryItem>,
    pub page: u32,
    pub total_pages: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_id_joins_id_and_hash() {
        let book = Book {
            id: "12345".to_string(),
            hash: "abcdef".to_string(),
            ..Default::default()
        };
        assert_eq!(book.composite_id(), "12345:abcdef");
    }

    #[test]
    fn composite_id_leaves_existing_colon_alone() {
        let book = Book {
            id: "12345:abcdef".to_string(),
            hash: "abcdef".to_string(),
            ..Default::default()
        };
        assert_eq!(book.composite_id(), "12345:abcdef");
    }

    #[test]
    fn composite_id_without_hash_returns_bare_id() {
        let book = Book {
            id: "12345".to_string(),
            ..Default::default()
        };
        assert_eq!(book.composite_id(), "12345");
    }
}
