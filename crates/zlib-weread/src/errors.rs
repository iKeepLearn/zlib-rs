//! 错误类型。对应 Go 版本 `internal/weread/errors.go`。
//!
//! 实现说明：这里故意不使用 `thiserror` 的 `#[error("...", expr)]` 格式化
//! 字符串里"调用自由函数并传入字段引用"这种写法（例如
//! `#[error("...{}", format_suffix(.0))]`）——这类语法在 `thiserror`
//! 不同版本间的确切支持范围没有把握确认，属于不必要的不确定性来源
//! （本次会话的另一处教训：`zip` crate 的 `FileOptions` 类型也踩过类似
//! 的"记忆里大概是这样但没有编译验证"的坑）。改成手写 `Display` 实现，
//! 逻辑完全等价，但不依赖任何可能在版本间变化的宏语法细节。

use std::fmt;

#[derive(Debug)]
pub enum WeReadError {
    NotLoggedIn,
    SessionExpired,
    /// WeRead 的风控应答（errCode -2041）：只有官方客户端能完成这个挑战。
    VerificationRequired,
    QrExpired,
    QrDeclined,
    UnsupportedFormat,
    FileTooLarge(String),
    /// 上传已完成，但 WeRead 对最后一步通知的应答丢失了，这本书可能已经
    /// 在书架上——重试可能会再消耗一次导入额度。
    ImportUnconfirmed(String),
    ImportParseFailed,
    /// WeRead 的导入额度限制（errCode -2999）。
    ImportLimit(Option<String>),
    /// WeRead 正在限流（errCode -2014）。
    RateLimited(Option<String>),
    /// 携带了错误码或非预期 HTTP 状态的 WeRead 响应。
    Api {
        path: String,
        status: u16,
        code: i64,
        message: Option<String>,
    },
    Io(std::io::Error),
    Network(reqwest::Error),
    InvalidJson(String),
    Other(String),
}

impl fmt::Display for WeReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WeReadError::NotLoggedIn => write!(f, "not logged in to WeRead"),
            WeReadError::SessionExpired => write!(f, "WeRead session expired or was revoked"),
            WeReadError::VerificationRequired => {
                write!(f, "WeRead requires verification in its official app")
            }
            WeReadError::QrExpired => write!(f, "WeRead login QR code expired"),
            WeReadError::QrDeclined => write!(f, "WeRead login was declined in WeChat"),
            WeReadError::UnsupportedFormat => write!(f, "WeRead does not accept this file type"),
            WeReadError::FileTooLarge(detail) => {
                write!(f, "file is too large for WeRead: {detail}")
            }
            WeReadError::ImportUnconfirmed(detail) => write!(
                f,
                "WeRead did not confirm the import; check the shelf before retrying: {detail}"
            ),
            WeReadError::ImportParseFailed => write!(f, "WeRead could not read the file as a book"),
            WeReadError::ImportLimit(msg) => {
                write!(f, "WeRead import limit reached{}", suffix(msg))
            }
            WeReadError::RateLimited(msg) => {
                write!(
                    f,
                    "WeRead is limiting requests; try again later{}",
                    suffix(msg)
                )
            }
            WeReadError::Api {
                path,
                status,
                code,
                message,
            } => {
                write!(f, "WeRead {path} failed (HTTP {status}")?;
                if *code != 0 {
                    write!(f, ", errCode {code}")?;
                }
                write!(f, ")")?;
                write!(f, "{}", suffix(message))
            }
            WeReadError::Io(e) => write!(f, "{e}"),
            WeReadError::Network(e) => write!(f, "{e}"),
            WeReadError::InvalidJson(detail) => {
                write!(f, "WeRead response was not valid JSON: {detail}")
            }
            WeReadError::Other(detail) => write!(f, "{detail}"),
        }
    }
}

fn suffix(msg: &Option<String>) -> String {
    match msg {
        Some(m) if !m.is_empty() => format!(": {m}"),
        _ => String::new(),
    }
}

impl std::error::Error for WeReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WeReadError::Io(e) => Some(e),
            WeReadError::Network(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for WeReadError {
    fn from(e: std::io::Error) -> Self {
        WeReadError::Io(e)
    }
}

impl From<reqwest::Error> for WeReadError {
    fn from(e: reqwest::Error) -> Self {
        WeReadError::Network(e)
    }
}

impl WeReadError {
    /// 从一个 API 响应信封构造合适的错误变体：已知含义的错误码映射到
    /// 专门的变体（对应 Go 版本 `APIError.Is` 把固定含义的码映射到
    /// sentinel error 的做法），否则回退到通用的 [`WeReadError::Api`]。
    pub fn from_api_response(path: &str, status: u16, code: i64, message: Option<String>) -> Self {
        match code {
            -2999 => WeReadError::ImportLimit(message),
            -2014 => WeReadError::RateLimited(message),
            _ => WeReadError::Api {
                path: path.to_string(),
                status,
                code,
                message,
            },
        }
    }

    /// 这个错误是否是 WeRead 的导入额度限制。
    pub fn is_import_limit(&self) -> bool {
        matches!(self, WeReadError::ImportLimit(_))
            || matches!(self, WeReadError::Api { code: -2999, .. })
    }

    /// 这个错误是否是限流。
    pub fn is_rate_limited(&self) -> bool {
        matches!(self, WeReadError::RateLimited(_))
            || matches!(self, WeReadError::Api { code: -2014, .. })
    }
}

pub type Result<T> = std::result::Result<T, WeReadError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_api_response_maps_import_limit_code() {
        let err = WeReadError::from_api_response(
            "/cos/getcredential",
            200,
            -2999,
            Some("daily limit".to_string()),
        );
        assert!(err.is_import_limit());
        assert!(err.to_string().contains("daily limit"));
    }

    #[test]
    fn from_api_response_maps_rate_limited_code() {
        let err = WeReadError::from_api_response("/user", 200, -2014, None);
        assert!(err.is_rate_limited());
    }

    #[test]
    fn from_api_response_falls_back_to_generic_api_error() {
        let err = WeReadError::from_api_response("/login", 401, -1, Some("bad token".to_string()));
        assert!(!err.is_import_limit());
        assert!(!err.is_rate_limited());
        let msg = err.to_string();
        assert!(msg.contains("401"));
        assert!(msg.contains("bad token"));
    }

    #[test]
    fn display_without_message_has_no_trailing_colon() {
        let err = WeReadError::ImportLimit(None);
        assert_eq!(err.to_string(), "WeRead import limit reached");
    }
}
