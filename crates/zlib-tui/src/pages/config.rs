//! 设置首页（`/config`）与下载目录设置页（`/config download`）。
//!
//! Rust 版目前可配置的是域名与默认下载目录；两处改动都立即写入 config.json。
//! 设置页在子页面关闭后（`on_resume`）重新读取显示的值，所以改完回来看到的就是新值。

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use zlib_app::AppContext;

use crate::keys;
use crate::page::{Cx, Nav, Page, ScreenId, new_id};
use crate::pages::dir_picker::DirPicker;
use crate::pages::domain::DomainPage;
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg, list_row};

/// 当前默认下载目录的显示文字。
fn download_dir_label(app: &AppContext) -> String {
    match app.settings().download_dir() {
        Some(p) => p.display().to_string(),
        None => "Current directory".to_string(),
    }
}

pub struct ConfigPage {
    id: ScreenId,
    cursor: usize,
    domain: String,
    download: String,
}

impl ConfigPage {
    pub fn new(app: &AppContext) -> Self {
        Self {
            id: new_id(),
            cursor: 0,
            domain: app.domains().current_domain(),
            download: download_dir_label(app),
        }
    }

    fn items(&self) -> [(&'static str, &str); 2] {
        [
            ("Domain", &self.domain),
            ("Download directory", &self.download),
        ]
    }
}

impl Page for ConfigPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_resume(&mut self, cx: &Cx) {
        self.domain = cx.app.domains().current_domain();
        self.download = download_dir_label(&cx.app);
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        match keys::name(&key).as_str() {
            "esc" | "q" | "ctrl+c" => Nav::Pop,
            "up" | "k" => {
                self.cursor = self.cursor.saturating_sub(1);
                Nav::None
            }
            "down" | "j" => {
                self.cursor = (self.cursor + 1).min(1);
                Nav::None
            }
            "enter" => match self.cursor {
                0 => Nav::Push(Box::new(DomainPage::new(cx, None))),
                _ => Nav::Push(Box::new(DownloadSettingsPage::new(&cx.app))),
            },
            _ => Nav::None,
        }
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let body = widgets::screen(
            f,
            area,
            th,
            "Settings",
            "Saved to config.json",
            "",
            &[("↑/↓", "select"), ("enter", "open"), ("esc", "back")],
        );
        let w = body.width as usize;
        let mut lines: Vec<Line<'static>> = Vec::new();
        for (i, (label, value)) in self.items().iter().enumerate() {
            let selected = i == self.cursor;
            lines.push(list_row(label, selected, w, th));
            lines.push(Line::from(Span::styled(
                format!("    {}", text::truncate(value, w.saturating_sub(4))),
                fg(th.muted),
            )));
        }
        widgets::lines(f, body, lines);
    }
}

pub struct DownloadSettingsPage {
    id: ScreenId,
    dir: String,
    env_override: Option<String>,
}

impl DownloadSettingsPage {
    pub fn new(app: &AppContext) -> Self {
        Self {
            id: new_id(),
            dir: download_dir_label(app),
            // 目录是不是被环境变量定下来的，由设置的"来源"回答，不再自己去读一遍环境。
            env_override: app
                .settings()
                .download_dir_env()
                .map(|dir| dir.display().to_string()),
        }
    }
}

impl Page for DownloadSettingsPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_resume(&mut self, cx: &Cx) {
        self.dir = download_dir_label(&cx.app);
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        match keys::name(&key).as_str() {
            "esc" | "q" | "ctrl+c" => Nav::Pop,
            "enter" | "e" | "c" => Nav::Push(Box::new(DirPicker::for_setting(&cx.app))),
            _ => Nav::None,
        }
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let status = match &self.env_override {
            Some(v) => format!("ZLIB_DOWNLOAD_DIR={v} overrides the saved directory"),
            None => String::new(),
        };
        let body = widgets::screen(
            f,
            area,
            th,
            "Download directory",
            "Where downloaded books are saved by default",
            &status,
            &[("enter", "change"), ("esc", "back")],
        );
        let w = body.width as usize;
        let mut lines: Vec<Line<'static>> = vec![Line::from(Span::styled("Folder", fg(th.muted)))];
        for l in text::hard_wrap(&self.dir, w.max(1)) {
            lines.push(Line::from(Span::styled(l, bold(th.title))));
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(widgets::button(
            "Change folder",
            true,
            false,
            th,
        )));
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

    fn th() -> Theme {
        named_theme(DEFAULT_THEME).unwrap()
    }

    fn cx() -> Cx {
        let (tx, _rx) = unbounded_channel();
        Cx {
            tx,
            client: None,
            width: 90,
            height: 24,
            app: crate::test_support::app(),
        }
    }

    #[test]
    fn config_lists_both_settings_with_their_current_values() {
        let page = ConfigPage {
            id: 1,
            cursor: 0,
            domain: "https://z-lib.gd".into(),
            download: "/data/books".into(),
        };
        let screen = screen_text(&draw(90, 24, |f| page.render(f, f.area(), &th())));
        for want in [
            "Domain",
            "https://z-lib.gd",
            "Download directory",
            "/data/books",
        ] {
            assert!(screen.contains(want), "missing {want:?}\n{screen}");
        }
    }

