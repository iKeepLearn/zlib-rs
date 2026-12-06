//! 腾讯云 COS（对象存储）上传与签名。对应 Go 版本 `internal/weread/cos.go`。

use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::Deserialize;

use crate::device::{COS_HOST_SUFFIX, hmac_sha1_hex, sha1_hex};
use crate::errors::{Result, WeReadError};

/// 腾讯云 COS 桶名的形状（name-appid）。校验它可以防止服务端返回的桶名
/// 把上传引导到别的主机。
static COS_BUCKET_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,62}$").unwrap());

/// 从 COS 的 XML 错误体里提取 `<Code>`。
static COS_ERROR_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<Code>([A-Za-z]{1,64})</Code>").unwrap());

#[derive(Debug, Clone, Deserialize)]
pub struct CosCredentials {
    #[serde(rename = "TmpSecretId")]
    pub tmp_secret_id: String,
    #[serde(rename = "TmpSecretKey")]
    pub tmp_secret_key: String,
    #[serde(rename = "Token")]
    pub token: String,
}

/// 上传与通知步骤需要的信息。
#[derive(Debug, Clone)]
pub struct UploadCredential {
    pub bucket: String,
    pub key: String,
    pub object_name: String,
    pub creds: CosCredentials,
    pub expires: i64,
}

pub fn validate_bucket(bucket: &str) -> bool {
    COS_BUCKET_RE.is_match(bucket)
}

pub fn default_cos_url(bucket: &str, key: &str) -> String {
    format!("https://{bucket}{COS_HOST_SUFFIX}/{key}")
}

