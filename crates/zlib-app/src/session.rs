//! 会话句柄：前端拿着它去使用 Z-Library 的各个操作。
//!
//! # 为什么需要它
//!
//! 以前 `LoginApi::load_client()` 把 `zlib_eapi::Client`（带 `reqwest` 的传输层客户端）直接交给前端，
//! 前端再自己去调 `client.search(..)`、匹配 `ClientError` 的变体。结果是三个前端都认识 HTTP 适配器，
//! TUI 甚至要把错误链拼成文本去猜是哪一种连接失败。
//!
//! [`Session`] 只暴露前端真正用到的八个操作，错误统一成 [`AppError`]：远端失败是
//! [`AppError::Remote`]（里面是 `zlib-domain` 的语义错误 [`RemoteError`]，不含任何 HTTP 库的类型），
//! 所以 `advice()` 对它直接可用。前端不需要知道 `zlib-eapi` 的存在。
//!
//! # 边界
//!
//! `Session` **不**暴露底层的 `Client`（没有 `Deref`，也没有从 `Client` 构造的公开入口）：
//! 前端拿到真实会话的唯一办法是 [`crate::LoginApi::login`] / [`crate::LoginApi::load_session`]
//!（另有仅供测试的 [`Session::for_tests`]），能做的事只有下面这几个方法。
//! `DownloadApi`、封面服务需要底层客户端时，在 `zlib-app` 内部用 [`Session::client`]（`pub(crate)`）。

use std::sync::Arc;

use zlib_domain::{
    Book, DownloadHistoryResult, RemoteError, SearchOptions, SearchResult, UserProfile,
};
use zlib_eapi::{Client, ClientBuilder, ClientError};

use crate::errors::{AppError, Result};

/// 一个已经就绪的 Z-Library 会话。克隆很便宜（共享同一个 `Arc`），可以放心带进后台任务。
#[derive(Clone)]
pub struct Session {
    client: Arc<Client>,
}

impl Session {
    pub(crate) fn new(client: Client) -> Self {
        Self {
            client: Arc::new(client),
        }
    }

    /// 一个没有登录、使用默认选项的会话，只供测试使用，前端的测试可以不依赖 `zlib-eapi`
    /// 就得到一个会话。
    ///
    /// 需要登录的操作会在联网之前返回 [`RemoteError::NotLoggedIn`]，但 `search` 不要求登录：
    /// 用非空关键词调用 [`Session::search`] 仍然会访问网络。不要在生产代码里用它。
    #[doc(hidden)]
    pub fn for_tests() -> Self {
        Self::new(
            ClientBuilder::new()
                .build()
                .expect("building a client with default options never fails"),
        )
    }

    /// 当前使用的域名（规范化后的 `https://host`）。
    pub fn domain(&self) -> &str {
        self.client.domain()
    }

    /// app 内部（下载、封面）需要底层客户端时用。**不要**把它再交给前端。
    pub(crate) fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// 搜索书籍。空关键词是 [`RemoteError::Domain`]，不会发起任何请求。
    pub async fn search(
        &self,
        query: &str,
        page: u32,
        limit: u32,
        opts: Option<&SearchOptions>,
    ) -> Result<SearchResult> {
        self.client
            .search(query, page, limit, opts)
            .await
            .map_err(remote)
    }

    /// 取书籍详情。`book_ref` 是 `id:hash` 形式。
    pub async fn fetch_book(&self, book_ref: &str) -> Result<Book> {
        self.client.fetch_book(book_ref).await.map_err(remote)
    }

    /// 取账户资料与每日下载配额。
    pub async fn profile(&self) -> Result<UserProfile> {
        self.client.profile().await.map_err(remote)
    }

    /// 取下载历史（一页）。
    pub async fn download_history(&self, page: u32) -> Result<DownloadHistoryResult> {
        self.client.download_history(page).await.map_err(remote)
    }

    /// 取账户的推荐书单。
    pub async fn recommended_books(&self) -> Result<Vec<Book>> {
        self.client.recommended_books().await.map_err(remote)
    }

    /// 取最受欢迎书单。
    pub async fn most_popular_books(&self) -> Result<Vec<Book>> {
        self.client.most_popular_books().await.map_err(remote)
    }

    /// 取账户收藏的书籍（一页）。
    pub async fn saved_books(&self, page: u32) -> Result<SearchResult> {
        self.client.saved_books(page).await.map_err(remote)
    }

    /// 删除一条远程下载历史记录，不影响本地已下载的文件。
    pub async fn delete_download_history(&self, book_ref: &str) -> Result<()> {
        self.client
            .delete_download_history(book_ref)
            .await
            .map_err(remote)
    }
}

/// 传输层错误 → 语义错误（适配器在 `From<ClientError> for RemoteError` 里完成分类）。
/// app 内部其它用例（下载……）也用它，保证前端无论走哪个用例都只会收到新通道。
pub(crate) fn remote(err: ClientError) -> AppError {
    AppError::Remote(RemoteError::from(err))
}

#[cfg(test)]
mod tests {
    use zlib_domain::DomainError;

    use super::*;

    #[tokio::test]
    async fn operations_that_need_a_login_report_not_logged_in_without_touching_the_network() {
        // 这个会话没有登录：每个需要登录的操作都在联网之前就返回 NotLoggedIn，
        // 所以这条测试不依赖网络，也不会因为本机有没有登录过而不同。
        let s = Session::for_tests();
        macro_rules! assert_not_logged_in {
            ($call:expr) => {
                assert!(
                    matches!($call.await, Err(AppError::Remote(RemoteError::NotLoggedIn))),
                    stringify!($call)
                )
            };
        }
        assert_not_logged_in!(s.fetch_book("12345:abcdef"));
        assert_not_logged_in!(s.profile());
        assert_not_logged_in!(s.download_history(1));
        assert_not_logged_in!(s.recommended_books());
        assert_not_logged_in!(s.most_popular_books());
        assert_not_logged_in!(s.saved_books(1));
        assert_not_logged_in!(s.delete_download_history("12345"));
    }

    #[tokio::test]
    async fn an_empty_search_is_a_domain_error_on_the_remote_channel() {
        // 搜索不要求登录，但空关键词在发请求之前就被拒绝。
        let s = Session::for_tests();
        let err = s.search("   ", 1, 10, None).await.map(|_| ()).unwrap_err();
        assert!(
            matches!(
                err,
                AppError::Remote(RemoteError::Domain(DomainError::EmptyQuery))
            ),
            "{err:?}"
        );
    }

    #[test]
    fn clones_share_one_client() {
        let a = Session::for_tests();
        let b = a.clone();
        assert!(Arc::ptr_eq(a.client(), b.client()));
        assert_eq!(a.domain(), "https://z-lib.gd");
    }
}
