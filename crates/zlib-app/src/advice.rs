//! 错误语义：把"出了什么错"翻译成"用户下一步该做什么"。
//!
//! # 为什么放在 app 层
//!
//! 同一个错误，命令行、终端界面、MCP 三个前端要给出的**下一步建议**是一样的：
//! 会话过期了要重新登录，镜像被反爬拦截了要换域名，微信读书导入结果不确定时要先去书架上核对。
//! 变的只是**怎么说**——命令行写一句人话，MCP 要写成 agent 能照着执行的指令
//! （并且不能让 agent 去向用户要密码），终端界面则是一组恢复按键。
//!
//! 以前"哪个错误对应哪条建议"这件事由每个前端各自用 `match` 判断，CLI 和 MCP 各有一张
//! WeRead 提示表，措辞已经开始分叉，新增一种错误时编译器也不会提醒你漏改了哪一边。
//!
//! 现在分成两步：
//!
//! 1. **分类**只在这里做一次：[`AppError::advice`] / [`advice_of`] 返回一个 [`Advice`]；
//! 2. **渲染**留在前端：各自对 [`Advice`] 做**穷尽**的 `match`（不写 `_` 分支）。
//!    以后新增一个变体，所有前端都会编译失败，直到补上自己的说法。
//!
//! 这里**不放任何面向用户的文案**。文案属于展示，不属于业务用例。
//!
//! # 没有建议就是 `None`
//!
//! 大多数错误（配置文件损坏、输入不合法、服务端业务应答……）没有一条通用的"下一步"，
//! 此时返回 `None`，前端照常显示错误本身。不要为了"每个错误都有建议"而硬编。

use std::error::Error;

use zlib_domain::RemoteError;
use zlib_eapi::{ClientError, DomainError};
use zlib_weread::WeReadError;

use crate::errors::AppError;

/// 用户（或代用户行动的 agent）下一步该做什么。变体按**动作**命名，而不是按错误命名：
/// 不同的错误可以建议同一个动作，前端关心的是动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Advice {
    // ---- Z-Library -------------------------------------------------------
    /// 还没有登录。
    SignIn,
    /// 已保存的会话过期了或被服务端撤销，需要重新登录。
    SignInAgain,
    /// 当前镜像被反爬拦截（DiamWall、513/517），换一个可达的域名。
    SwitchDomain,
    /// 当前域名不在允许列表里（既不是内置域名，也不是用户信任的镜像）。
    /// 和 [`Advice::SwitchDomain`] 的区别：这里不是对方拦了我们，是我们自己拒绝向它发请求，
    /// 所以前端不应该说"被 DiamWall 拦截"。
    UseAllowedDomain,
    /// 网络层失败（连不上、超时、被掐断），检查网络或换一个域名。
    CheckConnection,

    // ---- 微信读书 --------------------------------------------------------
    /// 还没有登录微信读书。
    WeReadSignIn,
    /// 微信读书不再接受已保存的登录。
    WeReadSignInAgain,
    /// 微信读书要求在手机上完成一步验证。
    WeReadVerifyOnPhone,
    /// 导入结果不确定（请求发出去了，但没拿到确认）。**自动重试可能被计为又一次导入**，
    /// 所以前端必须建议先去手机上的书架核对，不要自动重试。
    WeReadCheckShelf,
    /// 书架已满（免费账号最多保留 200 本导入的书），需要腾出空间或等待。
    WeReadFreeShelfSpace,
    /// 触发了频率限制，稍后再试。
    WeReadWait,
    /// 文件无法被解析成电子书，检查文件或转成 EPUB。
    WeReadCheckFile,
    /// 文件太大，转成 EPUB、压缩或拆分。
    WeReadShrinkFile,
}

impl Advice {
    /// 传输/协议层错误的建议。
    ///
    /// 注意 `RedirectLoop`、`DownloadStalled` 在 TUI 里被当作连接问题展示，但它们目前没有
    /// 通用的"下一步"（CLI、MCP 都不给提示），所以这里保持 `None`，不扩大行为。
    pub fn for_client_error(err: &ClientError) -> Option<Advice> {
        match err {
            ClientError::NotLoggedIn => Some(Advice::SignIn),
            ClientError::SessionExpired => Some(Advice::SignInAgain),
            ClientError::BotProtection { .. } => Some(Advice::SwitchDomain),
            ClientError::Domain(DomainError::DomainNotAllowed(_)) => Some(Advice::UseAllowedDomain),
            ClientError::Network { .. } => Some(Advice::CheckConnection),
            _ => None,
        }
    }

