//! 主题选择器：输入过滤，↑/↓ 实时预览，Enter 保存，Esc 取消（先清过滤，再退出并恢复原主题）。

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use zlib_app::AppContext;

use crate::input::TextInput;
use crate::keys;
use crate::page::{Cx, Nav, Page, ScreenId, new_id};
use crate::theme::{THEME_ORDER, Theme, named_theme};
use crate::widgets::{self, fg, list_row};

pub struct ThemePage {
    id: ScreenId,
    filter: TextInput,
    cursor: usize,
    offset: usize,
    /// 打开时生效的主题名（取消时恢复，也用来标记当前项）。
    current: String,
    /// 环境变量 `ZLIB_THEME` 覆盖时的提示。
    override_env: Option<String>,
}

impl ThemePage {
    pub fn new(app: &AppContext, current: &str) -> Self {
        let cursor = THEME_ORDER.iter().position(|n| *n == current).unwrap_or(0);
        Self {
            id: new_id(),
            filter: TextInput::new(),
            cursor,
            offset: 0,
            current: current.to_string(),
            override_env: app.settings().theme_override(),
        }
    }

    fn visible(&self) -> Vec<&'static str> {
        let needle = self.filter.value().to_lowercase();
        THEME_ORDER
            .iter()
            .copied()
            .filter(|n| needle.is_empty() || n.contains(&needle))
            .collect()
    }

    fn selected(&self) -> Option<&'static str> {
        self.visible().get(self.cursor).copied()
    }

    fn preview(&self) -> Nav {
        match self.selected() {
            Some(name) => Nav::PreviewTheme(Some(name.to_string())),
            None => Nav::None,
        }
    }

    fn rows(height: u16) -> usize {
        (height as usize).saturating_sub(8).max(1)
    }

    fn ensure_visible(&mut self, rows: usize) {
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if self.cursor >= self.offset + rows {
            self.offset = self.cursor + 1 - rows;
        }
    }
}

