//! WeRead（微信读书）用例：登录（QR）、构造已登录客户端、导入本地电子书、
//! 登出。任何前端（CLI/TUI/MCP）需要跟 WeRead 交互时都调用这里，而不是
//! 各自实现一遍。对应 Go 版本 `internal/cli/weread.go` 里非 UI 的那部分
//! 逻辑（`loadWeReadClient`/`newWeReadLoginClient`/`finishWeReadLogin`/
//! `confirmWeReadLogin`），UI 渲染（QR 码画成 ASCII 艺术、bubbletea 进度
//! 页）留给各前端自己决定。
//!
//! 这是唯一同时知道 `zlib_config::WeReadCredentials`（持久化层自己的类型）
//! 和 `zlib_weread::Credentials`（领域层的类型）两边形状的地方，负责在它们
//! 之间转换——跟 `MetaService` 是唯一知道 `zlib-metasource`/`zlib-ebookmeta`
//! 两边类型的既有模式一致（见 `meta_service.rs` 顶部注释）。

use std::path::Path;

use zlib_config::{ConfigStore, WeReadCredentials};
use zlib_weread::{Client, Credentials, ImportProgress, ImportResult, QrCode, WeReadError};

use crate::context::AppContext;
use crate::errors::{AppError, Result};

/// 绑定到一个 [`AppContext`] 的 WeRead 服务。
pub struct WeReadApi<'a> {
    ctx: &'a AppContext,
}

impl<'a> WeReadApi<'a> {
    pub(crate) fn new(ctx: &'a AppContext) -> Self {
        Self { ctx }
    }

    /// 从保存的登录构造一个已认证的 [`Client`]。token 刷新会原样写回
    /// 磁盘（通过 [`ConfigStore::weread_saver`]）。没有保存过登录，或者
    /// 保存的登录不完整，报告
    /// [`zlib_weread::WeReadError::NotLoggedIn`]（装在
    /// [`AppError::WeRead`] 里）——对应 Go 版本 `loadWeReadClient` 在
    /// `config.LoadWeRead` 失败时把 `weread.ErrNotLoggedIn` 原样向上
    /// 传播的行为；`zlib-config` 本身不知道这个业务错误类型（它是纯持久
    /// 化层），所以这里是转换发生的地方。
    pub fn load_client(&self) -> Result<Client> {
        let creds = load_credentials_or_not_logged_in(self.ctx.store())?;
        Ok(build_client_with_saver(self.ctx.store(), creds))
    }

    /// 请求一个 QR 码。调用方负责把 `qr.url` 渲染成用户可以扫描的形式
    /// （终端 ASCII 艺术、TUI 控件等——这个服务层对 UI 一无所知）。
    ///
    /// 不依赖任何配置，放在这里只是让微信读书登录的几步（请求二维码、等待确认、保存）
    /// 都从同一个入口走。
    pub async fn request_qr_code(&self, client: &Client) -> Result<QrCode> {
        client.request_qr_code().await.map_err(AppError::from)
    }

    /// 为一次新的 QR 登录构造客户端。保留上一次登录（如果有）的设备 ID，
    /// 这样重新登录不会在 WeRead 那边注册成一台新设备——对应 Go 版本
    /// `newWeReadLoginClient`。没有保存过登录是正常情况（不是错误），
    /// 构造一个空设备 ID 的客户端，`zlib_weread::Client::exchange` 会在
    /// 内部生成一个新的。
    ///
    /// 故意不配置保存回调（跟 Go 版本的 `newWeReadLoginClient` 一致）：
    /// 登录流程（请求二维码 → 等待确认 → 用授权码换取凭证）全程不经过
    /// 需要已有 access token 的认证请求，用不到 token 刷新时的自动保存；
    /// `finish_login` 在登录成功后单独调用 [`save_credentials`] 落盘一次。
    /// 如果这里也配置了以"构造时几乎全空的凭证"为基准的 saver，后续任何
    /// 触发 token 刷新的调用都会因为基准和磁盘上刚保存的真实登录不匹配
    /// 而被 [`ConfigStore::weread_saver`] 的一致性检查拒绝。
    pub fn new_login_client(&self) -> Client {
        let device_id = self
            .ctx
            .store()
            .load_weread()
            .ok()
            .map(|c| c.device_id)
            .unwrap_or_default();
        let creds = Credentials {
            device_id,
            ..Default::default()
        };
        Client::builder()
            .credentials(creds)
            .build()
            .expect(BUILD_NEVER_FAILS)
    }