    /// 远端服务错误（新通道）的建议。映射与 [`Advice::for_client_error`] 完全一致——
    /// 迁移期间同一个失败不管走哪个通道，前端给出的建议都必须相同。
    pub fn for_remote_error(err: &RemoteError) -> Option<Advice> {
        match err {
            RemoteError::NotLoggedIn => Some(Advice::SignIn),
            RemoteError::SessionExpired => Some(Advice::SignInAgain),
            RemoteError::BotProtection { .. } => Some(Advice::SwitchDomain),
            RemoteError::Domain(DomainError::DomainNotAllowed(_)) => Some(Advice::UseAllowedDomain),
            RemoteError::Unreachable { .. } => Some(Advice::CheckConnection),
            _ => None,
        }
    }

    /// 微信读书错误的建议。没有专门建议的错误（二维码过期、接口错误……）返回 `None`。
    pub fn for_weread_error(err: &WeReadError) -> Option<Advice> {
        match err {
            WeReadError::NotLoggedIn => Some(Advice::WeReadSignIn),
            WeReadError::SessionExpired => Some(Advice::WeReadSignInAgain),
            WeReadError::VerificationRequired => Some(Advice::WeReadVerifyOnPhone),
            WeReadError::ImportUnconfirmed(_) => Some(Advice::WeReadCheckShelf),
            WeReadError::ImportLimit(_) => Some(Advice::WeReadFreeShelfSpace),
            WeReadError::RateLimited(_) => Some(Advice::WeReadWait),
            WeReadError::ImportParseFailed => Some(Advice::WeReadCheckFile),
            WeReadError::FileTooLarge(_) => Some(Advice::WeReadShrinkFile),
            _ => None,
        }
    }
}

impl AppError {
    /// 这个错误对应的下一步建议；没有通用建议时为 `None`。
    pub fn advice(&self) -> Option<Advice> {
        match self {
            AppError::Remote(err) => Advice::for_remote_error(err),
            AppError::WeRead(err) => Advice::for_weread_error(err),
            _ => None,
        }
    }
}

