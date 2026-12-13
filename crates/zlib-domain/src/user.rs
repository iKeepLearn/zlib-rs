//! 用户资料与每日下载配额。对应 Go 版本 `internal/zlib/model.go`。

use serde::{Deserialize, Serialize};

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
