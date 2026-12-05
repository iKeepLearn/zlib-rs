//! WeRead 客户端核心：凭证管理、认证请求、token 刷新。对应 Go 版本
//! `internal/weread/client.go`。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::device::{
    DEFAULT_API_BASE, DEFAULT_LONG_BASE, DEFAULT_OPEN_BASE, DEVICE_NAME, DEVICE_TYPE,
    login_signature, random_int, set_device_headers,
};
use crate::errors::{Result, WeReadError};
use crate::login::{LoginResponse, vid_to_string};

/// 单次响应体读取上限，约束每一个来自 WeRead 或微信的 JSON 响应体。
pub const MAX_RESPONSE_BYTES: usize = 1 << 20;

const ERR_CODE_SESSION_EXPIRED: i64 = -2012;
/// WeRead 不再接受这组凭证时，服务端用这个错误码表达"认证失败"。
const ERR_CODE_AUTH_FAILED: i64 = -2013;
const ERR_CODE_VERIFICATION: i64 = -2041;
type CosUrl = Arc<dyn Fn(&str, &str) -> String + Send + Sync>;
/// 标识一次 WeRead 登录。`refresh_token`/`device_id` 是长期有效的；
/// `access_token` 会在 WeRead 拒绝旧的时按需用它们重新签发。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Credentials {
    pub vid: String,
    #[serde(default)]
    pub access_token: String,
    pub refresh_token: String,
    pub device_id: String,
    /// 账户的 WeRead 昵称，只用于展示；是清洗过的服务端文本，可能为空。
    #[serde(default)]
    pub name: String,
}

impl Credentials {
    /// 是否持有足够的信息去签发一个 access token。
    pub fn is_valid(&self) -> bool {
        !self.vid.is_empty() && !self.refresh_token.is_empty() && !self.device_id.is_empty()
    }
}

/// 持久化凭证变化的回调（WeRead 轮换 token 时会调用）。
pub type CredentialsSaver = Arc<dyn Fn(Credentials) -> Result<()> + Send + Sync>;

struct SharedState {
    creds: Credentials,
}

/// 以墨水屏 App 的身份与 WeRead 通信的客户端。可安全并发使用。
pub struct Client {
    http: reqwest::Client,
    api_base: String,
    open_base: String,
    long_base: String,
    cos_url: CosUrl,
    state: Mutex<SharedState>,
    save: Option<CredentialsSaver>,
}

impl Client {
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// 返回当前凭证（包含任何已发生的轮换）。
    pub async fn credentials(&self) -> Credentials {
        self.state.lock().await.creds.clone()
    }