/// 检查**这一层**错误本身是不是已知的、有建议的错误类型。
///
/// 同时接受 [`AppError`] 和裸 [`ClientError`]：直接调用 `zlib-eapi` 方法的地方，`?` 包进
/// `anyhow::Error` 的是后者；经过 `zlib-app` 用例的地方是前者。以前 CLI 要写两个 `downcast`
/// 分支，漏掉任何一个，对应的调用路径就永远得不到建议。
///
/// 只看传入的这一层，不沿 `source()` 往下找。前端如果持有的是 `anyhow::Error`
/// （可能被 `.context()` 包过），请用它自己的 `chain()` 逐层调用：
/// `err.chain().find_map(zlib_app::advice_of)`。
pub fn advice_of(err: &(dyn Error + 'static)) -> Option<Advice> {
    if let Some(app) = err.downcast_ref::<AppError>() {
        return app.advice();
    }
    if let Some(client) = err.downcast_ref::<ClientError>() {
        return Advice::for_client_error(client);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个真实的 `reqwest::Error`：非法 URL 会让 `build()` 失败，不需要任何网络。
    fn reqwest_error() -> reqwest::Error {
        reqwest::Client::new()
            .get("not a url")
            .build()
            .expect_err("an invalid URL must fail to build")
    }

    /// 一个传输层错误经过 `?` 进入 `AppError` 之后的建议（真实路径：`From<ClientError> for AppError`）。
    fn client(err: ClientError) -> Option<Advice> {
        AppError::from(err).advice()
    }

    fn weread(err: WeReadError) -> Option<Advice> {
        AppError::WeRead(err).advice()
    }

    #[test]
    fn session_errors_ask_for_a_sign_in() {
        assert_eq!(client(ClientError::NotLoggedIn), Some(Advice::SignIn));
        assert_eq!(
            client(ClientError::SessionExpired),
            Some(Advice::SignInAgain)
        );
    }

    #[test]
    fn a_blocked_mirror_and_a_refused_domain_are_different_advice() {
        // 前端对这两者的说法不同：一个是"对方拦了我们（DiamWall）"，一个是"我们拒绝去访问它"。
        // 如果有人把它们合并成同一个变体，MCP 会对一个不在允许列表里的域名说"被 DiamWall 拦截"。
        let blocked = client(ClientError::BotProtection {
            status_code: 513,
            url: "https://z-lib.gd/eapi/book/search".into(),
        });
        let refused = client(ClientError::Domain(DomainError::DomainNotAllowed(
            "evil.example".into(),
        )));
        assert_eq!(blocked, Some(Advice::SwitchDomain));
        assert_eq!(refused, Some(Advice::UseAllowedDomain));
    }

    #[test]
    fn network_failures_suggest_checking_the_connection() {
        let err = ClientError::network_from(reqwest_error());
        assert_eq!(client(err), Some(Advice::CheckConnection));
    }

    #[test]
    fn other_domain_rule_violations_have_no_advice() {
        // 空关键词、书籍引用格式不对……是调用方的输入问题，不是"换个域名"能解决的。
        for e in [
            DomainError::EmptyQuery,
            DomainError::InvalidBookRef,
            DomainError::NonNumericBookId,
            DomainError::InvalidDomainOrigin,
        ] {
            assert_eq!(client(ClientError::Domain(e.clone())), None, "{e:?}");
        }
    }

    #[test]
    fn client_errors_without_a_generic_next_step_have_no_advice() {
        // RedirectLoop / DownloadStalled 在 TUI 里按连接问题展示，但 CLI、MCP 目前都不给提示，
        // 这一批不改变这个行为。
        for e in [
            ClientError::RedirectLoop,
            ClientError::DownloadStalled(std::time::Duration::from_secs(120)),
            ClientError::LoginFailed("bad credentials".into()),
            ClientError::EapiRejected("nope".into()),
            ClientError::ChallengeFailed,
        ] {
            let text = e.to_string();
            assert_eq!(client(e), None, "{text}");
        }
    }

    #[test]
    fn every_weread_error_with_a_next_step_maps_to_its_own_action() {
        let table = [
            (WeReadError::NotLoggedIn, Advice::WeReadSignIn),
            (WeReadError::SessionExpired, Advice::WeReadSignInAgain),
            (
                WeReadError::VerificationRequired,
                Advice::WeReadVerifyOnPhone,
            ),
            (
                WeReadError::ImportUnconfirmed("lost reply".into()),
                Advice::WeReadCheckShelf,
            ),
            (WeReadError::ImportLimit(None), Advice::WeReadFreeShelfSpace),
            (
                WeReadError::ImportLimit(Some("tomorrow".into())),
                Advice::WeReadFreeShelfSpace,
            ),
            (WeReadError::RateLimited(None), Advice::WeReadWait),
            (WeReadError::ImportParseFailed, Advice::WeReadCheckFile),
            (
                WeReadError::FileTooLarge("big.txt".into()),
                Advice::WeReadShrinkFile,
            ),
        ];
        for (err, expected) in table {
            let text = err.to_string();
            assert_eq!(weread(err), Some(expected), "{text}");
        }
    }

    #[test]
    fn weread_errors_without_a_next_step_have_no_advice() {
        for e in [
            WeReadError::QrExpired,
            WeReadError::QrDeclined,
            WeReadError::UnsupportedFormat,
            WeReadError::InvalidJson("x".into()),
            WeReadError::Other("odd".into()),
        ] {
            let text = e.to_string();
            assert_eq!(weread(e), None, "{text}");
        }
    }

    #[test]
    fn app_errors_that_are_not_from_a_remote_service_have_no_advice() {
        assert_eq!(AppError::InvalidInput("bad".into()).advice(), None);
        assert_eq!(AppError::InvalidIsbn("x".into()).advice(), None);
        assert_eq!(AppError::NoMetadataQuery.advice(), None);
        assert_eq!(AppError::NoChangesSelected.advice(), None);
    }

    #[test]
    fn advice_of_accepts_both_a_bare_client_error_and_an_app_error() {
        // 这正是 CLI 以前要写两个 downcast 分支的原因：两种类型都会出现在 `anyhow::Error` 里。
        let bare = ClientError::SessionExpired;
        assert_eq!(advice_of(&bare), Some(Advice::SignInAgain));

        let wrapped = AppError::from(ClientError::SessionExpired);
        assert_eq!(advice_of(&wrapped), Some(Advice::SignInAgain));

        let weread = AppError::WeRead(WeReadError::RateLimited(None));
        assert_eq!(advice_of(&weread), Some(Advice::WeReadWait));
    }

    #[test]
    fn advice_of_ignores_unrelated_error_types() {
        let io = std::io::Error::other("disk on fire");
        assert_eq!(advice_of(&io), None);
    }

    // ---- 裸 `ClientError` 和 `AppError` 必须给出相同的建议 ------------------------------

    /// 能不联网构造的每个 `ClientError` 变体，每次调用都新建一个（`ClientError` 不是 `Clone`）。
    fn client_errors() -> Vec<ClientError> {
        vec![
            ClientError::LoginFailed("bad".into()),
            ClientError::NotLoggedIn,
            ClientError::SessionExpired,
            ClientError::Domain(DomainError::EmptyQuery),
            ClientError::Domain(DomainError::DomainNotAllowed("evil.example".into())),
            ClientError::BotProtection {
                status_code: 513,
                url: "https://z-lib.gd/x".into(),
            },
            ClientError::ChallengeFailed,
            ClientError::RedirectLoop,
            ClientError::HttpStatus {
                status: 502,
                url: "https://z-lib.gd/y".into(),
            },
            ClientError::MirrorUnverified,
            ClientError::EapiRejected("nope".into()),
            ClientError::DownloadFailed("disk full".into()),
            ClientError::DownloadStalled(std::time::Duration::from_secs(120)),
            ClientError::Io(std::io::Error::other("disk on fire")),
            ClientError::network_from(reqwest_error()),
        ]
    }

    #[test]
    fn a_bare_client_error_and_the_app_error_always_give_the_same_advice() {
        // 失败模式：直接调用 `zlib-eapi` 的地方（裸 `ClientError`，走 `for_client_error`）和经过
        // app 用例的地方（`AppError::Remote`，走 `for_remote_error`）对同一个失败建议不同的下一步，
        // 用户就会在不同的命令里看到互相矛盾的提示。
        for (bare, wrapped) in client_errors().into_iter().zip(client_errors()) {
            let text = bare.to_string();
            let via_bare = advice_of(&bare);
            let via_app = AppError::from(wrapped).advice();
            assert_eq!(via_bare, via_app, "{text}");
        }
    }

    #[test]
    fn the_remote_channel_maps_each_actionable_failure_to_its_advice() {
        let remote = |e: RemoteError| AppError::Remote(e).advice();
        assert_eq!(remote(RemoteError::NotLoggedIn), Some(Advice::SignIn));
        assert_eq!(
            remote(RemoteError::SessionExpired),
            Some(Advice::SignInAgain)
        );
        assert_eq!(
            remote(RemoteError::BotProtection {
                status_code: 513,
                url: String::new()
            }),
            Some(Advice::SwitchDomain)
        );
        assert_eq!(
            remote(RemoteError::Domain(DomainError::DomainNotAllowed(
                "x".into()
            ))),
            Some(Advice::UseAllowedDomain)
        );
        // 连不上的每一种原因都建议"检查网络"，不因为原因不同而丢掉建议。
        for kind in [
            zlib_domain::UnreachableKind::Timeout,
            zlib_domain::UnreachableKind::HandshakeTimeout,
            zlib_domain::UnreachableKind::Dns,
            zlib_domain::UnreachableKind::Other,
        ] {
            assert_eq!(
                remote(RemoteError::Unreachable {
                    host: "z-lib.gd".into(),
                    kind,
                    message: "m".into(),
                    detail: "d".into(),
                }),
                Some(Advice::CheckConnection),
                "{kind:?}"
            );
        }
        assert_eq!(remote(RemoteError::RedirectLoop), None);
        assert_eq!(remote(RemoteError::EapiRejected("x".into())), None);
    }
}
