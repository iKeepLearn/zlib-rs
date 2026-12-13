//! 领域错误：只描述"输入违反了领域规则"。
//!
//! 传输失败（连接不上、被反爬拦截、HTTP 状态异常……）不在这里——那些属于
//! `zlib-eapi` 的 `ClientError`，它通过 `#[from]` 把 [`DomainError`] 包进去。
//! 这样领域层的函数返回的错误里不会出现 `reqwest::Error`，领域层也就不必依赖 HTTP 库。

#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    /// 调用方没有给出书籍 ID。
    #[error("no book ID provided")]
    NoId,

    /// 搜索关键词为空。
    #[error("search query is empty")]
    EmptyQuery,

    /// 短语搜索至少需要两个词。
    #[error("phrase search requires at least 2 words")]
    PhraseMinWords,

    /// 域名既不是内置的 Z-Library 域名，也不是用户信任的镜像。
    #[error("domain {0:?} is neither a built-in Z-Library domain nor one of your trusted mirrors")]
    DomainNotAllowed(String),

    /// 域名写法不合规：必须是不带账号、端口、路径、查询串、片段的 HTTPS 源。
    #[error("domain must be an HTTPS origin without credentials, port, path, query, or fragment")]
    InvalidDomainOrigin,

    /// 书籍引用不是 `id:hash` 形式。
    #[error("book ID must use id:hash format")]
    InvalidBookRef,

    /// 下载历史的删除端点只接受纯数字 ID。
    #[error("history deletion requires a numeric book ID")]
    NonNumericBookId,
}
