//! 通用确认对话框（盖在当前页面上）。对应 Go 的 `confirmationDialog`。
//!
//! 打开时焦点在 Cancel 上，所以误按两次 Enter 不会执行破坏性操作；←/→ 或 Tab 切换；
//! Enter 确认；Esc 取消。确认后先关闭自己，再执行 `on_confirm` 导航——所以
//! `Nav::Action(list_id, ..)` 到达书单时，对话框已经不在栈里。

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::keys;
use crate::page::{Cx, Nav, Page, ScreenId, new_id};
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg};

pub struct ConfirmPage {
    id: ScreenId,
    title: String,
    name: String,
    id_line: Option<String>,
    note: Option<String>,
    action: String,
    danger: bool,
    /// 焦点是否在确认按钮上（初始为 false = Cancel）。
    action_focused: bool,
    on_confirm: Option<Nav>,
}

impl ConfirmPage {
    pub fn new(title: &str, name: &str, action: &str, danger: bool, on_confirm: Nav) -> Self {
        Self {
            id: new_id(),
            title: title.to_string(),
            name: name.to_string(),
            id_line: None,
            note: None,
            action: action.to_string(),
            danger,
            action_focused: false,
            on_confirm: Some(on_confirm),
        }
    }

    pub fn id_line(mut self, id: &str) -> Self {
        if !id.is_empty() {
            self.id_line = Some(id.to_string());
        }
        self
    }

    pub fn note(mut self, note: &str) -> Self {
        if !note.is_empty() {
            self.note = Some(note.to_string());
        }
        self
    }
}

impl Page for ConfirmPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn overlay(&self) -> bool {
        true
    }

    fn on_key(&mut self, key: KeyEvent, _cx: &Cx) -> Nav {
        match keys::name(&key).as_str() {
            "esc" | "ctrl+c" => Nav::Pop,
            "left" | "right" | "tab" | "shift+tab" | "h" | "l" => {
                self.action_focused = !self.action_focused;
                Nav::None
            }
            "enter" => {
                if self.action_focused {
                    // 只能确认一次：on_confirm 被取走后再按 Enter 只会关闭。
                    match self.on_confirm.take() {
                        Some(nav) => Nav::Many(vec![Nav::Pop, nav]),
                        None => Nav::Pop,
                    }
                } else {
                    Nav::Pop
                }
            }
            _ => Nav::None,
        }
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        if area.width < 32 || area.height < 14 {
            widgets::lines(
                f,
                area,
                vec![Line::from(Span::styled(
                    text::truncate("Enlarge window; Esc cancels", area.width as usize),
                    fg(th.title),
                ))],
            );
            return;
        }
        let inner_w = 52.min(area.width as usize - 6);
        let surface = Style::default().bg(th.surface.color()).fg(th.title.color());
        let mut lines: Vec<Line<'static>> = vec![
            Line::from(Span::styled(
                self.title.clone(),
                bold(th.title).bg(th.surface.color()),
            )),
            Line::raw(""),
            Line::from(Span::styled(
                text::truncate(&text::clean(&self.name), inner_w),
                surface,
            )),
        ];
        if let Some(id) = &self.id_line {
            lines.push(Line::from(Span::styled(
                text::truncate(&format!("ID: {id}"), inner_w),
                surface,
            )));
        }
        if let Some(note) = &self.note {
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                text::truncate(&text::clean(note), inner_w),
                surface,
            )));
        }
        lines.push(Line::raw(""));
        lines.push(widgets::button_row(
            &[
                ("Cancel", !self.action_focused, false),
                (&self.action, self.action_focused, self.danger),
            ],
            surface,
            th,
        ));
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "←/→ select · Enter · Esc",
            fg(th.muted).bg(th.surface.color()),
        )));

        let h = lines.len() as u16 + 4; // 边框 2 + 上下内边距 2
        let inner = widgets::dialog(f, area, inner_w as u16 + 4, h, th);
        widgets::lines(
            f,
            Rect::new(
                inner.x,
                inner.y + 1,
                inner.width,
                inner.height.saturating_sub(1),
            ),
            lines,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::key;
    use crate::page::Action;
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

    fn page() -> ConfirmPage {
        ConfirmPage::new(
            "Delete?",
            "Dune",
            "Delete",
            true,
            Nav::Action(7, Action::DeleteSelected),
        )
    }

    #[test]
    fn enter_on_the_initial_focus_cancels_without_running_the_action() {
        let mut p = page();
        assert!(
            matches!(p.on_key(key(KeyCode::Enter), &cx()), Nav::Pop),
            "Cancel 初始聚焦：直接回车只能取消"
        );
    }

    #[test]
    fn confirming_pops_then_runs_the_action_exactly_once() {
        let mut p = page();
        p.on_key(key(KeyCode::Right), &cx());
        match p.on_key(key(KeyCode::Enter), &cx()) {
            Nav::Many(v) => {
                assert!(matches!(v[0], Nav::Pop));
                assert!(matches!(v[1], Nav::Action(7, Action::DeleteSelected)));
            }
            _ => panic!("expected Many"),
        }
        // 重复按 Enter（例如按键重复）不能再次触发。
        assert!(matches!(p.on_key(key(KeyCode::Enter), &cx()), Nav::Pop));
    }

    #[test]
    fn esc_always_cancels_even_when_the_action_is_focused() {
        let mut p = page();
        p.on_key(key(KeyCode::Tab), &cx());
        assert!(matches!(p.on_key(key(KeyCode::Esc), &cx()), Nav::Pop));
    }

    #[test]
    fn dialog_shows_title_name_id_and_both_buttons() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let p = ConfirmPage::new("Download this book?", "Dune", "Download", false, Nav::None)
            .id_line("1:abc")
            .note("Saved to /tmp");
        let screen = screen_text(&draw(80, 24, |f| p.render(f, f.area(), &th)));
        for want in [
            "Download this book?",
            "Dune",
            "ID: 1:abc",
            "Saved to /tmp",
            "Cancel",
            "Download",
            "Esc",
        ] {
            assert!(screen.contains(want), "missing {want:?}\n{screen}");
        }
    }

    #[test]
    fn small_terminal_degrades_to_a_one_line_prompt() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let screen = screen_text(&draw(30, 10, |f| page().render(f, f.area(), &th)));
        assert!(screen.contains("Enlarge window"));
    }
}
