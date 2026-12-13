//! doctor：并发检查所有已知域名，只列出**可用**的（没有逐行的状态标签），`●` 标出当前域名。
//! 对应 Go 的 `doctor_tui.go`。结果陆续出现；Enter 切换到所选域名；`r` 重新检查。

use std::time::Instant;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use tokio::task::AbortHandle;
use zlib_eapi::DomainCheck;

use crate::keys;
use crate::page::{Cx, Nav, Page, ScreenId, TaskMsg, new_id};
use crate::pages::domain::{is_usable, probe_task, switch_task};
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, fg, list_row};

pub struct DoctorPage {
    id: ScreenId,
    domains: Vec<String>,
    results: Vec<Option<DomainCheck>>,
    focused: Option<String>,
    current: String,
    tasks: Vec<AbortHandle>,
    tick: usize,
}

impl DoctorPage {
    pub fn new(cx: &Cx) -> Self {
        let domains = cx.app.domains().known_domains();
        let mut page = Self {
            id: new_id(),
            results: vec![None; domains.len()],
            domains,
            focused: None,
            current: cx.app.domains().current_domain(),
            tasks: Vec::new(),
            tick: 0,
        };
        page.start(cx);
        page
    }

    fn start(&mut self, cx: &Cx) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
        self.results = vec![None; self.domains.len()];
        for (i, d) in self.domains.clone().into_iter().enumerate() {
            self.tasks.push(probe_task(cx, self.id, i, d));
        }
    }

    fn finished(&self) -> usize {
        self.results.iter().filter(|r| r.is_some()).count()
    }

    /// 可用域名，按已知域名的原顺序。
    fn available(&self) -> Vec<usize> {
        (0..self.results.len())
            .filter(|i| self.results[*i].as_ref().is_some_and(is_usable))
            .collect()
    }

    fn focus_pos(&self, avail: &[usize]) -> usize {
        self.focused
            .as_ref()
            .and_then(|d| avail.iter().position(|i| &self.domains[*i] == d))
            .unwrap_or(0)
    }

    fn move_focus(&mut self, delta: isize) {
        let avail = self.available();
        if avail.is_empty() {
            return;
        }
        let next =
            (self.focus_pos(&avail) as isize + delta).clamp(0, avail.len() as isize - 1) as usize;
        self.focused = Some(self.domains[avail[next]].clone());
    }
}