/// 用一次签名的 PUT 上传 `body` 到凭证对应的对象。单次 PUT 能接受远超
/// `MAX_IMPORT_SIZE` 的对象，不需要分段上传。
pub async fn put_cos(
    http: &reqwest::Client,
    cos_url: impl Fn(&str, &str) -> String,
    cred: &UploadCredential,
    body: Vec<u8>,
) -> Result<()> {
    let size = body.len() as u64;
    let url = cos_url(&cred.bucket, &cred.key);
    let host = reqwest::Url::parse(&url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_default();

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let (start, mut end) = (now - 60, now + 3600);
    if cred.expires > now && cred.expires < end {
        end = cred.expires;
    }

    let mut headers = std::collections::BTreeMap::new();
    headers.insert("content-length".to_string(), size.to_string());
    headers.insert("host".to_string(), host);

    let authorization = cos_authorization(
        &cred.creds.tmp_secret_id,
        &cred.creds.tmp_secret_key,
        "PUT",
        &format!("/{}", cred.key),
        &headers,
        start,
        end,
    );

    let resp = http
        .put(&url)
        .header("Content-Type", "application/octet-stream")
        .header("x-cos-security-token", &cred.creds.token)
        .header("Authorization", authorization)
        .header("Content-Length", size)
        .body(body)
        .send()
        .await?;

    if resp.status().is_success() {
        return Ok(());
    }

    let status = resp.status().as_u16();
    let raw = resp.bytes().await.unwrap_or_default();
    let raw = &raw[..raw.len().min(4096)];
    let mut msg = format!("COS upload failed (HTTP {status})");
    if let Some(caps) = COS_ERROR_CODE_RE.captures(&String::from_utf8_lossy(raw)) {
        msg.push_str(": ");
        msg.push_str(&caps[1]);
    }
    Err(WeReadError::Other(msg))
}

/// 构造腾讯云 COS XML API 请求签名（q-sign-algorithm=sha1）。`path` 是未
/// 转义的对象路径；`headers` 是参与签名的 header，名字须为小写。不对任何
/// 查询参数签名。
pub fn cos_authorization(
    secret_id: &str,
    secret_key: &str,
    method: &str,
    path: &str,
    headers: &std::collections::BTreeMap<String, String>,
    start: i64,
    end: i64,
) -> String {
    let key_time = format!("{start};{end}");
    // BTreeMap 按键排序遍历，天然等价于 Go 版本里对 header 名字排序这一步。
    let names: Vec<&String> = headers.keys().collect();
    let pairs: Vec<String> = names
        .iter()
        .map(|name| format!("{}={}", cos_escape(name), cos_escape(&headers[*name])))
        .collect();
    let http_string = format!(
        "{}\n{}\n\n{}\n",
        method.to_lowercase(),
        path,
        pairs.join("&")
    );
    let string_to_sign = format!("sha1\n{key_time}\n{}\n", sha1_hex(&http_string));
    let sign_key = hmac_sha1_hex(secret_key, &key_time);
    let signature = hmac_sha1_hex(&sign_key, &string_to_sign);

    let header_list: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    [
        "q-sign-algorithm=sha1".to_string(),
        format!("q-ak={secret_id}"),
        format!("q-sign-time={key_time}"),
        format!("q-key-time={key_time}"),
        format!("q-header-list={}", header_list.join(";")),
        "q-url-param-list=".to_string(),
        format!("q-signature={signature}"),
    ]
    .join("&")
}

/// RFC 3986 百分号编码，COS 签名要求这种形式（空格编码为 `%20` 而不是 `+`）。
fn cos_escape(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else {
                let mut buf = [0u8; 4];
                let bytes = c.encode_utf8(&mut buf).as_bytes();
                bytes
                    .iter()
                    .map(|b| format!("%{b:02X}"))
                    .collect::<String>()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_bucket_accepts_typical_shape() {
        assert!(validate_bucket("mybucket-1234567890"));
    }

    #[test]
    fn validate_bucket_rejects_uppercase() {
        assert!(!validate_bucket("MyBucket-123"));
    }

    #[test]
    fn default_cos_url_builds_expected_host_and_path() {
        assert_eq!(
            default_cos_url("mybucket-123", "path/to/file.epub"),
            "https://mybucket-123.cos.accelerate.myqcloud.com/path/to/file.epub"
        );
    }

    #[test]
    fn cos_authorization_is_deterministic_and_well_formed() {
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("content-length".to_string(), "100".to_string());
        headers.insert("host".to_string(), "example.com".to_string());
        let sig1 = cos_authorization(
            "AKID",
            "SECRET",
            "PUT",
            "/path/to/obj",
            &headers,
            1000,
            2000,
        );
        let sig2 = cos_authorization(
            "AKID",
            "SECRET",
            "PUT",
            "/path/to/obj",
            &headers,
            1000,
            2000,
        );
        assert_eq!(sig1, sig2);
        assert!(sig1.contains("q-sign-algorithm=sha1"));
        assert!(sig1.contains("q-ak=AKID"));
        assert!(sig1.contains("q-header-list=content-length;host"));
    }

    #[test]
    fn cos_authorization_matches_go_test_vector() {
        // 直接对照 Go 版本 `TestCOSAuthorizationFormat` 里的固定向量，逐字节
        // 核实整条签名算法（转小写方法名、路径不转义、header 按字典序
        // 排列并用 `cos_escape` 编码、两层 HMAC-SHA1）都保持一致。
        let mut headers = std::collections::BTreeMap::new();
        headers.insert(
            "host".to_string(),
            "b-1.cos.accelerate.myqcloud.com".to_string(),
        );
        headers.insert("content-length".to_string(), "13".to_string());
        let got = cos_authorization(
            "AKIDexample",
            "secret",
            "PUT",
            "/a b.epub",
            &headers,
            100,
            200,
        );

        let http_string =
            "put\n/a b.epub\n\ncontent-length=13&host=b-1.cos.accelerate.myqcloud.com\n";
        let string_to_sign = format!("sha1\n100;200\n{}\n", sha1_hex(http_string));
        let sign_key = hmac_sha1_hex("secret", "100;200");
        let signature = hmac_sha1_hex(&sign_key, &string_to_sign);
        let want = format!(
            "q-sign-algorithm=sha1&q-ak=AKIDexample&q-sign-time=100;200&q-key-time=100;200\
             &q-header-list=content-length;host&q-url-param-list=&q-signature={signature}"
        );
        assert_eq!(got, want);
    }

    #[test]
    fn cos_escape_encodes_space_as_percent_20() {
        assert_eq!(cos_escape("a b"), "a%20b");
    }

    #[test]
    fn cos_escape_matches_go_test_vector() {
        // Go 版本 `TestCOSAuthorizationFormat` 里的第二个断言。
        assert_eq!(cos_escape("a b+c/"), "a%20b%2Bc%2F");
    }
}
