//! 终端界面（库）。可执行文件是 `crates/zlib` 里的 `zlib`，用 `zlib tui` 启动。
//!
//! 启动流程：先尝试从磁盘恢复会话——有会话直接进入首页，没有就打开登录表单。
//! 事件来自三个源，汇合到同一个通道：终端输入（独立线程，因为 `crossterm::event::read`
//! 是阻塞调用）、100ms 的心跳（spinner、防抖、反馈消息过期）、后台任务的结果。
//! 渲染是纯函数 `App::render(&self, frame)`，所以每处理完一批事件整屏重画一次即可。

mod app;
mod cover;
mod home;
mod input;
mod keys;
mod netfail;
mod page;
mod pages;
mod palette;
mod text;
mod theme;
mod widgets;

use std::io::{self, Stdout};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use zlib_app::AppContext;

use crate::app::App;
use crate::page::Event;

type Term = Terminal<CrosstermBackend<Stdout>>;

fn setup_terminal() -> Result<Term> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
    Ok(Terminal::new(CrosstermBackend::new(stdout))?)
}

/// 还原终端。panic 钩子和正常退出都会调用，所以每一步都容忍失败。
fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), DisableBracketedPaste, LeaveAlternateScreen);
}

/// 终端输入线程：`read()` 会阻塞，所以不能放在 tokio 任务里。
/// 接收端关闭（程序退出）时 `send` 失败，线程随之结束。
fn spawn_input_thread(tx: UnboundedSender<Event>) {
    std::thread::spawn(move || {
        while let Ok(raw) = event::read() {
            let forwarded = match raw {
                // Windows 上按下和松开都会产生事件，只处理按下/重复。
                event::Event::Key(key) if key.kind != KeyEventKind::Release => {
                    Some(Event::Key(key))
                }
                event::Event::Paste(text) => Some(Event::Paste(text)),
                event::Event::Resize(w, h) => Some(Event::Resize(w, h)),
                _ => None,
            };
            if let Some(ev) = forwarded {
                if tx.send(ev).is_err() {
                    break;
                }
            }
        }
    });
}

fn spawn_ticker(tx: UnboundedSender<Event>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(100));
        loop {
            interval.tick().await;
            if tx.send(Event::Tick).is_err() {
                break;
            }
        }
    });
}

/// 运行终端界面直到用户退出。出错时终端已经还原，调用方只需要打印错误。
///
/// 运行时由调用方（启动器）创建。注意启动器必须在结束时用 `Runtime::shutdown_timeout`
/// 而不是直接 drop：被中止的域名探测里，DNS 解析线程无法被取消，tokio 默认在运行时 drop
/// 时无限等待它们——DNS 慢时按 Ctrl+C 之后进程会"卡住"。
///
/// `ctx` 是启动器构造的应用上下文：配置、环境、家目录都从它来，这个 crate 不再通过
/// 任何全局的"默认上下文"取得它们。
pub async fn run(ctx: &AppContext) -> Result<()> {
    // 没有会话（或会话域名不再被信任）时得到 None，由 App 打开登录表单。
    let client = ctx.login().load_client().await.ok().map(Arc::new);
    let theme = ctx.settings().theme();

    // panic 时先还原终端再打印，否则 backtrace 会写进备用屏幕、随后消失。
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        default_hook(info);
    }));

    let mut terminal = setup_terminal()?;
    let result = event_loop(&mut terminal, ctx, client, theme).await;
    restore_terminal();
    result
}

async fn event_loop(
    terminal: &mut Term,
    ctx: &AppContext,
    client: Option<Arc<zlib_eapi::Client>>,
    theme: Option<String>,
) -> Result<()> {
    // 探测终端支持的图片协议要向终端发查询、再从 stdin 读回应，所以必须在输入线程启动
    // 之前做（两边抢 stdin 会读到乱码）；此时已经进入原始模式和备用屏幕。
    cover::init(ctx.settings().covers_enabled());

    let (tx, mut rx) = unbounded_channel();
    spawn_input_thread(tx.clone());
    spawn_ticker(tx.clone());

    let size = terminal.size()?;
    let mut app = App::new(
        ctx.clone(),
        tx,
        client,
        (size.width, size.height),
        theme.as_deref(),
    );
    loop {
        terminal.draw(|frame| app.render(frame))?;
        let Some(event) = rx.recv().await else { break };
        app.handle(event);
        // 把已经排队的事件一次处理完再重画：按住方向键或粘贴大段文本时不会每个事件都重画。
        while !app.quit {
            match rx.try_recv() {
                Ok(event) => app.handle(event),
                Err(_) => break,
            }
        }
        if app.quit {
            break;
        }
    }
    Ok(())
}

/// 测试共用的辅助：一个与真实 ~/.config 完全隔离的应用上下文。
///
/// 临时目录故意泄漏（`forget`）：上下文会被克隆到各个页面和后台任务里，
/// 不值得为测试给它再加一个生命周期；体积很小，随系统的临时目录清理。
#[cfg(test)]
mod test_support {
    use zlib_app::AppContext;

    pub fn app() -> AppContext {
        let dir = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(dir.path());
        std::mem::forget(dir);
        ctx
    }
}
