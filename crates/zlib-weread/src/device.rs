//! 设备指纹与签名。对应 Go 版本 `internal/weread/device.go`。
//!
//! WeRead 没有公开的上传 API：这个客户端伪装成 WeRead 墨水屏 App
//! （版本 2.1.2），通过该 App 的 WeChat QR 登录流程登录，发送该 App 的
//! 版本号 header，并走该 App 使用的"凭证 → 腾讯云 COS → 通知"上传序列。
//! 这些端点是非官方的，可能随时变化。这个客户端不会解任何验证码或其它
//! 风控挑战。

use hmac::{Hmac, KeyInit, Mac};
use rand::RngExt;
use sha2::{Digest, Sha256};

pub const DEFAULT_API_BASE: &str = "https://i.weread.qq.com";
pub const DEFAULT_OPEN_BASE: &str = "https://open.weixin.qq.com";
pub const DEFAULT_LONG_BASE: &str = "https://long.open.weixin.qq.com";
pub const COS_HOST_SUFFIX: &str = ".cos.accelerate.myqcloud.com";

/// 微信开放平台应用，墨水屏客户端用它登录。
pub const WECHAT_APP_ID: &str = "wxab9b71ad2b90ff34";
pub const WECHAT_SCOPE: &str = "snsapi_userinfo,snsapi_timeline,snsapi_friend";
pub const QR_NONCE: &str = "weread";

pub const DEVICE_NAME: &str = "BOOX";
pub const DEVICE_TYPE: i32 = 3;

pub const APP_VERSION: &str = "2.1.2.10245900";
pub const USER_AGENT: &str =
    "WeRead/2.1.2 WRBrand/Onyx wr_eink Dalvik/2.1.0 (Linux; U; Android 11; BOOX Build/onyx)";

const DEVICE_ID_PREFIX: &str = "eink334691225";
const INSTALL_ID_PREFIX: &str = "eink31";

/// 墨水屏客户端在每个 WeRead 请求上发送的版本 header。
pub fn set_device_headers(headers: &mut reqwest::header::HeaderMap) {
    use reqwest::header::{HeaderName, HeaderValue};
    let mut set = |name: &'static str, value: &str| {
        if let Ok(v) = HeaderValue::from_str(value) {
            headers.insert(HeaderName::from_static(name), v);
        }
    };
    set("user-agent", USER_AGENT);
    set("baseapi", "30");
    set("appver", APP_VERSION);
    set("basever", APP_VERSION);
    set("osver", "11");
    set("channelid", "900");
}

/// 返回墨水屏客户端格式的设备标识：固定前缀 + 零填充的 63 位随机数。
pub fn new_device_id() -> String {
    let n: u64 = rand::rng().random_range(0..(1u64 << 63));
    format!("{DEVICE_ID_PREFIX}{n:019}")
}

fn random_digits(n: usize) -> String {
    let mut rng = rand::rng();
    (0..n)
        .map(|_| char::from(b'0' + rng.random_range(0..10u8)))
        .collect()
}

/// 返回 `[0, n)` 范围内的均匀分布随机整数。
pub fn random_int(n: i64) -> i64 {
    rand::rng().random_range(0..n)
}

pub fn new_install_id() -> String {
    format!("{INSTALL_ID_PREFIX}{}", random_digits(26))
}

/// 为 `/login` 请求体签名。
pub fn login_signature(timestamp: i64, device_id: &str, random: i64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{timestamp}{device_id}{random}").as_bytes());
    hex::encode(hasher.finalize())
}

type HmacSha1 = Hmac<sha1::Sha1>;

/// HMAC-SHA1，以十六进制字符串返回（COS 签名用）。
pub fn hmac_sha1_hex(key: &str, msg: &str) -> String {
    let mut mac =
        HmacSha1::new_from_slice(key.as_bytes()).expect("HMAC accepts a key of any length");
    mac.update(msg.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// SHA-1，以十六进制字符串返回（COS 签名用）。
pub fn sha1_hex(s: &str) -> String {
    // 显式在函数内部导入 Digest trait（不依赖文件顶部为 sha2::Sha256
    // 引入的 `use sha2::Digest`——虽然 sha1/sha2 在 RustCrypto 生态里
    // 共享同一个 `digest::Digest` trait，隐式复用模块顶部的导入容易在
    // 未来有人移走那行 `use` 时悄悄破坏这个函数，所以这里显式写一次）。
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(s.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_has_expected_prefix_and_length() {
        let id = new_device_id();
        assert!(id.starts_with(DEVICE_ID_PREFIX));
        // 前缀 + 19 位零填充数字。
        assert_eq!(id.len(), DEVICE_ID_PREFIX.len() + 19);
    }

    #[test]
    fn install_id_has_expected_prefix_and_length() {
        let id = new_install_id();
        assert!(id.starts_with(INSTALL_ID_PREFIX));
        assert_eq!(id.len(), INSTALL_ID_PREFIX.len() + 26);
    }

    #[test]
    fn random_int_stays_within_bounds() {
        for _ in 0..100 {
            let v = random_int(1000);
            assert!((0..1000).contains(&v));
        }
    }

    #[test]
    fn login_signature_is_deterministic() {
        let a = login_signature(1700000000000, "device-1", 42);
        let b = login_signature(1700000000000, "device-1", 42);
        assert_eq!(a, b);
        assert_eq!(a.len(), 64); // SHA-256 十六进制字符串长度固定为 64。
    }

    #[test]
    fn sha1_hex_matches_known_vector() {
        // "abc" 的 SHA-1 是一个广为人知的测试向量。
        assert_eq!(sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn hmac_sha1_hex_is_deterministic() {
        let a = hmac_sha1_hex("secret", "message");
        let b = hmac_sha1_hex("secret", "message");
        assert_eq!(a, b);
        assert_eq!(a.len(), 40); // SHA-1 十六进制字符串长度固定为 40。
    }
}