    /// 把昵称存进当前凭证，如果设置了保存回调且昵称确实变化了就调用它。
    /// 返回保存后的昵称（无论是否真的发生了变化）。
    pub(crate) async fn set_credentials_name(&self, name: String) -> Result<String> {
        let mut state = self.state.lock().await;
        if state.creds.name == name {
            return Ok(name);
        }
        state.creds.name = name.clone();
        if let Some(save) = &self.save {
            save(state.creds.clone())?;
        }
        Ok(name)
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub(crate) fn api_base(&self) -> &str {
        &self.api_base
    }

    pub(crate) fn open_base(&self) -> &str {
        &self.open_base
    }

    pub(crate) fn long_base(&self) -> &str {
        &self.long_base
    }

    pub(crate) fn cos_url(&self, bucket: &str, key: &str) -> String {
        (self.cos_url)(bucket, key)
    }

    /// 用微信授权码登录，让这个客户端持有新凭证。已设置的设备 ID 会被
    /// 保留，这样重新登录仍沿用同一个设备身份。
    pub async fn exchange(&self, code: &str) -> Result<Credentials> {
        let existing_device_id = {
            let state = self.state.lock().await;
            if state.creds.device_id.is_empty() {
                None
            } else {
                Some(state.creds.device_id.clone())
            }
        };
        let creds = crate::login::exchange(
            &self.http,
            &self.api_base,
            code,
            existing_device_id.as_deref(),
        )
        .await?;
        self.state.lock().await.creds = creds.clone();
        Ok(creds)
    }

    /// 发起一次带认证的 API 请求并把 JSON 应答解析到 `T`。过期的
    /// access token 会被刷新一次后重试这个请求——因为 WeRead 在真正处理
    /// 请求之前就会拒绝这种请求。
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        // `loop` 而不是 `for attempt in 0..` 配合结尾 `unreachable!()`：
        // 这个循环体的每一条路径都用 `return` 退出函数，用 `loop` 让这一点
        // 在类型层面显而易见（`loop` 本身的类型可以是 `!`，不需要借助一个
        // 放在循环后面、永远执行不到的哨兵语句来说服编译器）。
        let mut attempt = 0u32;
        loop {
            let creds = self.authorize(attempt > 0).await?;
            let mut headers = reqwest::header::HeaderMap::new();
            set_device_headers(&mut headers);
            headers.insert(
                "vid",
                creds.vid.parse().unwrap_or_else(|_| "".parse().unwrap()),
            );
            headers.insert(
                "accessToken",
                creds
                    .access_token
                    .parse()
                    .unwrap_or_else(|_| "".parse().unwrap()),
            );

            let mut request = self
                .http
                .request(method.clone(), format!("{}{}", self.api_base, path));
            // 故意不用 `RequestBuilder::json(...)`：它会在 request builder
            // 内部自己的状态里设置 Content-Type，而我们随后调用
            // `.headers(headers)` 做的是"合并"而不是"替换"（reqwest 的文档
            // 行为：已存在的 header 会被追加而不是覆盖）——两边都设置
            // Content-Type 会导致请求上出现两个重复的 Content-Type
            // header。改成自己序列化 body、手动设置这一个 header，整个
            // 请求的 header 集合只有一个来源（下面这个 `headers`）。
            if let Some(b) = &body {
                let encoded =
                    serde_json::to_vec(b).map_err(|e| WeReadError::Other(e.to_string()))?;
                headers.insert(
                    "Content-Type",
                    "application/json; charset=UTF-8".parse().unwrap(),
                );
                request = request.body(encoded);
            }
            if !query.is_empty() {
                request = request.query(query);
            }
            let resp = request.headers(headers).send().await?;
            let status = resp.status();
            let bytes = resp.bytes().await?;
            let bytes = &bytes[..bytes.len().min(MAX_RESPONSE_BYTES)];

            let envelope: Envelope = serde_json::from_slice(bytes).unwrap_or_default();
            let code = envelope.code();

            if status == reqwest::StatusCode::UNAUTHORIZED
                || code == ERR_CODE_SESSION_EXPIRED
                || code == ERR_CODE_AUTH_FAILED
            {
                if attempt == 0 {
                    attempt += 1;
                    continue;
                }
                return Err(WeReadError::SessionExpired);
            }
            if code == ERR_CODE_VERIFICATION {
                return Err(WeReadError::VerificationRequired);
            }
            if !status.is_success() || code < 0 {
                return Err(WeReadError::from_api_response(
                    path,
                    status.as_u16(),
                    code,
                    envelope.message(),
                ));
            }
            return serde_json::from_slice(bytes)
                .map_err(|e| WeReadError::InvalidJson(e.to_string()));
        }
    }