impl Page for DoctorPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        match keys::name(&key).as_str() {
            "esc" | "q" | "ctrl+c" => return Nav::Pop,
            "up" | "k" => self.move_focus(-1),
            "down" | "j" => self.move_focus(1),
            "r" => self.start(cx),
            "enter" => {
                let avail = self.available();
                if let Some(i) = avail.get(self.focus_pos(&avail)) {
                    let domain = self.domains[*i].clone();
                    if domain == self.current {
                        return Nav::info(format!("Already using {domain}"));
                    }
                    switch_task(cx, self.id, domain);
                }
            }
            _ => {}
        }
        Nav::None
    }

    fn on_task(&mut self, msg: TaskMsg, _cx: &Cx) -> Nav {
        match msg {
            TaskMsg::Probe { index, check } => {
                if self.domains.get(index).is_some_and(|d| *d == check.domain) {
                    self.results[index] = Some(check);
                }
                // 首个可用域名出现时，若还没有焦点就聚焦它。
                if self.focused.is_none() {
                    if let Some(i) = self.available().first() {
                        self.focused = Some(self.domains[*i].clone());
                    }
                }
            }
            TaskMsg::DomainSwitched(Ok((domain, client))) => {
                self.current = domain.clone();
                let mut navs = Vec::new();
                if client.is_some() {
                    navs.push(Nav::SetClient(client));
                }
                navs.push(Nav::success(format!("Using {domain}")));
                return Nav::Many(navs);
            }
            TaskMsg::DomainSwitched(Err(e)) => {
                return Nav::error(text::redact_urls(&text::clean(&e.to_string())));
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
        for t in self.tasks.drain(..) {
            t.abort();
        }
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let total = self.domains.len();
        let done = self.finished();
        let avail = self.available();
        let running = done < total;
        let subtitle = if running {
            format!(
                "{} Checking domains… {done} of {total}",
                widgets::spinner(self.tick)
            )
        } else {
            format!("{} of {total} domains available", avail.len())
        };
        let body = widgets::screen(
            f,
            area,
            th,
            "Doctor",
            &subtitle,
            "",
            &[
                ("↑/↓", "select"),
                ("enter", "use domain"),
                ("r", "re-check"),
                ("esc", "back"),
            ],
        );
        if body.height == 0 {
            return;
        }
        let w = body.width as usize;
        let mut lines: Vec<Line<'static>> = Vec::new();
        let pos = self.focus_pos(&avail);
        for (n, i) in avail.iter().enumerate() {
            let domain = &self.domains[*i];
            let mark = if *domain == self.current { "●" } else { " " };
            lines.push(list_row(&format!("{mark} {domain}"), n == pos, w, th));
        }
        if avail.is_empty() && !running {
            lines.push(Line::from(Span::styled(
                "No working domain found.",
                fg(th.error),
            )));
            lines.push(Line::raw(""));
            for l in text::wrap(
                "Check your network, or set ZLIB_PROXY if you need a proxy, then press r to check again.",
                w,
            ) {
                lines.push(Line::from(Span::styled(l, fg(th.muted))));
            }
        } else if avail.is_empty() {
            lines.push(Line::from(Span::styled(
                "Available domains appear here as they answer.",
                fg(th.muted),
            )));
        }
        widgets::lines(f, body, lines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::key;
    use crate::theme::{DEFAULT_THEME, named_theme};
    use crate::widgets::testing::{draw, screen_text};
    use crossterm::event::KeyCode;
    use tokio::sync::mpsc::unbounded_channel;
    use zlib_eapi::DomainStatus;

    fn th() -> Theme {
        named_theme(DEFAULT_THEME).unwrap()
    }

    fn cx() -> Cx {
        let (tx, _rx) = unbounded_channel();
        Cx {
            tx,
            client: None,
            width: 100,
            height: 30,
            app: crate::test_support::app(),
        }
    }

    fn check(domain: &str, status: DomainStatus, eapi: bool) -> DomainCheck {
        DomainCheck {
            domain: domain.into(),
            status,
            http_status: Some(200),
            final_url: domain.into(),
            detail: String::new(),
            zlib_eapi: eapi,
        }
    }

    fn page(domains: &[&str]) -> DoctorPage {
        DoctorPage {
            id: 1,
            domains: domains.iter().map(|d| d.to_string()).collect(),
            results: vec![None; domains.len()],
            focused: None,
            current: domains.first().map(|d| d.to_string()).unwrap_or_default(),
            tasks: vec![],
            tick: 0,
        }
    }

    #[test]
    fn only_usable_domains_are_listed_and_unavailable_ones_stay_hidden() {
        let mut p = page(&["https://a", "https://b", "https://c"]);
        p.on_task(
            TaskMsg::Probe {
                index: 0,
                check: check("https://a", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        p.on_task(
            TaskMsg::Probe {
                index: 1,
                check: check("https://b", DomainStatus::NetworkError, false),
            },
            &cx(),
        );
        p.on_task(
            TaskMsg::Probe {
                index: 2,
                check: check("https://c", DomainStatus::Healthy, false),
            },
            &cx(),
        );
        assert_eq!(
            p.available(),
            vec![0],
            "200 但不是 Z-Library 应答的 c 也不能列出"
        );
        let screen = screen_text(&draw(100, 24, |f| p.render(f, f.area(), &th())));
        assert!(
            screen.contains("● https://a")
                && !screen.contains("https://b")
                && !screen.contains("https://c"),
            "{screen}"
        );
        assert!(screen.contains("1 of 3 domains available"));
    }

    #[test]
    fn progress_is_shown_while_checks_are_running() {
        let mut p = page(&["https://a", "https://b"]);
        p.on_task(
            TaskMsg::Probe {
                index: 0,
                check: check("https://a", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        let screen = screen_text(&draw(100, 24, |f| p.render(f, f.area(), &th())));
        assert!(screen.contains("Checking domains… 1 of 2"), "{screen}");
    }

    #[test]
    fn first_available_domain_takes_focus_and_arrows_move_between_rows() {
        let mut p = page(&["https://a", "https://b", "https://c"]);
        p.on_task(
            TaskMsg::Probe {
                index: 1,
                check: check("https://b", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        assert_eq!(p.focused.as_deref(), Some("https://b"));
        p.on_task(
            TaskMsg::Probe {
                index: 2,
                check: check("https://c", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        p.on_key(key(KeyCode::Down), &cx());
        assert_eq!(p.focused.as_deref(), Some("https://c"));
        p.on_key(key(KeyCode::Down), &cx());
        assert_eq!(p.focused.as_deref(), Some("https://c"), "到底不再往下");
    }

    #[test]
    fn empty_result_explains_what_to_try() {
        let mut p = page(&["https://a"]);
        p.on_task(
            TaskMsg::Probe {
                index: 0,
                check: check("https://a", DomainStatus::NetworkError, false),
            },
            &cx(),
        );
        let screen = screen_text(&draw(100, 24, |f| p.render(f, f.area(), &th())));
        assert!(
            screen.contains("No working domain found") && screen.contains("ZLIB_PROXY"),
            "{screen}"
        );
    }

    #[test]
    fn a_late_probe_for_a_stale_index_is_ignored() {
        let mut p = page(&["https://a"]);
        p.on_task(
            TaskMsg::Probe {
                index: 0,
                check: check("https://zzz", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        assert!(p.results[0].is_none());
        p.on_task(
            TaskMsg::Probe {
                index: 9,
                check: check("https://a", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        assert_eq!(p.finished(), 0, "越界下标不能 panic，也不能写入");
    }

    #[test]
    fn enter_on_the_current_domain_does_not_switch() {
        let mut p = page(&["https://a"]);
        p.on_task(
            TaskMsg::Probe {
                index: 0,
                check: check("https://a", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        assert!(matches!(
            p.on_key(key(KeyCode::Enter), &cx()),
            Nav::Notice(..)
        ));
    }

    #[test]
    fn esc_leaves_the_page() {
        assert!(matches!(
            page(&[]).on_key(key(KeyCode::Esc), &cx()),
            Nav::Pop
        ));
    }

    #[test]
    fn rendering_never_panics_on_small_terminals() {
        let th = th();
        let mut p = page(&["https://a", "https://b"]);
        p.on_task(
            TaskMsg::Probe {
                index: 0,
                check: check("https://a", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        for (w, h) in [(1u16, 1u16), (20, 6), (40, 8), (150, 50)] {
            draw(w, h, |f| p.render(f, f.area(), &th));
        }
    }
}