    /// 等待用户在微信里确认登录，用授权码换取凭证，保存到磁盘。
    /// `on_scanned` 在二维码被扫描时调用一次（调用方借此提示"已扫码，
    /// 请在手机上确认"）。
    ///
    /// 对应 Go 版本 `finishWeReadLogin`/`confirmWeReadLogin` 的合并：Go
    /// 版本分成两步是因为可取消的页面要在确认和保存之间插入自己的取消
    /// 检查，这里简化成一步，调用方如果需要在等待确认期间响应取消，
    /// 通过 `wait_for_confirmation`/`exchange` 原始方法自己编排即可（见
    /// `Client` 本身的方法）。
    pub async fn finish_login(
        &self,
        client: &Client,
        qr: &QrCode,
        on_scanned: impl FnMut(),
    ) -> Result<Credentials> {
        let code = client
            .wait_for_confirmation(&qr.uuid, on_scanned)
            .await
            .map_err(AppError::from)?;
        client.exchange(&code).await.map_err(AppError::from)?;
        // 昵称只用于展示；没拿到也不影响登录本身成立。
        let _ = client.update_name().await;
        let creds = client.credentials().await;
        save_credentials(self.ctx.store(), &creds)?;
        Ok(creds)
    }

    /// 删除保存的登录。报告登出前是否真的处于已登录状态。
    pub fn logout(&self) -> Result<bool> {
        self.ctx.store().remove_weread().map_err(AppError::from)
    }

    /// 导入一个本地文件到用户的 WeRead 书架。`on_progress` 只负责汇报
    /// 阶段和字节进度，怎么渲染（纯文本行、进度条）由调用方决定——跟
    /// `DownloadApi::download_and_deliver` 对下载进度的处理方式
    /// 一致。
    pub async fn import_book(
        &self,
        path: &Path,
        on_progress: impl FnMut(ImportProgress),
    ) -> Result<ImportResult> {
        let client = self.load_client()?;
        client
            .import_book(path, on_progress)
            .await
            .map_err(AppError::from)
    }

    /// 取回并保存登录账户的昵称，返回当前昵称（可能为空——WeRead 没有
    /// 返回过昵称时）。
    pub async fn whoami(&self) -> Result<Credentials> {
        let client = self.load_client()?;
        client.update_name().await.map_err(AppError::from)?;
        Ok(client.credentials().await)
    }
}

/// 把保存的凭证翻译成 `zlib_weread::Credentials`；缺失或不完整统一映射成
/// `WeReadError::NotLoggedIn`。
fn load_credentials_or_not_logged_in(store: &ConfigStore) -> Result<Credentials> {
    match store.load_weread() {
        Ok(saved) => Ok(to_domain_credentials(saved)),
        Err(zlib_config::ConfigError::NotFound) => Err(AppError::WeRead(WeReadError::NotLoggedIn)),
        Err(e) => Err(AppError::from(e)),
    }
}

/// `Client::builder().build()` 只有在自定义传输（代理）配置失败时才会
/// 返回 `Err`——这里从不设置代理，所以这个 `expect` 永远不会触发；留着
/// 它是为了不在这个服务层默默吞掉 `build()` 的 `Result`。
const BUILD_NEVER_FAILS: &str =
    "building a zlib_weread::Client with the default transport never fails";

