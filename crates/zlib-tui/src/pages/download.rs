//! 下载页：进度 → 完成（显示完整保存路径 + Back）或失败（`r` 重试，用同一本书和同一目录）。
//!
//! 进行中 Esc / Ctrl+C 取消（中止后台任务）；完成页停留到用户按 Back；
//! 失败页不会自动重试。进度回调被节流到约 80ms 一次——下载是按数据块回调的，
//! 不节流会用成千上万条消息淹没事件循环。错误里的签名 URL 一律隐藏。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use tokio::task::AbortHandle;
use zlib_app::{DeliveryTargets, DownloadOutcome};
use zlib_eapi::Client;

use crate::keys;
use crate::netfail;
use crate::page::{Cx, Err, Event, Nav, Page, ScreenId, TaskMsg, new_id};
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

enum State {
    Running {
        downloaded: u64,
        total: Option<u64>,
        started: Instant,
    },
    Done(Box<DownloadOutcome>),
    Failed(Err),
}

pub struct DownloadPage {
    id: ScreenId,
    client: Arc<Client>,
    book_ref: String,
    title: String,
    dir: PathBuf,
    state: State,
    task: Option<AbortHandle>,
    tick: usize,
    scroll: usize,
}

impl DownloadPage {
    pub fn start(
        cx: &Cx,
        client: Arc<Client>,
        book_ref: String,
        title: String,
        dir: PathBuf,
    ) -> Self {
        let mut page = Self {
            id: new_id(),
            client,
            book_ref,
            title,
            dir,
            state: State::Running {
                downloaded: 0,
                total: None,
                started: Instant::now(),
            },
            task: None,
            tick: 0,
            scroll: 0,
        };
        page.spawn(cx);
        page
    }

    fn spawn(&mut self, cx: &Cx) {
        self.state = State::Running {
            downloaded: 0,
            total: None,
            started: Instant::now(),
        };
        self.scroll = 0;
        let (client, book_ref, dir, tx, id) = (
            self.client.clone(),
            self.book_ref.clone(),
            self.dir.clone(),
            cx.tx.clone(),
            self.id,
        );
        let app = cx.app.clone();
        self.task = Some(cx.spawn(id, async move {
            let mut last_sent: Option<Instant> = None;
            let result = app
                .downloads()
                .download_and_deliver(
                    &client,
                    &book_ref,
                    &dir,
                    DeliveryTargets::default(),
                    move |downloaded, total| {
                        // 节流：最后一块（downloaded == total）必须发出，保证进度条能走到 100%。
                        let finished = total == Some(downloaded);
                        if finished || last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                            last_sent = Some(Instant::now());
                            let _ =
                                tx.send(Event::Task(id, TaskMsg::Progress { downloaded, total }));
                        }
                    },
                )
                .await;
            TaskMsg::Downloaded(result.map_err(Arc::new))
        }));
    }

    fn path_lines(&self, width: usize) -> Vec<String> {
        match &self.state {
            State::Done(o) => text::hard_wrap(&o.file_path.display().to_string(), width.max(1)),
            _ => Vec::new(),
        }
    }
}