    /// 对外公开的认证请求入口（供 `import`/`user` 模块调用）。
    pub(crate) async fn call_json<T: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        self.call(method, path, query, body).await
    }

    /// 返回携带有效 access token 的凭证；`force` 时强制重新签发一次。
    async fn authorize(&self, force: bool) -> Result<Credentials> {
        let mut state = self.state.lock().await;
        if !state.creds.is_valid() {
            return Err(WeReadError::NotLoggedIn);
        }
        if !state.creds.access_token.is_empty() && !force {
            return Ok(state.creds.clone());
        }
        self.refresh_locked(&mut state).await?;
        Ok(state.creds.clone())
    }

    async fn refresh_locked(&self, state: &mut SharedState) -> Result<()> {
        let timestamp = now_millis();
        let random = random_int(1000) + 1;
        let body = serde_json::json!({
            "deviceId": state.creds.device_id,
            "deviceName": DEVICE_NAME,
            "deviceType": DEVICE_TYPE,
            "inBackground": 0,
            "kickType": 1,
            "random": random,
            "refCgi": "",
            "refreshToken": state.creds.refresh_token,
            "signature": login_signature(timestamp, &state.creds.device_id, random),
            "timestamp": timestamp,
            "trackId": "",
        });

        let resp = post_login(&self.http, &self.api_base, &body).await;
        let resp = match resp {
            Ok(r) => r,
            // 被拒绝的 refresh token 是终局性的（会话过期）；服务器错误
            // 不是——对应 Go 版本区分 "4xx -> 会话过期" 和"5xx ->
            // 可重试的临时错误"的逻辑。
            Err(WeReadError::Api { status, .. }) if status < 500 => {
                return Err(WeReadError::SessionExpired);
            }
            Err(e) => return Err(e),
        };

        let vid = vid_to_string(&resp.vid);
        if !vid.is_empty() && vid != state.creds.vid {
            return Err(WeReadError::Other(
                "WeRead token refresh returned a different account".to_string(),
            ));
        }
        state.creds.access_token = resp.access_token;
        if !resp.refresh_token.is_empty() {
            state.creds.refresh_token = resp.refresh_token;
        }
        if let Some(save) = &self.save {
            save(state.creds.clone())?;
        }
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize)]
struct Envelope {
    #[serde(rename = "errCode", default)]
    err_code: Option<i64>,
    #[serde(rename = "errcode", default)]
    err_code2: Option<i64>,
    #[serde(rename = "errMsg", default)]
    err_msg: String,
    #[serde(rename = "errmsg", default)]
    err_msg2: String,
}

impl Envelope {
    fn code(&self) -> i64 {
        self.err_code.or(self.err_code2).unwrap_or(0)
    }

    fn message(&self) -> Option<String> {
        let msg = if !self.err_msg.is_empty() {
            &self.err_msg
        } else {
            &self.err_msg2
        };
        let cleaned = clean_text(msg);
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    }
}

/// 发送一次 `/login` 请求，QR 兑换和 token 刷新都用它，要求应答里带
/// access token。
pub(crate) async fn post_login(
    http: &reqwest::Client,
    api_base: &str,
    body: &serde_json::Value,
) -> Result<LoginResponse> {
    let mut headers = reqwest::header::HeaderMap::new();
    set_device_headers(&mut headers);
    headers.insert(
        "Content-Type",
        "application/json; charset=UTF-8".parse().unwrap(),
    );
    let encoded = serde_json::to_vec(body).map_err(|e| WeReadError::Other(e.to_string()))?;
    // 同一个请求上手动设置 Content-Type 并用 `.body(encoded)` 发送已经
    // 序列化好的字节，不调用 `RequestBuilder::json(...)`——原因见
    // `Client::call` 里的同一处注释：避免依赖对 reqwest 内部“header 是否
    // 已存在才插入”这类实现细节的记忆，两处保持同一种在任何版本下都确定
    // 不会产生重复 header 的写法。
    let resp = http
        .post(format!("{api_base}/login"))
        .headers(headers)
        .body(encoded)
        .send()
        .await?;
    let status = resp.status();
    let bytes = resp.bytes().await?;
    let bytes = &bytes[..bytes.len().min(MAX_RESPONSE_BYTES)];

    let envelope: Envelope = serde_json::from_slice(bytes).unwrap_or_default();
    if envelope.code() == ERR_CODE_VERIFICATION {
        return Err(WeReadError::VerificationRequired);
    }

    let parsed: std::result::Result<LoginResponse, _> = serde_json::from_slice(bytes);
    match parsed {
        Ok(out) if status.is_success() && !out.access_token.is_empty() => Ok(out),
        _ => Err(WeReadError::from_api_response(
            "/login",
            status.as_u16(),
            envelope.code(),
            envelope.message(),
        )),
    }
}

