//! GitHub Release 适配器：查询最新发布、下载发布资产。
//!
//! 对应 `zlib update` 的网络部分。版本比较、校验和验证、解压与替换可执行文件在
//! `zlib-app` 的 `update_service`；这里只负责把 GitHub API 的响应和发布资产字节取回来，
//! 并把 HTTP / JSON 失败包成 [`ReleaseError`]。代理由调用方显式传入（与 Z-Library 客户端
//! 一样，这个 crate 不读任何环境变量）。

use std::time::Duration;

use futures::StreamExt;
use reqwest::header::ACCEPT;
use reqwest::{Client as HttpClient, Response, redirect::Policy};
use serde::Deserialize;

/// GitHub API 的发布元数据上限。最新发布的 JSON 通常只有几 KB。
const MAX_RELEASE_JSON: usize = 1 << 20;
/// 错误响应正文只保留一小段，避免把一整页 HTML 当错误消息打印出来。
const MAX_ERROR_BODY: usize = 16 << 10;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIRECTS: usize = 10;

/// 查询/下载 GitHub Release 时的错误。
///
/// 这些错误只由 `zlib-app` 的更新用例转换成面向用户的 `AppError::Update`；前端
/// 不需要认识这个类型，也不应该把 GitHub 的更新失败误当成 Z-Library 的 `RemoteError`。
#[derive(thiserror::Error, Debug)]
pub enum ReleaseError {
    #[error("could not reach GitHub: {0}")]
    Network(#[from] reqwest::Error),

    #[error("GitHub returned HTTP {status} at {url}{detail}")]
    HttpStatus {
        status: u16,
        url: String,
        /// 以 `: ` 开头的简短说明（从 GitHub 的 `message` 字段提取），没有时为空。
        detail: String,
    },

    #[error("{what} is larger than the {limit}-byte limit")]
    TooLarge { what: String, limit: usize },

    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// GitHub API 返回的一个 release（这里只保留更新需要的字段）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Release {
    /// tag 名，例如 `v0.3.1`。
    pub tag_name: String,
    /// 发布附带的资产（各平台压缩包和 `SHA256SUMS.txt`）。
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

impl Release {
    /// 按文件名查找资产。
    pub fn asset_named(&self, name: &str) -> Option<&ReleaseAsset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

/// Release 里的一个资产。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    /// 浏览器可直接下载的地址（`browser_download_url`）。
    #[serde(rename = "browser_download_url")]
    pub url: String,
}

/// GitHub Release 的 HTTP 客户端。
pub struct ReleaseClient {
    http: HttpClient,
}

impl ReleaseClient {
    /// 构造客户端。`proxy` 是用户显式配置的代理（`ZLIB_PROXY`）；环境里的标准代理变量
    /// 仍由 reqwest 自己处理，和 Z-Library 客户端的行为一致。
    pub fn new(proxy: Option<&str>) -> Result<Self, ReleaseError> {
        let mut builder = HttpClient::builder()
            .user_agent(format!(
                "zlib/{} (+https://github.com/iKeepLearn/zlib-rs)",
                crate::VERSION
            ))
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(Policy::limited(MAX_REDIRECTS));

        if let Some(proxy_url) = proxy {
            builder = builder.proxy(reqwest::Proxy::all(proxy_url)?);
        }

        Ok(Self {
            http: builder.build()?,
        })
    }

    /// 查询 `api_url` 指向的最新 release（通常是 GitHub 的 `/releases/latest`）。
    pub async fn latest(&self, api_url: &str) -> Result<Release, ReleaseError> {
        let response = self
            .http
            .get(api_url)
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await?;
        let response = check_status(response).await?;
        let body = read_limited(response, MAX_RELEASE_JSON, "release metadata").await?;
        Ok(serde_json::from_slice(&body)?)
    }

    /// 下载一个发布资产，超过 `max_bytes` 时直接拒绝。
    pub async fn download(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, ReleaseError> {
        let response = self.http.get(url).send().await?;
        let response = check_status(response).await?;
        read_limited(response, max_bytes, "release asset").await
    }
}

async fn check_status(response: Response) -> Result<Response, ReleaseError> {
    if response.status().is_success() {
        return Ok(response);
    }

    let status = response.status().as_u16();
    let url = response.url().to_string();
    let body = read_limited(response, MAX_ERROR_BODY, "error response")
        .await
        .unwrap_or_default();
    let message = error_message(&body);
    let detail = if message.is_empty() {
        String::new()
    } else {
        format!(": {message}")
    };
    Err(ReleaseError::HttpStatus {
        status,
        url,
        detail,
    })
}

/// GitHub 的错误响应通常是 `{"message": "..."}`；不是 JSON 时退回正文文本。
fn error_message(body: &[u8]) -> String {
    let message = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(|message| message.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned());
    let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(300).collect()
}

async fn read_limited(
    response: Response,
    max_bytes: usize,
    what: &str,
) -> Result<Vec<u8>, ReleaseError> {
    if let Some(length) = response.content_length()
        && length > max_bytes as u64
    {
        return Err(ReleaseError::TooLarge {
            what: what.to_string(),
            limit: max_bytes,
        });
    }

    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ReleaseError::TooLarge {
                what: what.to_string(),
                limit: max_bytes,
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_fields_the_updater_needs() {
        let release: Release = serde_json::from_str(
            r#"{
                "tag_name": "v0.3.1",
                "name": "v0.3.1",
                "draft": false,
                "assets": [
                    {
                        "name": "SHA256SUMS.txt",
                        "browser_download_url": "https://example.test/SHA256SUMS.txt"
                    },
                    {
                        "name": "zlib-v0.3.1-x86_64-unknown-linux-musl.tar.gz",
                        "browser_download_url": "https://example.test/zlib.tar.gz"
                    }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(release.tag_name, "v0.3.1");
        assert_eq!(release.assets.len(), 2);
        let asset = release
            .asset_named("zlib-v0.3.1-x86_64-unknown-linux-musl.tar.gz")
            .unwrap();
        assert_eq!(asset.url, "https://example.test/zlib.tar.gz");
        assert!(release.asset_named("missing").is_none());
    }

    #[test]
    fn error_messages_prefer_the_github_message_field() {
        let json = br#"{"message":"API rate limit exceeded for 1.2.3.4","documentation_url":"https://docs.github.com"}"#;
        assert_eq!(error_message(json), "API rate limit exceeded for 1.2.3.4");

        let html = b"<html>\n  <body>Bad gateway</body>\n</html>";
        assert_eq!(
            error_message(html),
            "<html> <body>Bad gateway</body> </html>"
        );
    }
}
