//! 登录表单：邮箱 + 密码（遮罩）。对应 Go 的 `/login` 内联表单。
//!
//! Tab/↓ 前进，Shift+Tab/↑ 后退；Enter 在邮箱框里前进，在密码框/按钮上提交；Ctrl+S 任何位置提交；
//! Esc 取消。登录失败留在表单上重试；登录进行中只有取消键有效（其它键不会误触发别的东西）。
//! 表单只接受邮箱和密码——导入 Cookie 文件请在 TUI 之外用 `zlib login --cookies`。

use std::sync::Arc;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use tokio::task::AbortHandle;
use zlib_app::AppContext;

use crate::input::TextInput;
use crate::keys;
use crate::netfail;
use crate::page::{Cx, Nav, Page, ScreenId, TaskMsg, new_id};
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg};

const LABEL_W: usize = 10;

pub struct LoginPage {
    id: ScreenId,
    email: TextInput,
    password: TextInput,
    /// 0 邮箱，1 密码，2 按钮。
    focus: usize,
    /// 字段级校验错误：(字段下标, 文案)；编辑该字段时清除。
    field_error: Option<(usize, String)>,
    /// 提交失败的原因，留在表单底部。
    form_error: Option<String>,
    waiting: Option<AbortHandle>,
    tick: usize,
}

impl LoginPage {
    pub fn new(app: &AppContext) -> Self {
        let remembered = app.settings().last_login_email();
        Self::with_email(remembered.as_deref())
    }

    pub fn with_email(email: Option<&str>) -> Self {
        let mut email_input = TextInput::new();
        if let Some(e) = email {
            email_input.set_value(e);
        }
        let mut password = TextInput::masked();
        password.placeholder = String::new();
        // 记住了邮箱就直接从密码框开始。
        let focus = if email.is_some_and(|e| !e.is_empty()) {
            1
        } else {
            0
        };
        Self {
            id: new_id(),
            email: email_input,
            password,
            focus,
            field_error: None,
            form_error: None,
            waiting: None,
            tick: 0,
        }
    }

    fn validate(&self) -> Result<(), (usize, String)> {
        if self.email.value().trim().is_empty() {
            return Err((0, "email is required".into()));
        }
        if self.password.value().is_empty() {
            return Err((1, "password is required".into()));
        }
        Ok(())
    }

    fn submit(&mut self, cx: &Cx) -> Nav {
        if let Err((field, message)) = self.validate() {
            self.focus = field;
            self.field_error = Some((field, message));
            return Nav::None;
        }
        let email = self.email.value().trim().to_string();
        let password = self.password.value();
        self.form_error = None;
        let app = cx.app.clone();
        self.waiting = Some(cx.spawn(self.id, async move {
            // `login` 直接给出前端该用的会话，失败走新通道（`AppError::Remote`）。
            let result = app.login().login(&email, &password, None).await;
            TaskMsg::LoggedIn(result.map_err(Arc::new))
        }));
        Nav::None
    }

    fn focused_input(&mut self) -> Option<&mut TextInput> {
        match self.focus {
            0 => Some(&mut self.email),
            1 => Some(&mut self.password),
            _ => None,
        }
    }
}

