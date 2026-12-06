//! 把本地电子书导入到 WeRead 书架。对应 Go 版本 `internal/weread/import.go`。
//!
//! 导入分三步：WeRead 签发一个临时的腾讯云 COS 凭证，文件被上传到 COS，
//! 然后反复请求 WeRead 把它加入书架，直到得到结果。取消等待上传完成之后
//! 的操作会请求 WeRead 放弃这次导入；如果那个请求失败，错误会包裹
//! [`WeReadError::ImportUnconfirmed`]——WeRead 对最终通知步骤的应答丢失时
//! 也是同样的错误：这本书可能已经在书架上了。

use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;

use crate::client::Client;
use crate::cos::{CosCredentials, UploadCredential, put_cos, validate_bucket};
use crate::errors::{Result, WeReadError};

/// WeRead 为个人书籍接受的扩展名。
pub const IMPORT_FORMATS: &[&str] = &[".epub", ".pdf", ".mobi", ".azw3", ".txt"];

const MAX_TXT_SIZE: u64 = 20 << 20;
const MAX_BOOK_SIZE: u64 = 300 << 20;

/// `notify_interval`/`notify_attempts` 约束等待 WeRead 添加已上传书籍的
/// 时长：WeRead App 每 2 秒问一次，问 90 次。
pub const NOTIFY_INTERVAL: Duration = Duration::from_secs(2);
pub const NOTIFY_ATTEMPTS: u32 = 90;
// /// 约束放弃一次导入这个尽力而为的请求。
// pub const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// Notify 状态值。
const NOTIFY_NONE: i64 = -1;
const NOTIFY_COMPLETED: i64 = 0;
const NOTIFY_PROCESSING: i64 = 1;
const NOTIFY_PARSE_ERROR: i64 = 2;
const NOTIFY_EXISTS: i64 = 3;

/// 约束 WeRead 返回的书籍 ID，不让它未经检查就流向输出。
static BOOK_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap());

/// 文件扩展名对应 WeRead 能接受的最大体积：TXT 是 20 MiB，其它格式都是
/// 300 MiB。
pub fn max_import_size(path: &str) -> u64 {
    if path.to_lowercase().ends_with(".txt") {
        MAX_TXT_SIZE
    } else {
        MAX_BOOK_SIZE
    }
}

pub fn supported_format(path: &str) -> bool {
    let lower = path.to_lowercase();
    IMPORT_FORMATS.iter().any(|ext| lower.ends_with(ext))
}

/// WeRead 持有的一本书。
#[derive(Debug, Clone)]
pub struct ImportResult {
    pub book_id: String,
    pub name: String,
    /// WeRead 此前已经有这个文件、返回已存在的书而不是新加一份副本时为真。
    pub already_existed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStage {
    /// 请求一个临时上传凭证。
    Prepare,
    /// 把文件发给 WeRead 的存储。
    Upload,
    /// 等待 WeRead 读取文件并把它加入书架。
    Process,
}

#[derive(Debug, Clone, Copy)]
pub struct ImportProgress {
    pub stage: ImportStage,
    pub sent: u64,
    pub total: u64,
    /// `StageProcess` 阶段里已经做的检查次数，从 1 开始，总数是 `attempts`。
    pub attempt: u32,
    pub attempts: u32,
}

/// 不发任何网络请求，报告文件体积，或者说明为什么 WeRead 会拒绝它。
pub fn check_import_file(path: &Path) -> Result<u64> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if !supported_format(name) {
        return Err(unsupported_format_error(name));
    }
    let meta = std::fs::metadata(path)?;
    check_import_info(name, meta.len(), meta.is_file())
}

fn unsupported_format_error(name: &str) -> WeReadError {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    WeReadError::Other(format!(
        "unsupported format: .{ext} (accepted: {})",
        IMPORT_FORMATS.join(", ")
    ))
}

fn check_import_info(name: &str, size: u64, is_regular_file: bool) -> Result<u64> {
    if !is_regular_file {
        return Err(WeReadError::Other(format!("{name} is not a regular file")));
    }
    if size == 0 {
        return Err(WeReadError::Other(format!("{name} is empty")));
    }
    let limit = max_import_size(name);
    if size > limit {
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_uppercase();
        return Err(WeReadError::FileTooLarge(format!(
            "{name} is {}; the limit for {ext} files is {}",
            format_size(size),
            format_size(limit)
        )));
    }
    Ok(size)
}