/// 构造一个已登录的客户端，配置好 token 轮换时的自动保存。只应该用在
/// `creds` 已经是磁盘上那份真实、完整登录的场景——见 `new_login_client`
/// 顶部注释说明为什么登录流程本身不走这条路径。
///
/// 保存回调拿的是这个存储的一份拷贝（路径），不借用任何东西，可以安全地进入异步任务。
fn build_client_with_saver(store: &ConfigStore, creds: Credentials) -> Client {
    let saver_creds = to_config_credentials(creds.clone());
    let save = store.weread_saver(saver_creds);
    Client::builder()
        .credentials(creds)
        .credentials_saver(std::sync::Arc::new(move |next: Credentials| {
            save(to_config_credentials(next))
                .map_err(|e| zlib_weread::WeReadError::Other(e.to_string()))
        }))
        .build()
        .expect(BUILD_NEVER_FAILS)
}

fn save_credentials(store: &ConfigStore, creds: &Credentials) -> Result<()> {
    store
        .save_weread(&to_config_credentials(creds.clone()))
        .map_err(AppError::from)
}

fn to_domain_credentials(c: WeReadCredentials) -> Credentials {
    Credentials {
        vid: c.vid,
        access_token: c.access_token,
        refresh_token: c.refresh_token,
        device_id: c.device_id,
        name: c.name,
    }
}

fn to_config_credentials(c: Credentials) -> WeReadCredentials {
    WeReadCredentials {
        vid: c.vid,
        access_token: c.access_token,
        refresh_token: c.refresh_token,
        device_id: c.device_id,
        name: c.name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_conversion_roundtrips_every_field() {
        let domain = Credentials {
            vid: "1001".to_string(),
            access_token: "at".to_string(),
            refresh_token: "rt".to_string(),
            device_id: "dev".to_string(),
            name: "Reader".to_string(),
        };
        let config = to_config_credentials(domain.clone());
        let back = to_domain_credentials(config);
        assert_eq!(back.vid, domain.vid);
        assert_eq!(back.access_token, domain.access_token);
        assert_eq!(back.refresh_token, domain.refresh_token);
        assert_eq!(back.device_id, domain.device_id);
        assert_eq!(back.name, domain.name);
    }

    // ---- 上下文级测试：与真实 ~/.config 隔离 ------------------------------------

    fn context() -> (tempfile::TempDir, AppContext) {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(root.path());
        (root, ctx)
    }

    fn saved_login() -> WeReadCredentials {
        WeReadCredentials {
            vid: "1001".to_string(),
            access_token: "at".to_string(),
            refresh_token: "rt".to_string(),
            device_id: "dev".to_string(),
            name: "Reader".to_string(),
        }
    }

    #[test]
    fn without_a_saved_login_loading_the_client_reports_not_logged_in() {
        let (_root, ctx) = context();
        let err = ctx.weread().load_client().map(|_| ()).unwrap_err();
        assert!(
            matches!(err, AppError::WeRead(WeReadError::NotLoggedIn)),
            "{err:?}"
        );
    }

    #[test]
    fn an_incomplete_saved_login_also_reports_not_logged_in() {
        // 文件在，但没有 refresh_token：签不出 access token，必须当作未登录。
        let (_root, ctx) = context();
        let mut broken = saved_login();
        broken.refresh_token.clear();
        ctx.store().save_weread(&broken).unwrap();
        let err = ctx.weread().load_client().map(|_| ()).unwrap_err();
        assert!(
            matches!(err, AppError::WeRead(WeReadError::NotLoggedIn)),
            "{err:?}"
        );
    }

    #[test]
    fn a_saved_login_builds_a_client() {
        let (_root, ctx) = context();
        ctx.store().save_weread(&saved_login()).unwrap();
        assert!(ctx.weread().load_client().is_ok());
    }

    #[test]
    fn logout_reports_whether_a_login_existed() {
        let (_root, ctx) = context();
        ctx.store().save_weread(&saved_login()).unwrap();
        assert!(ctx.weread().logout().unwrap());
        assert!(!ctx.weread().logout().unwrap());
    }

    #[tokio::test]
    async fn a_new_login_client_keeps_the_device_id_of_the_previous_login() {
        // 重新登录要沿用同一个设备 ID，否则 WeRead 那边会多出一台"新设备"。
        let (_root, ctx) = context();
        ctx.store().save_weread(&saved_login()).unwrap();
        let client = ctx.weread().new_login_client();
        assert_eq!(client.credentials().await.device_id, "dev");
    }
}
