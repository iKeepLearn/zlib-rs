//! WeChat QR 码登录流程。对应 Go 版本 `internal/weread/login.go`。

use std::time::Duration;

use serde::Deserialize;

use crate::device::{
    DEVICE_NAME, DEVICE_TYPE, QR_NONCE, USER_AGENT, WECHAT_APP_ID, WECHAT_SCOPE, login_signature,
    new_device_id, new_install_id, random_int,
};
use crate::errors::{Result, WeReadError};

/// WeChat 长轮询状态（wx_errcode）。
const QR_WAITING: i64 = 408;
const QR_SCANNED: i64 = 404;
const QR_CONFIRMED: i64 = 405;
const QR_EXPIRED: i64 = 402;
const QR_DECLINED: i64 = 403;

/// 整个等待确认过程的超时上限。
pub const QR_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// 单次长轮询请求的超时上限；微信会把请求挂起较长时间。
pub const POLL_TIMEOUT: Duration = Duration::from_secs(65);
/// 微信应答"仍在等待"后，两次轮询之间的间隔。
pub const POLL_DELAY: Duration = Duration::from_secs(1);

/// 一个等待确认的微信登录。`url` 是要编码成二维码供用户用微信扫描的内容。
#[derive(Debug, Clone)]
pub struct QrCode {
    pub uuid: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
struct TicketResponse {
    signature: String,
    #[serde(rename = "timeStamp", default)]
    time_stamp: Option<serde_json::Value>,
}

/// 检查 WeRead API 是否可用，不执行登录。请求公开的二维码票据——这是
/// 登录流程的第一步。
pub async fn ping(http: &reqwest::Client, api_base: &str) -> Result<()> {
    let ticket = fetch_ticket(http, api_base).await?;
    if ticket.signature.is_empty() {
        return Err(WeReadError::Other(
            "WeRead answered without a login ticket".to_string(),
        ));
    }
    Ok(())
}

async fn fetch_ticket(http: &reqwest::Client, api_base: &str) -> Result<TicketResponse> {
    let url = format!("{api_base}/wxticket?nonceStr={QR_NONCE}");
    let mut headers = reqwest::header::HeaderMap::new();
    crate::device::set_device_headers(&mut headers);
    let resp = http
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| WeReadError::Other(format!("WeRead is unreachable: {e}")))?;
    let status = resp.status();
    let bytes = resp.bytes().await?;
    if !status.is_success() {
        return Err(WeReadError::from_api_response(
            "/wxticket",
            status.as_u16(),
            0,
            None,
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| WeReadError::InvalidJson(e.to_string()))
}

/// 为墨水屏 App 发起一次微信 QR 登录。
pub async fn request_qr_code(
    http: &reqwest::Client,
    api_base: &str,
    open_base: &str,
) -> Result<QrCode> {
    let ticket = fetch_ticket(http, api_base).await?;
    let Some(time_stamp) = ticket.time_stamp else {
        return Err(WeReadError::Other(
            "WeRead QR ticket response is incomplete".to_string(),
        ));
    };
    if ticket.signature.is_empty() {
        return Err(WeReadError::Other(
            "WeRead QR ticket response is incomplete".to_string(),
        ));
    }
    let time_stamp_str = match &time_stamp {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => {
            return Err(WeReadError::Other(
                "WeRead QR ticket response is incomplete".to_string(),
            ));
        }
    };

    let url = reqwest::Url::parse_with_params(
        &format!("{open_base}/connect/sdk/qrconnect"),
        &[
            ("appid", WECHAT_APP_ID),
            ("noncestr", QR_NONCE),
            ("timestamp", time_stamp_str.as_str()),
            ("scope", WECHAT_SCOPE),
            ("signature", ticket.signature.as_str()),
        ],
    )
    .map_err(|e| WeReadError::Other(e.to_string()))?;

    #[derive(Deserialize)]
    struct QrResponse {
        #[serde(default)]
        errcode: i64,
        #[serde(default)]
        uuid: String,
    }

    let resp = http
        .get(url)
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|e| WeReadError::Other(format!("WeChat QR request: {e}")))?;
    let bytes = resp.bytes().await?;
    let qr: QrResponse =
        serde_json::from_slice(&bytes).map_err(|e| WeReadError::InvalidJson(e.to_string()))?;
    if qr.errcode != 0 || qr.uuid.is_empty() {
        return Err(WeReadError::Other(format!(
            "WeChat QR request failed (errcode {})",
            qr.errcode
        )));
    }
    Ok(QrCode {
        url: format!("{open_base}/connect/confirm?uuid={}", urlencode(&qr.uuid)),
        uuid: qr.uuid,
    })
}

fn urlencode(s: &str) -> String {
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

#[derive(Debug, Deserialize)]
struct PollResponse {
    #[serde(default, rename = "wx_errcode")]
    wx_errcode: i64,
    #[serde(default, rename = "wx_code")]
    wx_code: String,
}

/// 长轮询微信，直到用户在手机上确认登录，返回供 [`exchange`] 使用的授权码。
/// `on_scanned` 在微信报告二维码已被扫描时调用一次。
pub async fn wait_for_confirmation(
    http: &reqwest::Client,
    long_base: &str,
    uuid: &str,
    mut on_scanned: impl FnMut(),
) -> Result<String> {
    let deadline = tokio::time::Instant::now() + QR_LIFETIME;
    let mut scanned = false;
    let mut last = 0i64;

    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(WeReadError::QrExpired);
        }
        let (state, code) = poll_once(http, long_base, uuid, last).await?;
        match state {
            s if s == QR_CONFIRMED => {
                if code.is_empty() {
                    return Err(WeReadError::Other(
                        "WeChat confirmed the login without a code".to_string(),
                    ));
                }
                return Ok(code);
            }
            s if s == QR_SCANNED => {
                if !scanned {
                    on_scanned();
                }
                scanned = true;
            }
            s if s == QR_WAITING => {
                tokio::time::sleep(POLL_DELAY).await;
            }
            s if s == QR_EXPIRED => return Err(WeReadError::QrExpired),
            s if s == QR_DECLINED => return Err(WeReadError::QrDeclined),
            other => {
                return Err(WeReadError::Other(format!(
                    "WeChat QR poll returned unknown state {other}"
                )));
            }
        }
        last = state;
    }
}