impl Page for DownloadPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        let name = keys::name(&key);
        match &self.state {
            State::Running { .. } => {
                if matches!(name.as_str(), "esc" | "ctrl+c") {
                    if let Some(task) = self.task.take() {
                        task.abort();
                    }
                    return Nav::Many(vec![Nav::Pop, Nav::info("Download cancelled")]);
                }
            }
            State::Done(_) => match name.as_str() {
                "enter" | "esc" | "q" | "ctrl+c" => return Nav::Pop,
                "up" | "k" => self.scroll = self.scroll.saturating_sub(1),
                "down" | "j" => {
                    let max = self
                        .path_lines((cx.width as usize).saturating_sub(2))
                        .len()
                        .saturating_sub(1);
                    self.scroll = (self.scroll + 1).min(max);
                }
                _ => {}
            },
            State::Failed(_) => match name.as_str() {
                "r" => self.spawn(cx),
                "esc" | "q" | "ctrl+c" => return Nav::Pop,
                _ => {}
            },
        }
        Nav::None
    }

    fn on_task(&mut self, msg: TaskMsg, _cx: &Cx) -> Nav {
        match msg {
            TaskMsg::Progress { downloaded, total } => {
                if let State::Running {
                    downloaded: d,
                    total: t,
                    ..
                } = &mut self.state
                {
                    *d = downloaded;
                    *t = total;
                }
            }
            TaskMsg::Downloaded(result) => {
                self.task = None;
                self.state = match result {
                    Ok(outcome) => State::Done(Box::new(outcome)),
                    Err(e) => State::Failed(e),
                };
            }
            _ => {}
        }
        Nav::None
    }

    fn on_tick(&mut self, _now: Instant, _cx: &Cx) -> Nav {
        self.tick = self.tick.wrapping_add(1);
        Nav::None
    }

    fn on_close(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let w = area.width as usize;
        match &self.state {
            State::Running {
                downloaded,
                total,
                started,
            } => {
                let body = widgets::screen(
                    f,
                    area,
                    th,
                    "Downloading",
                    &text::clean(&self.title),
                    "",
                    &[("esc", "cancel")],
                );
                let bar_w = body.width.min(60) as usize;
                let secs = started.elapsed().as_secs_f64().max(0.001);
                let speed = format!(
                    "{}/s",
                    text::human_bytes((*downloaded as f64 / secs) as u64)
                );
                let (fraction, label) = match total {
                    Some(t) if *t > 0 => (
                        *downloaded as f64 / *t as f64,
                        format!(
                            "{} / {} · {}% · {speed}",
                            text::human_bytes(*downloaded),
                            text::human_bytes(*t),
                            (*downloaded * 100 / t).min(100)
                        ),
                    ),
                    _ => (0.0, format!("{} · {speed}", text::human_bytes(*downloaded))),
                };
                let mut lines = vec![
                    Line::from(Span::styled(
                        format!("{} Downloading…", widgets::spinner(self.tick)),
                        fg(th.accent),
                    )),
                    Line::raw(""),
                ];
                if total.is_some() {
                    lines.push(widgets::progress_line(
                        bar_w, fraction, th.accent, th.surface,
                    ));
                }
                lines.push(Line::from(Span::styled(
                    text::truncate(&label, w),
                    fg(th.title),
                )));
                widgets::lines(f, body, lines);
            }
            State::Done(outcome) => {
                let body = widgets::screen(
                    f,
                    area,
                    th,
                    "Download complete",
                    &text::clean(&outcome.book_name),
                    "",
                    &[("enter", "back"), ("↑/↓", "scroll path")],
                );
                let path_w = body.width.saturating_sub(2) as usize;
                let mut lines = vec![
                    Line::from(Span::styled("✓ Saved", bold(th.success))),
                    Line::from(Span::styled(
                        text::human_bytes(outcome.size_bytes),
                        fg(th.muted),
                    )),
                    Line::raw(""),
                ];
                // 路径可能很长：窗口放不下时 ↑/↓ 滚动，Back 按钮固定在路径之后的最后两行。
                let room = (body.height as usize)
                    .saturating_sub(lines.len() + 2)
                    .max(1);
                let all = self.path_lines(path_w);
                let start = self.scroll.min(all.len().saturating_sub(room));
                for l in all.iter().skip(start).take(room) {
                    lines.push(Line::from(Span::styled(l.clone(), fg(th.title))));
                }
                lines.push(Line::raw(""));
                lines.push(Line::from(widgets::button("Back", true, false, th)));
                widgets::lines(f, body, lines);
            }
            State::Failed(err) => {
                let view = netfail::load_error(err, w, false, "Download failed", th);
                let body = widgets::screen(
                    f,
                    area,
                    th,
                    "Download failed",
                    &text::clean(&self.title),
                    "",
                    &view.bindings,
                );
                widgets::lines(f, body, view.lines);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{ctrl, key};
    use crate::theme::{DEFAULT_THEME, named_theme};
    use crate::widgets::testing::{draw, screen_text};
    use crossterm::event::KeyCode;
    use tokio::sync::mpsc::unbounded_channel;
    use zlib_eapi::ClientError;

    fn th() -> Theme {
        named_theme(DEFAULT_THEME).unwrap()
    }

    fn cx() -> Cx {
        let (tx, _rx) = unbounded_channel();
        Cx {
            tx,
            client: None,
            width: 80,
            height: 24,
            app: crate::test_support::app(),
        }
    }

    fn page(state: State) -> DownloadPage {
        DownloadPage {
            id: 1,
            client: Arc::new(Client::builder().build().unwrap()),
            book_ref: "1:h".into(),
            title: "Dune".into(),
            dir: PathBuf::from("/tmp"),
            state,
            task: None,
            tick: 0,
            scroll: 0,
        }
    }

    fn running(downloaded: u64, total: Option<u64>) -> State {
        State::Running {
            downloaded,
            total,
            started: Instant::now(),
        }
    }

    fn done(path: &str) -> State {
        State::Done(Box::new(DownloadOutcome {
            book_id: "1".into(),
            book_name: "Dune".into(),
            file_path: PathBuf::from(path),
            size_bytes: 2048,
            deliveries: vec![],
        }))
    }

    #[test]
    fn progress_is_shown_with_a_percentage_when_the_total_is_known() {
        let p = page(running(5 * 1024 * 1024, Some(10 * 1024 * 1024)));
        let screen = screen_text(&draw(80, 24, |f| p.render(f, f.area(), &th())));
        assert!(
            screen.contains("5.0 MB / 10.0 MB") && screen.contains("50%"),
            "{screen}"
        );
        assert!(screen.contains('━'));
    }

    #[test]
    fn unknown_total_shows_bytes_without_a_bar_or_percentage() {
        let p = page(running(1024, None));
        let screen = screen_text(&draw(80, 24, |f| p.render(f, f.area(), &th())));
        assert!(screen.contains("1.0 KB") && !screen.contains('%') && !screen.contains('━'));
    }

    #[test]
    fn progress_messages_update_only_a_running_download() {
        let mut p = page(running(0, None));
        p.on_task(
            TaskMsg::Progress {
                downloaded: 10,
                total: Some(100),
            },
            &cx(),
        );
        assert!(matches!(
            p.state,
            State::Running {
                downloaded: 10,
                total: Some(100),
                ..
            }
        ));
        // 完成之后迟到的进度消息不能把状态改回去。
        p.on_task(
            TaskMsg::Downloaded(Ok(DownloadOutcome {
                book_id: "1".into(),
                book_name: "Dune".into(),
                file_path: "/x".into(),
                size_bytes: 1,
                deliveries: vec![],
            })),
            &cx(),
        );
        p.on_task(
            TaskMsg::Progress {
                downloaded: 99,
                total: Some(100),
            },
            &cx(),
        );
        assert!(matches!(p.state, State::Done(_)));
    }

    #[test]
    fn esc_cancels_a_running_download_and_says_so() {
        let mut p = page(running(1, None));
        match p.on_key(key(KeyCode::Esc), &cx()) {
            Nav::Many(v) => {
                assert!(matches!(v[0], Nav::Pop));
                assert!(matches!(&v[1], Nav::Notice(_, m) if m == "Download cancelled"));
            }
            _ => panic!("expected cancel"),
        }
        let mut p = page(running(1, None));
        assert!(matches!(p.on_key(ctrl('c'), &cx()), Nav::Many(_)));
    }

    #[test]
    fn completion_page_shows_the_full_saved_path_and_stays_until_back() {
        let p = page(done("/home/me/Books/Dune (Frank Herbert).epub"));
        let screen = screen_text(&draw(80, 24, |f| p.render(f, f.area(), &th())));
        assert!(
            screen.contains("/home/me/Books/Dune (Frank Herbert).epub"),
            "{screen}"
        );
        assert!(screen.contains("Back") && screen.contains("2.0 KB"));
        let mut p = page(done("/x"));
        assert!(matches!(p.on_key(key(KeyCode::Enter), &cx()), Nav::Pop));
        let mut p = page(done("/x"));
        assert!(
            matches!(p.on_key(key(KeyCode::Char('z')), &cx()), Nav::None),
            "其它键不会误关闭完成页"
        );
    }

    #[test]
    fn a_long_path_wraps_and_scrolls_instead_of_being_cut() {
        let long = format!("/{}/book.epub", "very-long-directory-name/".repeat(8));
        let mut p = page(done(&long));
        let cx = Cx {
            width: 40,
            height: 12,
            ..cx()
        };
        let lines = p.path_lines(38);
        assert!(
            lines.len() > 3 && lines.concat() == long,
            "整条路径都要保留"
        );
        for _ in 0..20 {
            p.on_key(key(KeyCode::Down), &cx);
        }
        assert_eq!(p.scroll, lines.len() - 1, "滚动被限制在路径范围内");
        let screen = screen_text(&draw(40, 12, |f| p.render(f, f.area(), &th())));
        assert!(screen.contains("Back"), "Back 按钮始终可见");
    }

    #[tokio::test]
    async fn failure_stays_on_its_page_and_retry_restarts_the_same_download() {
        let err = Arc::new(zlib_app::AppError::Client(ClientError::DownloadFailed(
            "server sent a web page".into(),
        )));
        let mut p = page(State::Failed(err));
        let screen = screen_text(&draw(80, 24, |f| p.render(f, f.area(), &th())));
        assert!(
            screen.contains("r retry") && screen.contains("esc back"),
            "{screen}"
        );
        assert!(!screen.contains("d domain"), "下载页没有 d 键");
        p.on_key(key(KeyCode::Char('r')), &cx());
        assert!(matches!(p.state, State::Running { .. }));
        assert_eq!(p.book_ref, "1:h");
        assert_eq!(p.dir, PathBuf::from("/tmp"), "重试沿用同一本书和同一目录");
    }

    #[test]
    fn download_errors_never_show_signed_urls() {
        let err = Arc::new(zlib_app::AppError::Client(ClientError::DownloadFailed(
            "GET https://cdn.example/f?token=SECRET failed".into(),
        )));
        let p = page(State::Failed(err));
        let screen = screen_text(&draw(80, 24, |f| p.render(f, f.area(), &th())));
        assert!(
            !screen.contains("SECRET") && !screen.contains("cdn.example"),
            "{screen}"
        );
    }

    #[test]
    fn connection_failure_names_the_domain_command_instead_of_offering_d() {
        let err = Arc::new(zlib_app::AppError::Client(ClientError::RedirectLoop));
        let p = page(State::Failed(err));
        let screen = screen_text(&draw(90, 24, |f| p.render(f, f.area(), &th())));
        assert!(screen.contains("/config domain"), "{screen}");
    }

    #[test]
    fn rendering_never_panics_on_tiny_terminals() {
        let th = th();
        for (w, h) in [(1u16, 1u16), (20, 5), (30, 8)] {
            draw(w, h, |f| {
                page(running(5, Some(10))).render(f, f.area(), &th)
            });
            draw(w, h, |f| page(done("/a/b")).render(f, f.area(), &th));
            draw(w, h, |f| {
                page(State::Failed(Arc::new(zlib_app::AppError::Client(
                    ClientError::NotLoggedIn,
                ))))
                .render(f, f.area(), &th)
            });
        }
    }
}
