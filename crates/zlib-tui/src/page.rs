//! 页面框架：事件、后台任务消息、`Page` trait 与导航指令。
//!
//! 架构对应 Go 版本的 shell（`shell.go`）：外壳持有一个页面栈，每个页面是一个独立的
//! 状态机。Go 用 “generation” 丢弃过期的异步结果；这里每个页面有唯一 `ScreenId`，
//! 后台任务携带发起者的 id，结果按 id 路由给栈里的对应页面——页面已被弹出则结果被丢弃，
//! 而还留在栈里的页面（例如被下载对话框盖住的书单）仍能收到自己的迟到结果，
//! 这等价于 Go 的 `adoptStaleResult`，但不需要特殊分支。

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui_image::protocol::Protocol;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::AbortHandle;
use zlib_app::{AppContext, AppError, DownloadOutcome};
use zlib_eapi::{Book, Client, CoverError, DomainCheck, UserProfile};

use crate::theme::Theme;

pub type ScreenId = u64;

/// 外壳自己的任务（登录态变化等）使用的 id；页面 id 从 1 开始。
pub const APP_ID: ScreenId = 0;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn new_id() -> ScreenId {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// 错误以 `Arc` 传递：`AppError` 不可 Clone，而消息要在通道里移动、页面里保存、重绘时读取。
pub type Err = Arc<AppError>;

/// 书单里的一行：书籍 + 一条附注（历史页放下载日期，其它为空）。
#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub book: Book,
    pub note: String,
}

#[derive(Debug, Default)]
pub struct BookPage {
    pub entries: Vec<Entry>,
    pub page: u32,
    pub total_pages: u32,
}

pub enum TaskMsg {
    LoggedIn(Result<Arc<Client>, Err>),
    LoggedOut(Result<(), Err>),
    Books {
        page: u32,
        result: Result<BookPage, Err>,
    },
    Detail {
        key: String,
        result: Result<Box<Book>, Err>,
    },
    /// 一张封面加载完成。成功时已经编码好，渲染时可以直接画（见 `cover.rs`）。
    Cover {
        url: String,
        result: Result<Box<Protocol>, CoverError>,
    },
    Profile(Result<UserProfile, Err>),
    Progress {
        downloaded: u64,
        total: Option<u64>,
    },
    Downloaded(Result<DownloadOutcome, Err>),
    Deleted(Result<(), Err>),
    Probe {
        index: usize,
        check: DomainCheck,
    },
    /// 切换域名的结果：已登录时带回用新域名重建的客户端。
    DomainSwitched(Result<(String, Option<Arc<Client>>), Err>),
    MirrorChecked(DomainCheck),
    MirrorSaved(Result<String, Err>),
    MirrorRemoved(Result<String, Err>),
    DirSaved(Result<PathBuf, Err>),
}

pub enum Event {
    Key(KeyEvent),
    Paste(String),
    Resize(u16, u16),
    Tick,
    Task(ScreenId, TaskMsg),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Error,
}

/// 由确认对话框转发给某个页面的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// 书单：用户确认下载所选书籍 → 打开目录选择。
    DownloadSelected,
    /// 历史页：用户确认从下载历史里删除所选书籍。
    DeleteSelected,
    /// 域名页：用户确认信任并保存刚检查过的镜像。
    TrustMirror,
    /// 域名页：用户确认移除所选镜像。
    RemoveMirror,
}

pub enum Nav {
    None,
    /// 弹出栈顶页面。
    Pop,
    Push(Box<dyn Page>),
    /// 用新页面替换栈顶。
    Replace(Box<dyn Page>),
    Quit,
    Notice(Tone, String),
    SetTheme(String),
    /// 主题选择器的实时预览；`None` 恢复已生效的主题。
    PreviewTheme(Option<String>),
    LoggedIn(Arc<Client>),
    SetClient(Option<Arc<Client>>),
    Logout,
    /// 像在命令面板里输入的一样执行一条命令（`/search dune`）。
    Run(String),
    /// 把动作转发给指定页面。
    Action(ScreenId, Action),
    /// 打开域名页；关闭后重新执行 `resume`（连接错误页的 `d` 键）。
    SwitchDomain(String),
    Many(Vec<Nav>),
}

impl Nav {
    pub fn error(message: impl Into<String>) -> Nav {
        Nav::Notice(Tone::Error, message.into())
    }
    pub fn success(message: impl Into<String>) -> Nav {
        Nav::Notice(Tone::Success, message.into())
    }
    pub fn info(message: impl Into<String>) -> Nav {
        Nav::Notice(Tone::Info, message.into())
    }
}

/// 页面能用到的外壳环境：事件通道、当前客户端、终端尺寸。每次分发事件时由外壳新建一份（克隆成本很低）。
#[derive(Clone)]
pub struct Cx {
    pub tx: UnboundedSender<Event>,
    pub client: Option<Arc<Client>>,
    pub width: u16,
    pub height: u16,
    /// 应用上下文：配置目录、环境、家目录都从它来。页面通过它使用各个服务
    ///（`cx.app.settings()`、`cx.app.login()`……）；没有任何全局的"默认上下文"。
    /// 要把它带进后台任务时先克隆一份（克隆只复制一个 `Arc`）。
    pub app: AppContext,
}

impl Cx {
    /// 在后台运行一个任务，完成后把结果作为 `Event::Task(id, ..)` 发回。
    /// 返回的 `AbortHandle` 让页面能在关闭/取消时中止任务。
    pub fn spawn<F>(&self, id: ScreenId, fut: F) -> AbortHandle
    where
        F: Future<Output = TaskMsg> + Send + 'static,
    {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let msg = fut.await;
            // 接收端关闭意味着程序正在退出，丢弃结果即可。
            let _ = tx.send(Event::Task(id, msg));
        })
        .abort_handle()
    }
}

pub trait Page {
    fn id(&self) -> ScreenId;
    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav;
    fn on_paste(&mut self, _text: &str, _cx: &Cx) -> Nav {
        Nav::None
    }
    fn on_task(&mut self, _msg: TaskMsg, _cx: &Cx) -> Nav {
        Nav::None
    }
    fn on_tick(&mut self, _now: Instant, _cx: &Cx) -> Nav {
        Nav::None
    }
    fn on_action(&mut self, _action: Action, _cx: &Cx) -> Nav {
        Nav::None
    }
    fn on_resize(&mut self, _cx: &Cx) {}
    /// 压在上面的页面被关闭、这一页重新成为栈顶时调用（例如设置页在目录选择器关闭后刷新显示）。
    fn on_resume(&mut self, _cx: &Cx) {}
    /// 页面被弹出/替换时调用：中止仍在运行的后台任务。
    fn on_close(&mut self) {}
    fn render(&self, f: &mut Frame, area: Rect, th: &Theme);
    /// 在所有页面和叠层都画完之后，往终端里画图片（封面）。默认什么都不画。
    ///
    /// 不能和文字一起放在 `render` 里：终端图片协议的图像不会被"变暗"，也可能穿透后面画的
    /// 对话框。所以外壳只在这一页是栈顶、且没有叠层和命令面板时才调用它；有叠层时图片根本
    /// 不画，`render` 留下的占位空白就是它此刻的样子。
    fn render_images(&self, _f: &mut Frame, _area: Rect) {}
    /// 对话框类页面：渲染时先画下面的页面（变暗），再画自己。
    fn overlay(&self) -> bool {
        false
    }
    /// Ctrl+K 是否打开命令面板（书单页为真）。
    fn opens_palette(&self) -> bool {
        false
    }
}