/// 去掉服务端文本里的控制字符和双向格式控制符，避免把转义序列原样递给
/// 终端。
///
/// `pub(crate)`：`user.rs` 用它清洗用户资料字段里的文本。
///
/// 与 Go 版本的一个实际行为差异：Go 的 `string` 可以装任意字节，
/// `strings.Map` 遇到无效 UTF-8 字节时把它替换成 `U+FFFD` 再继续处理。
/// Rust 的 `&str`/`String` 在类型系统层面保证永远是合法 UTF-8——如果
/// WeRead 的响应体里混进了无效 UTF-8 字节，解析 JSON 字符串字段那一步
/// (`serde_json::from_slice`) 本身就会失败并返回
/// [`crate::errors::WeReadError::InvalidJson`]，不会有机会流到这个函数
/// 把无效字节"修复"成替换字符再继续处理。这是更保守的失败模式（拒绝而
/// 不是硬撑），但确实是两种语言在这一点上行为不同，值得记录。
pub(crate) fn clean_text(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\n' | '\t' => Some(c),
            c if c.is_control() || is_bidi_control(c) => None,
            c => Some(c),
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}')
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// 构造 [`Client`] 的构建器。
pub struct ClientBuilder {
    creds: Credentials,
    api_base: String,
    open_base: String,
    long_base: String,
    cos_url: CosUrl,
    save: Option<CredentialsSaver>,
    transport: Option<reqwest::Client>,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            creds: Credentials::default(),
            api_base: DEFAULT_API_BASE.to_string(),
            open_base: DEFAULT_OPEN_BASE.to_string(),
            long_base: DEFAULT_LONG_BASE.to_string(),
            cos_url: Arc::new(crate::cos::default_cos_url),
            save: None,
            transport: None,
        }
    }
}

impl ClientBuilder {
    pub fn credentials(mut self, creds: Credentials) -> Self {
        self.creds = creds;
        self
    }

    pub fn credentials_saver(mut self, save: CredentialsSaver) -> Self {
        self.save = Some(save);
        self
    }

    pub fn proxy(mut self, proxy_url: &str) -> Result<Self> {
        let proxy = reqwest::Proxy::all(proxy_url).map_err(WeReadError::from)?;
        let client = reqwest::Client::builder()
            .proxy(proxy)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(WeReadError::from)?;
        self.transport = Some(client);
        Ok(self)
    }

    pub fn build(self) -> Result<Client> {
        let http = match self.transport {
            Some(t) => t,
            None => reqwest::Client::builder()
                // 不跟随重定向：access token 走 header 传递，这里用到的
                // 端点都不预期会发生跳转。
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(WeReadError::from)?,
        };
        Ok(Client {
            http,
            api_base: self.api_base,
            open_base: self.open_base,
            long_base: self.long_base,
            cos_url: self.cos_url,
            state: Mutex::new(SharedState { creds: self.creds }),
            save: self.save,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_valid_requires_all_three_fields() {
        let mut c = Credentials::default();
        assert!(!c.is_valid());
        c.vid = "123".to_string();
        c.refresh_token = "rt".to_string();
        c.device_id = "dev".to_string();
        assert!(c.is_valid());
    }

    #[tokio::test]
    async fn call_without_credentials_returns_not_logged_in() {
        let client = Client::builder().build().unwrap();
        let err = client
            .call::<serde_json::Value>(reqwest::Method::GET, "/user", &[], None)
            .await
            .unwrap_err();
        assert!(matches!(err, WeReadError::NotLoggedIn));
    }

    #[test]
    fn envelope_prefers_err_code_over_errcode() {
        let env = Envelope {
            err_code: Some(1),
            err_code2: Some(2),
            err_msg: String::new(),
            err_msg2: String::new(),
        };
        assert_eq!(env.code(), 1);
    }

    #[test]
    fn envelope_falls_back_to_errcode_when_err_code_absent() {
        let env = Envelope {
            err_code: None,
            err_code2: Some(2),
            err_msg: String::new(),
            err_msg2: String::new(),
        };
        assert_eq!(env.code(), 2);
    }

    #[test]
    fn clean_text_strips_control_characters() {
        assert_eq!(clean_text("hello\u{0007}world"), "helloworld");
    }

    #[test]
    fn clean_text_strips_c1_control_characters() {
        // U+009B 是一个 C1 控制字符（CSI），和 Go 版本的
        // `TestCleanText` 测试向量里的 `\u009B` 对应。
        assert_eq!(clean_text("a\u{009B}b"), "ab");
    }

    #[test]
    fn clean_text_strips_bidi_control_characters() {
        // U+202E 是 RIGHT-TO-LEFT OVERRIDE，和 Go 版本的
        // `unicode.Is(unicode.Bidi_Control, r)` 判定一致。
        assert_eq!(clean_text("a\u{202E}b"), "ab");
    }

    #[test]
    fn clean_text_keeps_newline_and_tab_but_trims_surrounding_whitespace() {
        assert_eq!(clean_text("  a\nb\tc  "), "a\nb\tc");
    }
}