/// 用二进制单位格式化 `n`。
fn format_size(n: u64) -> String {
    const UNIT: u64 = 1024;
    if n < UNIT {
        return format!("{n} B");
    }
    let mut value = n as f64 / UNIT as f64;
    let mut suffix = "KiB";
    for s in ["MiB", "GiB"] {
        if value < UNIT as f64 {
            break;
        }
        value /= UNIT as f64;
        suffix = s;
    }
    format!("{value:.1} {suffix}")
}

impl Client {
    /// 把 `path` 处的文件上传到用户的 WeRead 书架。`progress`（如果给出）
    /// 会在每个阶段收到字节进度。
    pub async fn import_book(
        &self,
        path: &Path,
        mut progress: impl FnMut(ImportProgress),
    ) -> Result<ImportResult> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        if !supported_format(&name) {
            return Err(unsupported_format_error(&name));
        }
        let data = std::fs::read(path)?;
        let size = check_import_info(&name, data.len() as u64, true)?;

        progress(ImportProgress {
            stage: ImportStage::Prepare,
            sent: 0,
            total: size,
            attempt: 0,
            attempts: 0,
        });
        let cred = self.upload_credential(&name).await?;

        progress(ImportProgress {
            stage: ImportStage::Upload,
            sent: 0,
            total: size,
            attempt: 0,
            attempts: 0,
        });
        put_cos(self.http(), |b, k| self.cos_url(b, k), &cred, data).await?;
        progress(ImportProgress {
            stage: ImportStage::Upload,
            sent: size,
            total: size,
            attempt: 0,
            attempts: 0,
        });