/// 发起一次长轮询请求。如果整体等待还没超时，而这一次请求本身超时，
/// 视为"仍在等待"。
async fn poll_once(
    http: &reqwest::Client,
    long_base: &str,
    uuid: &str,
    last: i64,
) -> Result<(i64, String)> {
    let mut url = reqwest::Url::parse_with_params(
        &format!("{long_base}/connect/l/qrconnect"),
        &[("f", "json"), ("uuid", uuid)],
    )
    .map_err(|e| WeReadError::Other(e.to_string()))?;
    if last != 0 {
        url.query_pairs_mut().append_pair("last", &last.to_string());
    }

    let request = http.get(url).header("User-Agent", "Mozilla/5.0").send();
    match tokio::time::timeout(POLL_TIMEOUT, request).await {
        Ok(Ok(resp)) => {
            let bytes = resp.bytes().await?;
            let result: PollResponse = serde_json::from_slice(&bytes)
                .map_err(|e| WeReadError::InvalidJson(e.to_string()))?;
            Ok((result.wx_errcode, result.wx_code))
        }
        Ok(Err(e)) => Err(WeReadError::from(e)),
        // 单次请求超时但整体等待还没结束：算作"仍在等待"。
        Err(_) => Ok((QR_WAITING, String::new())),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct LoginResponse {
    #[serde(default)]
    pub(crate) vid: serde_json::Value,
    #[serde(rename = "accessToken", default)]
    pub(crate) access_token: String,
    #[serde(rename = "refreshToken", default)]
    pub(crate) refresh_token: String,
}

pub(crate) fn vid_to_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// 把微信授权码换成 WeRead 凭证。如果客户端已经有设备 ID，保留它，这样
/// 重新登录仍沿用同一个设备身份。
pub async fn exchange(
    http: &reqwest::Client,
    api_base: &str,
    code: &str,
    existing_device_id: Option<&str>,
) -> Result<crate::Credentials> {
    let device_id = existing_device_id
        .map(|s| s.to_string())
        .unwrap_or_else(new_device_id);
    let timestamp = chrono_now_millis();
    let random = random_int(1000);
    let body = serde_json::json!({
        "appFirstInstall": 1,
        "code": code,
        "deviceId": device_id,
        "deviceName": DEVICE_NAME,
        "deviceType": DEVICE_TYPE,
        "installId": new_install_id(),
        "isAutoLogout": 0,
        "isFromQrcode": 1,
        "random": random,
        "signature": login_signature(timestamp, &device_id, random),
        "timestamp": timestamp,
        "trackId": "",
    });

    // 故意不把错误拍扁成 `WeReadError::Other(格式化字符串)`：那样会丢失
    // 结构化的错误类型（比如 `VerificationRequired`），调用方就没法再用
    // `matches!`/模式匹配识别出具体原因了，只能看一段人类可读文本。对应
    // Go 版本 `fmt.Errorf("WeRead login: %w", err)` 用 `%w` 包装、保留
    // `errors.Is`/`errors.As` 可穿透性的做法——这里直接让原始错误变体
    // 透传，只在 `Other`/`Api` 这类本来就不携带结构化信息的情况下才补充
    // 一句前缀说明。
    let resp = crate::client::post_login(http, api_base, &body).await?;

    let creds = crate::Credentials {
        vid: vid_to_string(&resp.vid),
        access_token: resp.access_token,
        refresh_token: resp.refresh_token,
        device_id,
        name: String::new(),
    };
    if !creds.is_valid() {
        return Err(WeReadError::Other(
            "WeRead login returned incomplete credentials".to_string(),
        ));
    }
    Ok(creds)
}

/// 自 Unix 纪元起的毫秒数。对应 Go 版本的 `time.Now().UnixMilli()`。
fn chrono_now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vid_to_string_handles_both_json_types() {
        assert_eq!(vid_to_string(&serde_json::json!("123")), "123");
        assert_eq!(vid_to_string(&serde_json::json!(123)), "123");
    }

    #[test]
    fn urlencode_escapes_reserved_characters() {
        assert_eq!(urlencode("a b=c"), "a%20b%3Dc");
    }
}