impl Page for ThemePage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        let count = self.visible().len();
        let rows = Self::rows(cx.height);
        match keys::name(&key).as_str() {
            "esc" | "ctrl+c" => {
                if !self.filter.is_empty() && keys::name(&key) == "esc" {
                    self.filter.set_value("");
                    self.cursor = THEME_ORDER
                        .iter()
                        .position(|n| *n == self.current)
                        .unwrap_or(0);
                    self.ensure_visible(rows);
                    return self.preview();
                }
                return Nav::Many(vec![Nav::PreviewTheme(None), Nav::Pop]);
            }
            "enter" => {
                return match self.selected() {
                    Some(name) => Nav::Many(vec![Nav::SetTheme(name.to_string()), Nav::Pop]),
                    None => Nav::None,
                };
            }
            "up" if count > 0 => self.cursor = (self.cursor + count - 1) % count,
            "down" if count > 0 => self.cursor = (self.cursor + 1) % count,
            "pgup" => self.cursor = self.cursor.saturating_sub(rows),
            "pgdown" => self.cursor = (self.cursor + rows).min(count.saturating_sub(1)),
            "home" => self.cursor = 0,
            "end" => self.cursor = count.saturating_sub(1),
            _ => {
                if self.filter.handle_key(&key) {
                    self.cursor = 0;
                    self.offset = 0;
                }
            }
        }
        self.ensure_visible(rows);
        self.preview()
    }

    fn on_paste(&mut self, pasted: &str, _cx: &Cx) -> Nav {
        self.filter.insert_str(pasted);
        self.cursor = 0;
        self.offset = 0;
        self.preview()
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let names = self.visible();
        let status = match (&self.override_env, self.selected()) {
            (Some(env), Some(sel)) if env != sel => {
                format!("ZLIB_THEME={env} overrides the saved preference")
            }
            _ if names.is_empty() => "No matching themes".to_string(),
            _ => format!("Theme {} of {}", self.cursor + 1, names.len()),
        };
        let body = widgets::screen(
            f,
            area,
            th,
            "Theme",
            "Type to filter · previews as you move",
            &status,
            &[("↑/↓", "preview"), ("enter", "select"), ("esc", "cancel")],
        );
        if body.height < 2 {
            return;
        }
        let w = body.width as usize;
        let mut lines: Vec<Line<'static>> = vec![{
            let mut spans = vec![Span::styled("> ", fg(th.accent))];
            spans.extend(self.filter.spans(w.saturating_sub(2), true, th));
            Line::from(spans)
        }];
        lines.push(Line::raw(""));
        let rows = (body.height as usize).saturating_sub(2);
        for (i, name) in names.iter().enumerate().skip(self.offset).take(rows) {
            let marker = if *name == self.current {
                " (current)"
            } else {
                ""
            };
            let label = format!("{name}{marker}");
            let mut line = list_row(&label, i == self.cursor, w.saturating_sub(10), th);
            // 色块：accent / link / success / error，直观看到这个主题长什么样。
            if let Some(t) = named_theme(name) {
                for c in [t.accent, t.link, t.success, t.error] {
                    line.spans.push(Span::styled("██", fg(c)));
                }
                line.spans.push(Span::raw(" "));
            }
            lines.push(line);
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

    #[test]
    fn opens_on_the_current_theme() {
        let page = ThemePage::new(&crate::test_support::app(), "nord");
        assert_eq!(page.selected(), Some("nord"));
    }

    #[test]
    fn moving_previews_the_new_selection() {
        let mut page = ThemePage::new(&crate::test_support::app(), "catppuccin-mocha");
        match page.on_key(key(KeyCode::Down), &cx()) {
            Nav::PreviewTheme(Some(name)) => assert_eq!(name, "gruvbox-dark"),
            _ => panic!("expected a preview"),
        }
    }

    #[test]
    fn filtering_narrows_the_list_and_previews_the_first_match() {
        let mut page = ThemePage::new(&crate::test_support::app(), "catppuccin-mocha");
        let mut last = Nav::None;
        for c in "solar".chars() {
            last = page.on_key(key(KeyCode::Char(c)), &cx());
        }
        assert_eq!(page.visible(), vec!["solarized-dark", "solarized-light"]);
        assert!(matches!(last, Nav::PreviewTheme(Some(ref n)) if n == "solarized-dark"));
    }

    #[test]
    fn esc_clears_the_filter_first_then_restores_and_closes() {
        let mut page = ThemePage::new(&crate::test_support::app(), "nord");
        page.on_key(key(KeyCode::Char('x')), &cx());
        assert!(
            matches!(
                page.on_key(key(KeyCode::Esc), &cx()),
                Nav::PreviewTheme(Some(_))
            ),
            "第一次 Esc 只清过滤"
        );
        assert!(page.filter.is_empty());
        match page.on_key(key(KeyCode::Esc), &cx()) {
            Nav::Many(v) => {
                assert!(
                    matches!(v[0], Nav::PreviewTheme(None)),
                    "取消必须恢复原主题"
                );
                assert!(matches!(v[1], Nav::Pop));
            }
            _ => panic!("expected restore + pop"),
        }
    }

    #[test]
    fn enter_saves_the_selected_theme_and_closes() {
        let mut page = ThemePage::new(&crate::test_support::app(), "nord");
        match page.on_key(key(KeyCode::Enter), &cx()) {
            Nav::Many(v) => assert!(matches!(&v[0], Nav::SetTheme(n) if n == "nord")),
            _ => panic!("expected SetTheme"),
        }
    }

    #[test]
    fn enter_with_no_match_does_nothing() {
        let mut page = ThemePage::new(&crate::test_support::app(), "nord");
        for c in "qqqq".chars() {
            page.on_key(key(KeyCode::Char(c)), &cx());
        }
        assert!(matches!(page.on_key(key(KeyCode::Enter), &cx()), Nav::None));
    }

    #[test]
    fn render_marks_the_current_theme_and_selection() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let page = ThemePage::new(&crate::test_support::app(), "dracula");
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th)));
        assert!(screen.contains("> dracula (current)"), "{screen}");
        assert!(screen.contains("██"));
    }

    #[test]
    fn the_env_override_notice_comes_from_the_given_context() {
        let root = tempfile::tempdir().unwrap();
        let app = AppContext::for_tests_with_env(root.path(), [("ZLIB_THEME", "dracula")]);
        assert_eq!(
            ThemePage::new(&app, "nord").override_env.as_deref(),
            Some("dracula")
        );
        // 另一个没有这个变量的上下文：没有覆盖提示。
        assert_eq!(
            ThemePage::new(&crate::test_support::app(), "nord").override_env,
            None
        );
    }
}
