//! 终端 spinner：网络请求较慢时在 stderr 上显示 `⠋ Searching…`，完成后擦掉。
//!
//! 设计要点：
//! - 只在 stderr 是终端时才显示——管道/重定向时不会往日志里写控制字符；
//! - 延迟 150ms 才出现：快速响应不闪烁；
//! - 所有输出都在同一把锁里完成，Drop 时先在锁内标记“已停止”再擦行——
//!   这样即使后台任务正好在打印，也不可能在擦行**之后**再冒出一帧残影。

use std::future::Future;
use std::io::{self, IsTerminal, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::JoinHandle;

const FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
const APPEAR_AFTER: Duration = Duration::from_millis(150);
const FRAME_INTERVAL: Duration = Duration::from_millis(80);
/// 回到行首并清除整行。
const CLEAR_LINE: &str = "\r\x1b[2K";

pub fn frame(index: usize, message: &str) -> String {
    format!("\r{} {message}", FRAMES[index % FRAMES.len()])
}

struct Shared {
    out: Box<dyn Write + Send>,
    /// 为 false 之后不再输出任何内容。
    active: bool,
    /// 是否已经画过至少一帧（没画过就不需要擦行）。
    drawn: bool,
}

pub struct Spinner {
    shared: Option<Arc<Mutex<Shared>>>,
    task: Option<JoinHandle<()>>,
}

impl Spinner {
    /// 在 stderr 上启动；stderr 不是终端时是空操作。
    pub fn start(message: &str) -> Spinner {
        if !io::stderr().is_terminal() {
            return Spinner {
                shared: None,
                task: None,
            };
        }
        Self::start_on(
            Box::new(io::stderr()),
            message,
            APPEAR_AFTER,
            FRAME_INTERVAL,
        )
    }

    /// 在任意写入目标上启动（测试用）。
    fn start_on(
        out: Box<dyn Write + Send>,
        message: &str,
        delay: Duration,
        interval: Duration,
    ) -> Spinner {
        let shared = Arc::new(Mutex::new(Shared {
            out,
            active: true,
            drawn: false,
        }));
        let worker = shared.clone();
        let message = message.to_string();
        let task = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let mut i = 0;
            loop {
                {
                    let mut s = worker.lock().unwrap_or_else(|e| e.into_inner());
                    if !s.active {
                        return;
                    }
                    let _ = s.out.write_all(frame(i, &message).as_bytes());
                    let _ = s.out.flush();
                    s.drawn = true;
                }
                i += 1;
                tokio::time::sleep(interval).await;
            }
        });
        Spinner {
            shared: Some(shared),
            task: Some(task),
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        let Some(shared) = self.shared.take() else {
            return;
        };
        // 先在锁内停掉并擦行，再中止任务：任务要想再画一帧必须先拿到这把锁，而它会看到 active=false。
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        s.active = false;
        if s.drawn {
            let _ = s.out.write_all(CLEAR_LINE.as_bytes());
            let _ = s.out.flush();
        }
        drop(s);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// 在等待 `fut` 期间显示 spinner。
pub async fn with_spinner<T>(message: &str, fut: impl Future<Output = T>) -> T {
    let _spinner = Spinner::start(message);
    fut.await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 可从测试里读取内容的写入目标。
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Capture {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    #[test]
    fn frames_cycle_and_carry_the_message() {
        assert_eq!(frame(0, "Searching…"), "\r⠋ Searching…");
        assert_eq!(frame(FRAMES.len(), "x"), frame(0, "x"), "帧序号循环");
        assert_ne!(frame(0, "x"), frame(1, "x"));
    }

    #[tokio::test]
    async fn fast_operations_never_flash_a_spinner() {
        let out = Capture::default();
        let s = Spinner::start_on(
            Box::new(out.clone()),
            "Searching…",
            Duration::from_millis(200),
            Duration::from_millis(5),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(s);
        assert_eq!(
            out.text(),
            "",
            "在出现延迟之前结束：什么都不该打印（连擦行序列也不该有）"
        );
    }

    #[tokio::test]
    async fn slow_operations_draw_frames_then_erase_the_line() {
        let out = Capture::default();
        let s = Spinner::start_on(
            Box::new(out.clone()),
            "Searching…",
            Duration::from_millis(5),
            Duration::from_millis(5),
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
        drop(s);
        let text = out.text();
        assert!(text.contains("Searching…"), "{text:?}");
        assert!(text.ends_with(CLEAR_LINE), "结束时必须擦掉这一行: {text:?}");
        assert!(
            text.matches("Searching…").count() >= 2,
            "应画出多帧: {text:?}"
        );
    }

    #[tokio::test]
    async fn nothing_is_printed_after_the_line_is_cleared() {
        let out = Capture::default();
        let s = Spinner::start_on(
            Box::new(out.clone()),
            "Searching…",
            Duration::from_millis(1),
            Duration::from_millis(1),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(s);
        let at_drop = out.text();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(out.text(), at_drop, "擦行之后不能再冒出残影帧");
    }

    #[tokio::test]
    async fn with_spinner_returns_the_futures_output_and_is_silent_off_a_terminal() {
        // 测试环境的 stderr 不是终端：空操作，但返回值必须原样传出。
        let value = with_spinner("Working…", async { 41 + 1 }).await;
        assert_eq!(value, 42);
    }

    #[tokio::test]
    async fn errors_propagate_through_with_spinner() {
        let result: Result<(), &str> = with_spinner("Working…", async { Err("boom") }).await;
        assert_eq!(result, Err("boom"));
    }
}