impl Page for LoginPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        let name = keys::name(&key);
        if let Some(handle) = &self.waiting {
            // 登录进行中：只有取消有意义。
            if name == "esc" || name == "ctrl+c" {
                handle.abort();
                self.waiting = None;
                self.form_error = Some("Login cancelled".into());
            }
            return Nav::None;
        }
        match name.as_str() {
            "esc" | "ctrl+c" => return Nav::Pop,
            "tab" | "down" => self.focus = (self.focus + 1) % 3,
            "shift+tab" | "up" => self.focus = (self.focus + 2) % 3,
            "ctrl+s" => return self.submit(cx),
            "enter" => {
                if self.focus == 0 {
                    self.focus = 1;
                } else {
                    return self.submit(cx);
                }
            }
            _ => {
                let focus = self.focus;
                if let Some(input) = self.focused_input()
                    && input.handle_key(&key)
                {
                    // 编辑字段后清除它的校验错误。
                    if self.field_error.as_ref().is_some_and(|(f, _)| *f == focus) {
                        self.field_error = None;
                    }
                }
            }
        }
        Nav::None
    }

    fn on_paste(&mut self, pasted: &str, _cx: &Cx) -> Nav {
        if self.waiting.is_none() {
            let focus = self.focus;
            if let Some(input) = self.focused_input() {
                input.insert_str(pasted);
                if self.field_error.as_ref().is_some_and(|(f, _)| *f == focus) {
                    self.field_error = None;
                }
            }
        }
        Nav::None
    }

    fn on_task(&mut self, msg: TaskMsg, cx: &Cx) -> Nav {
        let TaskMsg::LoggedIn(result) = msg else {
            return Nav::None;
        };
        self.waiting = None;
        match result {
            Ok(client) => {
                // 记住邮箱是尽力而为：保存失败不应让刚成功的登录显得失败。
                let _ = cx
                    .app
                    .settings()
                    .remember_login_email(self.email.value().trim());
                Nav::LoggedIn(client)
            }
            Err(err) => {
                // 登录错误留在表单上，焦点回到密码框重试。
                self.form_error = Some(text::redact_urls(&text::clean(&err.to_string())));
                if netfail::is_network(&err) {
                    self.form_error = Some(format!(
                        "{} (use /config domain to pick another domain)",
                        self.form_error.clone().unwrap_or_default()
                    ));
                }
                self.focus = 1;
                Nav::None
            }
        }
    }

    fn on_tick(&mut self, _now: std::time::Instant, _cx: &Cx) -> Nav {
        self.tick = self.tick.wrapping_add(1);
        Nav::None
    }

    fn on_close(&mut self) {
        if let Some(handle) = self.waiting.take() {
            handle.abort();
        }
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let hints: &[(&str, &str)] = if self.waiting.is_some() {
            &[("esc", "cancel")]
        } else {
            &[
                ("tab", "next"),
                ("enter", "continue"),
                ("ctrl+s", "log in"),
                ("esc", "cancel"),
            ]
        };
        let body = widgets::screen(
            f,
            area,
            th,
            "Log in",
            "Z-Library email and password",
            "",
            hints,
        );
        if body.height == 0 {
            return;
        }
        if self.waiting.is_some() {
            widgets::lines(
                f,
                body,
                vec![Line::from(Span::styled(
                    format!("{} Signing in…", widgets::spinner(self.tick)),
                    fg(th.accent),
                ))],
            );
            return;
        }
        let form_w = (body.width as usize).min(60);
        let input_w = form_w.saturating_sub(LABEL_W).max(1);
        let field = |label: &str, input: &TextInput, index: usize| -> Vec<Line<'static>> {
            let focused = self.focus == index;
            let label_style = if focused {
                bold(th.accent)
            } else {
                fg(th.muted)
            };
            let mut spans = vec![Span::styled(text::pad(label, LABEL_W), label_style)];
            spans.extend(input.spans(input_w, focused, th));
            let mut out = vec![Line::from(spans)];
            if let Some((f, message)) = &self.field_error
                && *f == index
            {
                out.push(Line::from(Span::styled(
                    format!(
                        "{}{}",
                        " ".repeat(LABEL_W),
                        text::truncate(message, input_w)
                    ),
                    fg(th.error),
                )));
            }
            out
        };
        let mut lines: Vec<Line<'static>> = Vec::new();
        lines.extend(field("Email", &self.email, 0));
        lines.extend(field("Password", &self.password, 1));
        lines.push(Line::raw(""));
        lines.push(Line::from(widgets::button(
            "Log in",
            self.focus == 2,
            false,
            th,
        )));
        if let Some(error) = &self.form_error {
            lines.push(Line::raw(""));
            for l in text::wrap(&format!("✗ {error}"), form_w) {
                lines.push(Line::from(Span::styled(l, fg(th.error))));
            }
        }
        widgets::lines(f, body, lines);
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

    fn type_str(page: &mut LoginPage, s: &str) {
        for c in s.chars() {
            page.on_key(key(KeyCode::Char(c)), &cx());
        }
    }

    fn th() -> Theme {
        named_theme(DEFAULT_THEME).unwrap()
    }

    #[test]
    fn remembered_email_starts_focus_on_the_password() {
        let page = LoginPage::with_email(Some("me@example.com"));
        assert_eq!(page.focus, 1);
        assert_eq!(page.email.value(), "me@example.com");
        assert_eq!(LoginPage::with_email(None).focus, 0);
    }

    #[test]
    fn empty_email_blocks_submit_with_a_field_error() {
        let mut page = LoginPage::with_email(None);
        page.on_key(ctrl('s'), &cx());
        assert_eq!(page.field_error, Some((0, "email is required".into())));
        assert!(page.waiting.is_none(), "校验失败不应发起登录");
    }

    #[test]
    fn empty_password_blocks_submit_and_focuses_the_password() {
        let mut page = LoginPage::with_email(None);
        type_str(&mut page, "me@example.com");
        page.on_key(key(KeyCode::Enter), &cx()); // 邮箱 → 密码
        assert_eq!(page.focus, 1);
        page.on_key(key(KeyCode::Enter), &cx()); // 密码为空 → 校验失败
        assert_eq!(page.field_error, Some((1, "password is required".into())));
        assert!(page.waiting.is_none());
    }

    #[test]
    fn editing_a_field_clears_only_its_own_error() {
        let mut page = LoginPage::with_email(None);
        page.on_key(ctrl('s'), &cx());
        assert!(page.field_error.is_some());
        type_str(&mut page, "x");
        assert!(page.field_error.is_none());
    }

    #[test]
    fn tab_cycles_through_both_fields_and_the_button() {
        let mut page = LoginPage::with_email(None);
        for expected in [1, 2, 0] {
            page.on_key(key(KeyCode::Tab), &cx());
            assert_eq!(page.focus, expected);
        }
        page.on_key(key(KeyCode::BackTab), &cx());
        assert_eq!(page.focus, 2);
    }

    #[test]
    fn esc_closes_the_form() {
        let mut page = LoginPage::with_email(None);
        assert!(matches!(page.on_key(key(KeyCode::Esc), &cx()), Nav::Pop));
    }

    #[test]
    fn password_is_masked_on_screen() {
        let mut page = LoginPage::with_email(Some("me@example.com"));
        type_str(&mut page, "hunter2");
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th())));
        assert!(screen.contains("me@example.com"));
        assert!(!screen.contains("hunter2"), "密码不能明文上屏");
        assert!(screen.contains("•••••••"));
    }

    #[test]
    fn failed_login_stays_on_the_form_and_refocuses_the_password() {
        let mut page = LoginPage::with_email(Some("me@example.com"));
        let err = Arc::new(zlib_app::AppError::Remote(
            zlib_domain::RemoteError::LoginFailed("bad credentials".into()),
        ));
        let nav = page.on_task(TaskMsg::LoggedIn(Err(err)), &cx());
        assert!(matches!(nav, Nav::None));
        assert_eq!(page.focus, 1);
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th())));
        assert!(screen.contains("bad credentials"), "{screen}");
    }

    #[tokio::test]
    async fn successful_login_navigates_with_the_client() {
        let mut page = LoginPage::with_email(Some("me@example.com"));
        let client = zlib_app::Session::for_tests();
        let nav = page.on_task(TaskMsg::LoggedIn(Ok(client)), &cx());
        assert!(matches!(nav, Nav::LoggedIn(_)));
    }

    #[test]
    fn the_remembered_email_comes_from_the_given_context() {
        let root = tempfile::tempdir().unwrap();
        let app = AppContext::for_tests(root.path());
        assert_eq!(LoginPage::new(&app).email.value(), "");

        app.settings()
            .remember_login_email("me@example.com")
            .unwrap();
        assert_eq!(LoginPage::new(&app).email.value(), "me@example.com");
    }
}
