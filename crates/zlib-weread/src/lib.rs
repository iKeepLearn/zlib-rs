//! `zlib-weread`：微信读书（WeRead）集成。
//!
//! 对应 Go 版本 `internal/weread`（`client.go`/`login.go`/`import.go`/
//! `device.go`/`cos.go`/`user.go`/`errors.go`）。
//!
//! WeRead 没有公开的上传 API。这个客户端伪装成 WeRead 墨水屏 App
//! （版本 2.1.2）：它通过该 App 的 WeChat QR 码流程登录，发送该 App 的
//! 版本号 header，并走该 App 使用的"凭证 → 腾讯云 COS → 通知"上传序列。
//! 这些端点是非官方的，可能随时变化。这个客户端不解任何验证码或其它
//! 风控挑战——遇到风控挑战会返回 [`errors::WeReadError::VerificationRequired`]，
//! 提示用户去官方 App 里完成。
//!
//! # 典型用法
//!
//! ```no_run
//! # async fn example() -> zlib_weread::errors::Result<()> {
//! use zlib_weread::Client;
//!
//! let client = Client::builder().build()?;
//!
//! // 1) 发起 QR 登录
//! let qr = client.request_qr_code().await?;
//! println!("scan: {}", qr.url);
//! let code = client.wait_for_confirmation(&qr.uuid, || println!("scanned")).await?;
//! let creds = client.exchange(&code).await?;
//! println!("logged in as vid={}", creds.vid);
//!
//! // 2) 导入一本书
//! let result = client.import_book(std::path::Path::new("book.epub"), |_p| {}).await?;
//! println!("imported: {}", result.book_id);
//! # Ok(())
//! # }
//! ```

mod client;
mod cos;
pub mod device;
pub mod errors;
mod import;
mod login;
mod user;

pub use client::{Client, ClientBuilder, Credentials, CredentialsSaver};
pub use cos::{CosCredentials, UploadCredential};
pub use errors::WeReadError;
pub use import::{
    check_import_file, max_import_size, supported_format, ImportProgress, ImportResult, ImportStage,
    IMPORT_FORMATS,
};
pub use login::QrCode;
pub use user::UserInfo;

impl Client {
    /// 检查 WeRead API 是否可用，不执行登录。
    pub async fn ping(&self) -> errors::Result<()> {
        login::ping(self.http(), self.api_base()).await
    }

    /// 为墨水屏 App 发起一次微信 QR 登录。
    pub async fn request_qr_code(&self) -> errors::Result<QrCode> {
        login::request_qr_code(self.http(), self.api_base(), self.open_base()).await
    }

    /// 长轮询微信，直到用户在手机上确认登录，返回供
    /// [`Client::exchange`] 使用的授权码。`on_scanned` 在微信报告二维码
    /// 已被扫描时调用一次。
    pub async fn wait_for_confirmation(
        &self,
        uuid: &str,
        on_scanned: impl FnMut(),
    ) -> errors::Result<String> {
        login::wait_for_confirmation(self.http(), self.long_base(), uuid, on_scanned).await
    }
}
