//! 书籍：`Book` 模型、`id:hash` 引用（`BookRef`）的解析与校验。
//!
//! 对应 Go 版本 `internal/zlib/model.go` 的 `Book`，以及 `eapi.go` 里的
//! `parseEAPIBookRef` / 历史删除的数字 ID 校验。
//!
//! 这些是 EAPI 原始响应映射之后的"干净"类型——调用方（zlib-app / 前端）
//! 只接触这些类型，不接触适配器里原始的、字段类型不确定的信封结构。

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::errors::DomainError;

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

/// 一个已通过格式校验的 `id:hash` 书籍引用。
///
/// 字段私有：只能通过 [`BookRef::parse`] 得到，所以拿到它的代码不需要再检查
/// "id 和 hash 是不是都非空、有没有多余的冒号"。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BookRef {
    id: String,
    hash: String,
}

impl BookRef {
    /// 解析 `id:hash` 形式的引用，对应 Go 版本的 `parseEAPIBookRef`。
    ///
    /// 前后空白会被去掉；`id`、`hash` 都必须非空，且 `hash` 里不能再有冒号。
    pub fn parse(raw: &str) -> Result<BookRef, DomainError> {
        let trimmed = raw.trim();
        let Some((id, hash)) = trimmed.split_once(':') else {
            return Err(DomainError::InvalidBookRef);
        };
        if id.is_empty() || hash.is_empty() || hash.contains(':') {
            return Err(DomainError::InvalidBookRef);
        }
        Ok(BookRef {
            id: id.to_string(),
            hash: hash.to_string(),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }
}

impl fmt::Display for BookRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.id, self.hash)
    }
}

/// 从一个书籍引用里提取纯数字 ID，对应 Go 版本 `DeleteDownloadHistoryContext`
/// 里的校验：`raw` 可以是裸 ID 或 `id:hash`，但 `:` 前的部分必须全是数字字符——
/// 历史记录的删除端点只接受数字 ID，拒绝任何非数字字符而不是静默截断，
/// 避免把一个格式错误的引用悄悄发给服务端。
pub fn parse_numeric_book_id(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    let id = trimmed.split_once(':').map(|(id, _)| id).unwrap_or(trimmed);
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(DomainError::NonNumericBookId);
    }
    Ok(id.to_string())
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

    #[test]
    fn composite_id_output_is_a_valid_book_ref() {
        // `Book::composite_id` 产出的东西必须能被 `BookRef::parse` 接受：
        // 两边对"什么是合法引用"的理解不能分叉。
        let book = Book {
            id: "12345".to_string(),
            hash: "abcdef".to_string(),
            ..Default::default()
        };
        let parsed = BookRef::parse(&book.composite_id()).unwrap();
        assert_eq!(parsed.id(), "12345");
        assert_eq!(parsed.hash(), "abcdef");
    }

    #[test]
    fn parses_valid_book_ref() {
        let r = BookRef::parse("12345:abcd1234").unwrap();
        assert_eq!(r.id(), "12345");
        assert_eq!(r.hash(), "abcd1234");
    }

    #[test]
    fn book_ref_ignores_surrounding_whitespace_and_displays_canonically() {
        let r = BookRef::parse("  12345:abcd1234\n").unwrap();
        assert_eq!(r.to_string(), "12345:abcd1234");
    }

    #[test]
    fn rejects_malformed_book_refs() {
        for bad in [
            "",
            "12345",       // 没有冒号
            "12345:ab:cd", // 多余的冒号
            ":abcd",       // id 为空
            "12345:",      // hash 为空
            ":",           // 两边都空
            "   ",         // 只有空白
        ] {
            assert_eq!(
                BookRef::parse(bad),
                Err(DomainError::InvalidBookRef),
                "{bad:?}"
            );
        }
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
    fn numeric_book_id_ignores_surrounding_whitespace() {
        assert_eq!(parse_numeric_book_id("  12345 ").unwrap(), "12345");
    }

    #[test]
    fn rejects_non_numeric_book_id() {
        for bad in ["abc123", "", "12a45", "-1", "12.5", ":hash", "١٢٣"] {
            assert_eq!(
                parse_numeric_book_id(bad),
                Err(DomainError::NonNumericBookId),
                "{bad:?}"
            );
        }
    }
}