    #[test]
    fn selection_is_clamped_to_the_two_entries() {
        let mut page = ConfigPage {
            id: 1,
            cursor: 0,
            domain: String::new(),
            download: String::new(),
        };
        for _ in 0..5 {
            page.on_key(key(KeyCode::Down), &cx());
        }
        assert_eq!(page.cursor, 1);
        for _ in 0..5 {
            page.on_key(key(KeyCode::Up), &cx());
        }
        assert_eq!(page.cursor, 0);
    }

    #[tokio::test]
    async fn enter_opens_the_selected_settings_page() {
        let mut page = ConfigPage {
            id: 1,
            cursor: 1,
            domain: String::new(),
            download: String::new(),
        };
        assert!(matches!(
            page.on_key(key(KeyCode::Enter), &cx()),
            Nav::Push(_)
        ));
        page.cursor = 0;
        assert!(matches!(
            page.on_key(key(KeyCode::Enter), &cx()),
            Nav::Push(_)
        ));
    }

    #[test]
    fn download_page_opens_the_directory_chooser_and_closes_on_esc() {
        let mut page = DownloadSettingsPage {
            id: 1,
            dir: "/data".into(),
            env_override: None,
        };
        assert!(matches!(
            page.on_key(key(KeyCode::Enter), &cx()),
            Nav::Push(_)
        ));
        assert!(matches!(page.on_key(key(KeyCode::Esc), &cx()), Nav::Pop));
    }

    #[test]
    fn env_override_is_called_out_on_the_download_page() {
        let page = DownloadSettingsPage {
            id: 1,
            dir: "/data".into(),
            env_override: Some("/tmp/x".into()),
        };
        let screen = screen_text(&draw(100, 24, |f| page.render(f, f.area(), &th())));
        assert!(
            screen.contains("ZLIB_DOWNLOAD_DIR=/tmp/x overrides"),
            "{screen}"
        );
    }

    #[test]
    fn a_long_directory_wraps_instead_of_being_cut() {
        let long = format!("/{}", "segment/".repeat(15));
        let page = DownloadSettingsPage {
            id: 1,
            dir: long.clone(),
            env_override: None,
        };
        let out = draw(40, 20, |f| page.render(f, f.area(), &th()));
        let shown: String = out
            .iter()
            .map(|l| l.trim().to_string())
            .collect::<Vec<_>>()
            .join("");
        assert!(shown.contains(&long), "完整路径要能在多行里读到");
    }

    #[test]
    fn rendering_never_panics_on_small_terminals() {
        let th = th();
        for (w, h) in [(1u16, 1u16), (20, 6), (200, 5)] {
            draw(w, h, |f| {
                ConfigPage {
                    id: 1,
                    cursor: 0,
                    domain: "d".into(),
                    download: "x".into(),
                }
                .render(f, f.area(), &th)
            });
            draw(w, h, |f| {
                DownloadSettingsPage {
                    id: 1,
                    dir: "d".into(),
                    env_override: None,
                }
                .render(f, f.area(), &th)
            });
        }
    }

    // ---- 设置页只使用传进来的应用上下文 -------------------------------------------
    //
    // 页面只能通过 `Cx` 里的 `AppContext` 使用配置和环境，没有全局入口可以绕过它：
    // 如果页面自己去读环境变量，这些测试会得到错误的结果。

    fn app_with_env(env: &[(&str, &str)]) -> (tempfile::TempDir, AppContext) {
        let root = tempfile::tempdir().unwrap();
        let app = AppContext::for_tests_with_env(root.path(), env.iter().copied());
        (root, app)
    }

    #[test]
    fn download_settings_get_the_env_override_from_the_context_not_the_process() {
        let (_root, app) = app_with_env(&[("ZLIB_DOWNLOAD_DIR", "/from-env")]);
        let page = DownloadSettingsPage::new(&app);
        assert_eq!(page.env_override.as_deref(), Some("/from-env"));
        assert_eq!(page.dir, "/from-env");
        // 另一个没有这个变量的上下文：没有覆盖提示。
        let plain = DownloadSettingsPage::new(&crate::test_support::app());
        assert_eq!(plain.env_override, None);
    }

    #[test]
    fn the_download_label_shows_the_saved_directory_or_the_current_one() {
        let (root, app) = app_with_env(&[]);
        assert_eq!(download_dir_label(&app), "Current directory");
        let saved = app.settings().set_download_dir(root.path()).unwrap();
        assert_eq!(download_dir_label(&app), saved.display().to_string());
    }

    #[test]
    fn the_config_page_shows_the_context_domain_and_refreshes_when_resumed() {
        let (_root, app) = app_with_env(&[]);
        let mut page = ConfigPage::new(&app);
        assert_eq!(page.domain, "https://z-lib.gd");

        // 从域名页回来：on_resume 要重新读，显示刚保存的新域名。
        app.settings()
            .set_preferred_domain("https://z-lib.fm")
            .unwrap();
        let cx = Cx {
            app: app.clone(),
            ..cx()
        };
        page.on_resume(&cx);
        assert_eq!(page.domain, "https://z-lib.fm");
    }
}