        let mut attempt = 1u32;
        loop {
            progress(ImportProgress {
                stage: ImportStage::Process,
                sent: size,
                total: size,
                attempt,
                attempts: NOTIFY_ATTEMPTS,
            });
            let outcome = self.notify(&name, &cred.object_name, false).await;
            let (status, book_id) = match outcome {
                Ok(v) => v,
                Err(e) => {
                    // 只有第一次通知被拒绝才能证明什么都没加进去：这四种
                    // 情况（4xx 的 API 错误、要求验证、会话过期、未登录）
                    // 都是"请求在被服务端处理之前就被拒绝"的信号，只有在
                    // 第一次尝试时才能确定没有任何导入已经开始。第二次及
                    // 以后的失败，即使是同样的错误，也不能再排除"此前已经
                    // 开始的导入"这种可能，所以要包装成
                    // `ImportUnconfirmed`。对应 Go 版本
                    // `attempt == 1 && (apiErr4xx || isVerification ||
                    // isSessionExpired || isNotLoggedIn)` 这个条件——Go 的
                    // `&&` 优先级高于 `||`，但外层括号把四个子条件都纳入
                    // 同一个 `attempt == 1` 前提下。
                    let proves_nothing_was_added = matches!(&e, WeReadError::Api { status, .. } if *status < 500)
                        || matches!(
                            e,
                            WeReadError::VerificationRequired
                                | WeReadError::SessionExpired
                                | WeReadError::NotLoggedIn
                        );
                    if attempt == 1 && proves_nothing_was_added {
                        return Err(e);
                    }
                    return Err(WeReadError::ImportUnconfirmed(e.to_string()));
                }
            };
            match status {
                NOTIFY_COMPLETED | NOTIFY_EXISTS => {
                    if !BOOK_ID_RE.is_match(&book_id) {
                        return Err(WeReadError::ImportUnconfirmed(
                            "no book ID in the reply".to_string(),
                        ));
                    }
                    return Ok(ImportResult {
                        book_id,
                        name,
                        already_existed: status == NOTIFY_EXISTS,
                    });
                }
                NOTIFY_PARSE_ERROR => return Err(WeReadError::ImportParseFailed),
                NOTIFY_PROCESSING | NOTIFY_NONE => {}
                other => {
                    let msg = format!("WeRead rejected the import (status {other})");
                    if attempt > 1 {
                        return Err(WeReadError::ImportUnconfirmed(msg));
                    }
                    return Err(WeReadError::Other(msg));
                }
            }
            if attempt >= NOTIFY_ATTEMPTS {
                return Err(WeReadError::ImportUnconfirmed(
                    "WeRead was still processing the book".to_string(),
                ));
            }
            tokio::time::sleep(NOTIFY_INTERVAL).await;
            attempt += 1;
        }
    }

    async fn upload_credential(&self, name: &str) -> Result<UploadCredential> {
        #[derive(Deserialize)]
        struct Response {
            #[serde(default)]
            bucket: String,
            #[serde(rename = "ObjectName", default)]
            object_name: String,
            #[serde(rename = "Response", default)]
            response: InnerResponse,
        }
        #[derive(Default, Deserialize)]
        struct InnerResponse {
            #[serde(rename = "Credentials", default)]
            credentials: CosCredentialsOpt,
            #[serde(rename = "ExpiredTime", default)]
            expired_time: i64,
        }
        #[derive(Default, Deserialize)]
        struct CosCredentialsOpt {
            #[serde(rename = "TmpSecretId", default)]
            tmp_secret_id: String,
            #[serde(rename = "TmpSecretKey", default)]
            tmp_secret_key: String,
            #[serde(rename = "Token", default)]
            token: String,
        }

        let stem = Path::new(name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(name);
        let query = [("name", stem.to_string()), ("from", String::new())];
        let reply: Response = self
            .call_json(reqwest::Method::GET, "/cos/getcredential", &query, None)
            .await?;

        let key = reply.object_name.trim_start_matches('/').to_string();
        let tmp = reply.response.credentials;
        if !validate_bucket(&reply.bucket)
            || key.is_empty()
            || key.contains("..")
            || tmp.tmp_secret_id.is_empty()
            || tmp.tmp_secret_key.is_empty()
            || tmp.token.is_empty()
        {
            return Err(WeReadError::Other(
                "WeRead upload credential response is incomplete".to_string(),
            ));
        }
        Ok(UploadCredential {
            bucket: reply.bucket,
            key,
            object_name: reply.object_name,
            creds: CosCredentials {
                tmp_secret_id: tmp.tmp_secret_id,
                tmp_secret_key: tmp.tmp_secret_key,
                token: tmp.token,
            },
            expires: reply.response.expired_time,
        })
    }

    /// 请求 WeRead 加入（或者 `cancel` 时放弃）一个已上传的对象。没带状态
    /// 的应答按 `NOTIFY_NONE` 处理。
    async fn notify(&self, name: &str, object_name: &str, cancel: bool) -> Result<(i64, String)> {
        #[derive(Deserialize)]
        struct Reply {
            #[serde(default)]
            status: Option<i64>,
            #[serde(rename = "bookId", default)]
            book_id: String,
        }
        let query = [
            ("name", name.to_string()),
            ("path", object_name.to_string()),
            (
                "cancel",
                if cancel {
                    "1".to_string()
                } else {
                    "0".to_string()
                },
            ),
        ];
        let reply: Reply = self
            .call_json(
                reqwest::Method::POST,
                "/cos/notify",
                &query,
                Some(serde_json::json!({})),
            )
            .await?;
        Ok((reply.status.unwrap_or(NOTIFY_NONE), reply.book_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_import_size_is_smaller_for_txt() {
        assert_eq!(max_import_size("book.txt"), MAX_TXT_SIZE);
        assert_eq!(max_import_size("Book.TXT"), MAX_TXT_SIZE);
        assert_eq!(max_import_size("book.epub"), MAX_BOOK_SIZE);
    }

    #[test]
    fn supported_format_is_case_insensitive() {
        assert!(supported_format("book.EPUB"));
        assert!(supported_format("book.mobi"));
        assert!(!supported_format("book.docx"));
    }

    #[test]
    fn check_import_info_rejects_empty_file() {
        let err = check_import_info("book.epub", 0, true).unwrap_err();
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn check_import_info_rejects_oversized_txt() {
        let err = check_import_info("book.txt", MAX_TXT_SIZE + 1, true).unwrap_err();
        assert!(matches!(err, WeReadError::FileTooLarge(_)));
    }

    #[test]
    fn check_import_info_accepts_file_within_limit() {
        assert_eq!(check_import_info("book.epub", 1024, true).unwrap(), 1024);
    }

    #[test]
    fn format_size_uses_binary_units() {
        assert_eq!(format_size(500), "500 B");
        assert_eq!(format_size(2048), "2.0 KiB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MiB");
    }

    #[test]
    fn book_id_regex_rejects_control_characters() {
        assert!(BOOK_ID_RE.is_match("abc123_-"));
        assert!(!BOOK_ID_RE.is_match("abc\n123"));
        assert!(!BOOK_ID_RE.is_match(""));
    }
}
