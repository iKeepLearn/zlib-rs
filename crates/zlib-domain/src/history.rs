//! 下载历史：条目与分页结果。对应 Go 版本 `internal/zlib/model.go`。

use serde::{Deserialize, Serialize};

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
