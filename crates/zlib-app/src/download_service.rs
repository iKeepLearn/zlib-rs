//! 下载用例：取书籍详情 -> 下载 -> （可选）投递 Kindle / WeRead -> 汇总结果。
//!
//! 对应 Go 版本 `internal/cli/download.go` 里的 `runDownload`，但职责收窄为
//! 纯编排逻辑，不包含任何终端渲染代码。进度通过回调暴露给调用方，调用方
//! （CLI 用纯文本行，TUI 用进度条组件）决定怎么展示，`zlib-app` 对此一无所知。

use std::path::PathBuf;

use crate::context::AppContext;
use crate::errors::{AppError, Result};
use crate::session::Session;
use zlib_domain::RemoteError;

#[derive(Debug, Clone, Default)]
pub struct DeliveryTargets {
    pub kindle: bool,
    pub weread: bool,
}

#[derive(Debug)]
pub struct DeliveryOutcome {
    pub sent: bool,
    pub target: String,
    /// 非错误的附加说明（例如 WeRead 报告这本书已经在书架上，没有新增
    /// 一份副本）。`None` 表示没有什么特别要说的。
    pub detail: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct DownloadOutcome {
    pub book_id: String,
    pub book_name: String,
    pub file_path: PathBuf,
    pub size_bytes: u64,
    pub deliveries: Vec<DeliveryOutcome>,
}

/// 绑定到一个 [`AppContext`] 的下载服务。投递到 WeRead 时用的是这个上下文里的登录，
/// 而不是某个全局的默认上下文。
pub struct DownloadApi<'a> {
    ctx: &'a AppContext,
}

impl<'a> DownloadApi<'a> {
    pub(crate) fn new(ctx: &'a AppContext) -> Self {
        Self { ctx }
    }

    /// 执行一次完整的"下载 + 投递"用例。
    ///
    /// `on_progress` 只负责汇报字节进度，调用方（CLI/TUI）决定怎么渲染；
    /// 这保证了同一套编排逻辑可以被三种前端共享，不需要像 Go 版本那样
    /// 为每种前端重复实现一遍下载后处理流程。
    ///
    /// 注意：书籍的保存文件名由底层客户端的 `download` 内部从 HTTP 响应的
    /// `Content-Disposition`（或下载 URL 路径）推断，对应 Go 版本
    /// `filenameFromResponse` 的行为——不是由书名拼出来的。这与 Go 版本
    /// 的真实实现一致：服务端返回的文件名往往比书籍元数据更可靠
    /// （例如包含正确的扩展名）。
    pub async fn download_and_deliver(
        &self,
        session: &Session,
        book_id: &str,
        dest_dir: &std::path::Path,
        targets: DeliveryTargets,
        on_progress: impl FnMut(u64, Option<u64>) + Send,
    ) -> Result<DownloadOutcome> {
        // 失败统一走新的错误通道（`AppError::Remote`）：前端只认语义错误 `RemoteError`，
        // 下载时的连接失败（超时、被拦截、停滞……）才能和搜索、列表一样被识别成"连接问题"。
        // `Display` 文案与旧通道逐字相同，命令行和 MCP 的输出不变。
        let book = session.fetch_book(book_id).await?;
        if book.download_url.is_empty() {
            return Err(AppError::Remote(RemoteError::DownloadFailed(format!(
                "no download URL available for book {book_id}"
            ))));
        }

        // `?` 把传输层错误在这一刻分类成 `AppError::Remote`（`From<ClientError> for AppError`）。
        let result = session
            .client()
            .download(&book.download_url, dest_dir, on_progress)
            .await?;

        let mut deliveries = Vec::new();

        // 每个投递目标独立执行、独立记录结果：一个失败不影响另一个尝试，
        // 这是从 Go 版本 `runDownload` 继承下来的、值得保留的语义
        // （"Each target runs even when the other failed"）。
        if targets.kindle {
            deliveries.push(deliver_to_kindle(&result.file_path).await);
        }
        if targets.weread {
            deliveries.push(deliver_to_weread(self.ctx, &result.file_path).await);
        }

        Ok(DownloadOutcome {
            book_id: book_id.to_string(),
            book_name: book.name,
            file_path: result.file_path,
            size_bytes: result.size,
            deliveries,
        })
    }
}

async fn deliver_to_kindle(_path: &std::path::Path) -> DeliveryOutcome {
    // 真实实现调用 zlib-eapi 里的 SMTP 发送逻辑（对应 Go 版本 kindle.go）。
    // 骨架中直接返回"未配置"，调用方据此渲染提示。
    DeliveryOutcome {
        sent: false,
        detail: None,
        target: "kindle".to_string(),
        error: Some("Kindle delivery is not configured in this skeleton".to_string()),
    }
}

/// 导入刚下载好的文件到用户的 WeRead 书架。对应 Go 版本
/// `sendDownloadedFileToWeRead` 的无 UI 路径——真正的进度渲染（纯文本/
/// 进度条）留给调用方，这里只负责编排和把结果翻译成
/// [`DeliveryOutcome`]。
async fn deliver_to_weread(ctx: &AppContext, path: &std::path::Path) -> DeliveryOutcome {
    match ctx.weread().import_book(path, |_progress| {}).await {
        Ok(result) => DeliveryOutcome {
            sent: true,
            target: "weread".to_string(),
            // 不是失败：WeRead 报告它已经有这个文件、保留了原有的副本，
            // 而不是新增一份——对应 Go 版本 `wereadResult.AlreadyExisted`。
            detail: result
                .already_existed
                .then(|| "already on the WeRead shelf".to_string()),
            error: None,
        },
        Err(err) => DeliveryOutcome {
            sent: false,
            target: "weread".to_string(),
            detail: None,
            error: Some(err.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_targets_default_to_disabled() {
        let targets = DeliveryTargets::default();
        assert!(!targets.kindle);
        assert!(!targets.weread);
    }
}
