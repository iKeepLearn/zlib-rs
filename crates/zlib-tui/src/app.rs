//! 外壳：持有页面栈、命令面板、反馈消息，把事件路由给页面并执行页面返回的导航指令。
//! 对应 Go 的 `shell.go`。栈为空 = 首页。
//!
//! 规则（与 Go 版本一致）：
//! - 需要登录的命令在未登录时不执行：记下命令，提示 “Sign in to continue”，登录成功后自动继续执行；
//! - 反馈消息显示在标题行右端：成功/提示 4 秒后消失，**错误一直保留到下一次按键**；
//! - 对话框类页面盖在下面的页面之上（下面的页面被压暗，但仍然是活的，能收到自己的异步结果）；
//! - Ctrl+C 在页面里等同于“返回/取消”，只有在首页才退出程序。

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use tokio::sync::mpsc::UnboundedSender;
use zlib_app::AppContext;
use zlib_eapi::{Client, SearchOptions};

use crate::home;
use crate::keys;
use crate::page::{APP_ID, Cx, Event, Nav, Page, TaskMsg, Tone};
use crate::pages::config::{ConfigPage, DownloadSettingsPage};
use crate::pages::confirm::ConfirmPage;
use crate::pages::doctor::DoctorPage;
use crate::pages::domain::DomainPage;
use crate::pages::list::{ListPage, Source};
use crate::pages::login::LoginPage;
use crate::pages::profile::ProfilePage;
use crate::pages::search_form::SearchFormPage;
use crate::pages::theme_picker::ThemePage;
use crate::palette::{self, Outcome, Palette};
use crate::text;
use crate::theme::{self, Theme};
use crate::widgets::{self, bold};

const NOTICE_TTL: Duration = Duration::from_secs(4);

struct Notice {
    text: String,
    tone: Tone,
    expires: Option<Instant>,
}

pub struct App {
    /// 应用上下文：每次分发事件时放进 `Cx`，页面从那里取用服务。
    app: AppContext,
    theme_name: String,
    theme: Theme,
    preview: Option<Theme>,
    stack: Vec<Box<dyn Page>>,
    palette: Option<Palette>,
    notice: Option<Notice>,
    tx: UnboundedSender<Event>,
    client: Option<Arc<Client>>,
    size: (u16, u16),
    /// 因为没登录而没能执行的命令；登录成功后自动继续。
    pending: Option<String>,
    pub quit: bool,
}

impl App {
    /// `theme` 是已解析的主题偏好（环境变量 > 已保存）；无效或缺省回退默认主题。
    pub fn new(
        ctx: AppContext,
        tx: UnboundedSender<Event>,
        client: Option<Arc<Client>>,
        size: (u16, u16),
        theme: Option<&str>,
    ) -> Self {
        let (name, resolved) = theme::resolve(theme);
        let mut app = Self {
            app: ctx,
            theme_name: name.to_string(),
            theme: resolved,
            preview: None,
            stack: Vec::new(),
            palette: None,
            notice: None,
            tx,
            client,
            size,
            pending: None,
            quit: false,
        };
        // 没有已保存的会话：直接打开登录表单（Esc 回到未登录首页）。
        if app.client.is_none() {
            app.stack.push(Box::new(LoginPage::new(&app.app)));
        }
        app
    }

    fn cx(&self) -> Cx {
        Cx {
            tx: self.tx.clone(),
            client: self.client.clone(),
            width: self.size.0,
            height: self.size.1,
            app: self.app.clone(),
        }
    }

    fn active_theme(&self) -> &Theme {
        self.preview.as_ref().unwrap_or(&self.theme)
    }

    fn set_notice(&mut self, tone: Tone, text: String) {
        let expires = if tone == Tone::Error {
            None
        } else {
            Some(Instant::now() + NOTICE_TTL)
        };
        self.notice = Some(Notice {
            text: text::clean(&text),
            tone,
            expires,
        });
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Key(key) => self.on_key(key),
            Event::Paste(text) => {
                if let Some(p) = &mut self.palette {
                    p.paste(&text);
                } else if !self.stack.is_empty() {
                    let cx = self.cx();
                    let nav = self
                        .stack
                        .last_mut()
                        .expect("non-empty")
                        .on_paste(&text, &cx);
                    self.apply(nav);
                }
            }
            Event::Resize(w, h) => {
                self.size = (w, h);
                let cx = self.cx();
                for page in &mut self.stack {
                    page.on_resize(&cx);
                }
            }
            Event::Tick => self.on_tick(),
            Event::Task(id, msg) => self.on_task(id, msg),
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        // 错误反馈保留到下一次按键。
        if self.notice.as_ref().is_some_and(|n| n.tone == Tone::Error) {
            self.notice = None;
        }
        let name = keys::name(&key);
        if let Some(p) = &mut self.palette {
            let rows = palette::visible_rows(self.size.0, self.size.1);
            match p.on_key(&key, rows) {
                Outcome::Stay => {}
                Outcome::Close => self.palette = None,
                Outcome::Run(command) => {
                    self.palette = None;
                    let nav = self.dispatch(&command);
                    self.apply(nav);
                }
            }
            return;
        }
        let Some(top) = self.stack.last_mut() else {
            self.home_key(&name);
            return;
        };
        if name == "ctrl+k" && top.opens_palette() {
            self.palette = Some(Palette::new());
            return;
        }
        let cx = Cx {
            tx: self.tx.clone(),
            client: self.client.clone(),
            width: self.size.0,
            height: self.size.1,
            app: self.app.clone(),
        };
        let nav = top.on_key(key, &cx);
        self.apply(nav);
    }

    fn home_key(&mut self, name: &str) {
        match name {
            "/" | "ctrl+k" => self.palette = Some(Palette::new()),
            "enter" => {
                if self.client.is_none() {
                    self.apply(Nav::Run("/login".into()));
                } else if let Some(command) = self.pending.take() {
                    self.apply(Nav::Run(command));
                }
            }
            "ctrl+c" => self.quit = true,
            _ => {}
        }
    }

    fn on_tick(&mut self) {
        let now = Instant::now();
        if self
            .notice
            .as_ref()
            .is_some_and(|n| n.expires.is_some_and(|t| now >= t))
        {
            self.notice = None;
        }
        let cx = self.cx();
        let mut navs = Vec::new();
        for page in &mut self.stack {
            navs.push(page.on_tick(now, &cx));
        }
        for nav in navs {
            self.apply(nav);
        }
    }

    fn on_task(&mut self, id: u64, msg: TaskMsg) {
        if id == APP_ID {
            self.on_app_task(msg);
            return;
        }
        // 按 id 找页面：被弹出的页面不在栈里，它的迟到结果直接丢弃；仍在栈里（被对话框盖住）的页面照常收到。
        let Some(index) = self.stack.iter().position(|p| p.id() == id) else {
            return;
        };
        let cx = self.cx();
        let nav = self.stack[index].on_task(msg, &cx);
        self.apply(nav);
    }

    fn on_app_task(&mut self, msg: TaskMsg) {
        if let TaskMsg::LoggedOut(result) = msg {
            match result {
                Ok(()) => {
                    self.client = None;
                    self.close_all();
                    self.stack.push(Box::new(LoginPage::new(&self.app)));
                    self.set_notice(Tone::Success, "Logged out".into());
                }
                Err(e) => self.set_notice(
                    Tone::Error,
                    format!("Could not log out: {}", text::redact_urls(&e.to_string())),
                ),
            }
        }
    }

    fn close_all(&mut self) {
        while let Some(mut page) = self.stack.pop() {
            page.on_close();
        }
    }

    /// 栈顶变化后让新的栈顶有机会刷新（例如设置页在子页面关闭后重读设置）。
    fn resume_top(&mut self) {
        let cx = self.cx();
        if let Some(top) = self.stack.last_mut() {
            top.on_resume(&cx);
        }
    }

    pub fn apply(&mut self, nav: Nav) {
        match nav {
            Nav::None => {}
            Nav::Pop => {
                if let Some(mut page) = self.stack.pop() {
                    page.on_close();
                }
                self.resume_top();
            }
            Nav::Push(page) => self.stack.push(page),
            Nav::Replace(page) => {
                if let Some(mut old) = self.stack.pop() {
                    old.on_close();
                }
                self.stack.push(page);
            }
            Nav::Quit => self.quit = true,
            Nav::Notice(tone, text) => self.set_notice(tone, text),
            Nav::SetTheme(name) => self.set_theme(&name),
            Nav::PreviewTheme(name) => self.preview = name.and_then(|n| theme::named_theme(&n)),
            Nav::LoggedIn(client) => {
                self.client = Some(client);
                self.close_all();
                self.set_notice(Tone::Success, "Signed in".into());
                // 登录前被拦下的命令现在继续执行。
                if let Some(command) = self.pending.take() {
                    let nav = self.dispatch(&command);
                    self.apply(nav);
                }
            }
            Nav::SetClient(client) => self.client = client,
            Nav::Logout => {
                cx_spawn_logout(&self.cx());
            }
            Nav::Run(command) => {
                let nav = self.dispatch(&command);
                self.apply(nav);
            }
            Nav::Action(id, action) => {
                if let Some(i) = self.stack.iter().position(|p| p.id() == id) {
                    let cx = self.cx();
                    let nav = self.stack[i].on_action(action, &cx);
                    self.apply(nav);
                }
            }
            Nav::SwitchDomain(resume) => {
                // 失败的页面被域名页取代：域名页关闭时会重新执行 `resume`，得到一个全新的页面，
                // 旧的失败页留在栈里只会让返回键多按一次、还看到过期的错误。
                if let Some(mut failed) = self.stack.pop() {
                    failed.on_close();
                }
                let cx = self.cx();
                self.stack
                    .push(Box::new(DomainPage::new(&cx, Some(resume))));
            }
            Nav::Many(navs) => {
                for nav in navs {
                    self.apply(nav);
                }
            }
        }
    }

    fn set_theme(&mut self, name: &str) {
        let (canonical, resolved) = theme::resolve(Some(name));
        self.theme_name = canonical.to_string();
        self.theme = resolved;
        self.preview = None;
        match self.app.settings().set_theme(canonical) {
            Ok(()) => {
                let note = match self.app.settings().theme_override() {
                    Some(env) if theme::recognized_theme(&env) != Some(canonical) => {
                        format!(
                            "Theme saved: {canonical}. ZLIB_THEME={env} overrides it next time."
                        )
                    }
                    _ => format!("Theme: {canonical}"),
                };
                self.set_notice(Tone::Success, note);
            }
            // 保存失败时本次会话仍使用新主题，只是提示下次不会记住。
            Err(e) => self.set_notice(
                Tone::Error,
                format!(
                    "Theme applied, but could not be saved: {}",
                    text::redact_urls(&e.to_string())
                ),
            ),
        }
    }

    /// 执行命令面板或 `Run` 给出的命令文本。
    pub fn dispatch(&mut self, value: &str) -> Nav {
        let value = value.trim();
        let command = value.strip_prefix('/').unwrap_or(value);
        let (name, arg) = match command.split_once(char::is_whitespace) {
            Some((n, a)) => (n, a.trim()),
            None => (command, ""),
        };
        let cx = self.cx();
        // 不需要登录的命令。
        match name {
            "quit" | "exit" => return Nav::Quit,
            "login" => return Nav::Push(Box::new(LoginPage::new(&self.app))),
            "theme" => return Nav::Push(Box::new(ThemePage::new(&self.app, &self.theme_name))),
            "doctor" => return Nav::Push(Box::new(DoctorPage::new(&cx))),
            "config" => {
                return match arg {
                    "" => Nav::Push(Box::new(ConfigPage::new(&self.app))),
                    "domain" => Nav::Push(Box::new(DomainPage::new(&cx, None))),
                    "download" => Nav::Push(Box::new(DownloadSettingsPage::new(&self.app))),
                    other => Nav::error(format!(
                        "Unknown setting: {other}. Use /config domain or /config download"
                    )),
                };
            }
            "logout" => {
                return if self.client.is_none() && !self.app.login().has_session() {
                    Nav::info("You are not signed in")
                } else {
                    Nav::Push(Box::new(ConfirmPage::new(
                        "Log out?",
                        "Delete the saved session",
                        "Log out",
                        true,
                        Nav::Logout,
                    )))
                };
            }
            _ => {}
        }
        let known = matches!(
            name,
            "search" | "favorites" | "recommended" | "most-popular" | "history" | "profile"
        );
        if !known {
            return Nav::error(format!("Unknown command: /{name}"));
        }
        // 需要登录：记下来，登录后自动继续。
        let Some(client) = self.client.clone() else {
            self.pending = Some(format!("/{command}"));
            return Nav::info("Sign in to continue. Press Enter to sign in.");
        };
        match name {
            "search" if arg.is_empty() => Nav::Push(Box::new(SearchFormPage::new(
                "",
                SearchOptions::default(),
                Some(client),
                false,
            ))),
            "search" => Nav::Push(Box::new(ListPage::new(
                &cx,
                client,
                Source::Search {
                    query: arg.to_string(),
                    opts: SearchOptions::default(),
                },
            ))),
            "favorites" => Nav::Push(Box::new(ListPage::new(&cx, client, Source::Favorites))),
            "recommended" => Nav::Push(Box::new(ListPage::new(&cx, client, Source::Recommended))),
            "most-popular" => Nav::Push(Box::new(ListPage::new(&cx, client, Source::MostPopular))),
            "history" => Nav::Push(Box::new(ListPage::new(&cx, client, Source::History))),
            _ => Nav::Push(Box::new(ProfilePage::new(&cx))),
        }
    }

    pub fn render(&self, f: &mut Frame) {
        let area = f.area();
        let th = self.active_theme();
        // 从最后一个非对话框页面开始画；它之上的对话框先把下面压暗再画。
        let base = self.stack.iter().rposition(|p| !p.overlay());
        match base {
            Some(i) => {
                self.stack[i].render(f, area, th);
                for page in &self.stack[i + 1..] {
                    widgets::dim(f.buffer_mut(), area, th);
                    page.render(f, area, th);
                }
            }
            None => {
                home::render(f, area, th, self.client.is_some());
                for page in &self.stack {
                    widgets::dim(f.buffer_mut(), area, th);
                    page.render(f, area, th);
                }
            }
        }
        if let Some(p) = &self.palette {
            widgets::dim(f.buffer_mut(), area, th);
            p.render(f, area, th);
        }
        self.render_notice(f, area, th);
        // 图片最后画，并且只在没有任何东西盖在书单页上面时画（见 `Page::render_images`）。
        if self.palette.is_none()
            && let Some(i) = base.filter(|i| i + 1 == self.stack.len())
        {
            self.stack[i].render_images(f, area);
        }
    }

    /// 反馈消息叠画在标题行右端。
    fn render_notice(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let Some(notice) = &self.notice else { return };
        let (icon, color) = match notice.tone {
            Tone::Success => ("✓", th.success),
            Tone::Error => ("✗", th.error),
            Tone::Info => ("•", th.accent),
        };
        let room = (area.width as usize).saturating_sub(4);
        let message = format!(
            "{icon} {}",
            text::truncate(&notice.text, room.saturating_sub(2))
        );
        let style: Style = bold(color).bg(th.background.color());
        widgets::put_right(f.buffer_mut(), area, area.y, &message, style);
    }
}

fn cx_spawn_logout(cx: &Cx) {
    // 后台任务要 `'static`：带一份上下文的克隆进去。
    let app = cx.app.clone();
    cx.spawn(APP_ID, async move {
        TaskMsg::LoggedOut(app.login().logout().await.map_err(Arc::new))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{ctrl, key};
    use crate::page::{Action, ScreenId, new_id};
    use crate::widgets::testing::{draw, screen_text};
    use crossterm::event::KeyCode;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    fn signed_in() -> (App, UnboundedReceiver<Event>) {
        let (tx, rx) = unbounded_channel();
        let client = Arc::new(Client::builder().build().unwrap());
        (
            App::new(
                crate::test_support::app(),
                tx,
                Some(client),
                (100, 30),
                None,
            ),
            rx,
        )
    }

    fn signed_out() -> (App, UnboundedReceiver<Event>) {
        let (tx, rx) = unbounded_channel();
        let mut app = App::new(crate::test_support::app(), tx, None, (100, 30), None);
        app.close_all(); // 去掉自动打开的登录表单，回到未登录首页
        (app, rx)
    }

    fn screen(app: &App) -> String {
        screen_text(&draw(app.size.0, app.size.1, |f| app.render(f)))
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle(Event::Key(key(code)));
    }

    fn type_str(app: &mut App, s: &str) {
        for c in s.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    /// 一个记录自己是否收到某事件的测试页。
    struct Probe {
        id: ScreenId,
        overlay: bool,
        log: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    }
    impl Page for Probe {
        fn id(&self) -> ScreenId {
            self.id
        }
        fn overlay(&self) -> bool {
            self.overlay
        }
        fn on_key(&mut self, key: KeyEvent, _cx: &Cx) -> Nav {
            match keys::name(&key).as_str() {
                "esc" => Nav::Pop,
                other => {
                    self.log.borrow_mut().push(format!("key:{other}"));
                    Nav::None
                }
            }
        }
        fn on_task(&mut self, _msg: TaskMsg, _cx: &Cx) -> Nav {
            self.log.borrow_mut().push("task".into());
            Nav::None
        }
        fn on_action(&mut self, a: Action, _cx: &Cx) -> Nav {
            self.log.borrow_mut().push(format!("action:{a:?}"));
            Nav::None
        }
        fn on_resume(&mut self, _cx: &Cx) {
            self.log.borrow_mut().push("resume".into());
        }
        fn on_close(&mut self) {
            self.log.borrow_mut().push("close".into());
        }
        fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
            widgets::paint_background(f, area, th);
            widgets::lines(
                f,
                area,
                vec![ratatui::text::Line::raw(if self.overlay {
                    "OVERLAY"
                } else {
                    "BASE"
                })],
            );
        }
        fn opens_palette(&self) -> bool {
            true
        }
    }

    /// 只会在 `render_images` 里画一个标记的页面，用来验证外壳什么时候调用图片层。
    struct ImageProbe {
        id: ScreenId,
    }
    impl Page for ImageProbe {
        fn id(&self) -> ScreenId {
            self.id
        }
        fn on_key(&mut self, key: KeyEvent, _cx: &Cx) -> Nav {
            match keys::name(&key).as_str() {
                "esc" => Nav::Pop,
                _ => Nav::None,
            }
        }
        fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
            widgets::paint_background(f, area, th);
        }
        fn render_images(&self, f: &mut Frame, area: Rect) {
            widgets::lines(
                f,
                Rect::new(area.x, area.y + 2, area.width, 1),
                vec![ratatui::text::Line::raw("IMAGE-LAYER")],
            );
        }
        fn opens_palette(&self) -> bool {
            true
        }
    }

    fn probe(overlay: bool) -> (Probe, std::rc::Rc<std::cell::RefCell<Vec<String>>>) {
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        (
            Probe {
                id: new_id(),
                overlay,
                log: log.clone(),
            },
            log,
        )
    }

    // —— 启动与首页 ——

    #[test]
    fn without_a_saved_session_the_login_form_opens_immediately() {
        let (tx, _rx) = unbounded_channel();
        let app = App::new(crate::test_support::app(), tx, None, (100, 30), None);
        assert!(screen(&app).contains("Log in"));
        assert_eq!(app.stack.len(), 1);
    }

    #[test]
    fn esc_from_the_login_form_lands_on_the_signed_out_start_screen() {
        let (tx, _rx) = unbounded_channel();
        let mut app = App::new(crate::test_support::app(), tx, None, (100, 30), None);
        press(&mut app, KeyCode::Esc);
        let s = screen(&app);
        assert!(s.contains("Sign in to Z-Library"), "{s}");
    }

    #[test]
    fn enter_on_the_signed_out_home_opens_the_login_form() {
        let (mut app, _rx) = signed_out();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.stack.len(), 1);
        assert!(screen(&app).contains("Password"));
    }

    #[test]
    fn ctrl_c_quits_only_from_the_home_screen() {
        let (mut app, _rx) = signed_in();
        let (p, _log) = probe(false);
        app.apply(Nav::Push(Box::new(p)));
        app.handle(Event::Key(ctrl('c')));
        assert!(!app.quit, "页面里的 Ctrl+C 交给页面处理，不直接退出");
        app.apply(Nav::Pop);
        app.handle(Event::Key(ctrl('c')));
        assert!(app.quit);
    }

    // —— 命令面板与分发 ——

    #[test]
    fn slash_opens_the_palette_and_esc_closes_it() {
        let (mut app, _rx) = signed_in();
        press(&mut app, KeyCode::Char('/'));
        assert!(screen(&app).contains("Commands"));
        press(&mut app, KeyCode::Esc);
        assert!(app.palette.is_none() && !screen(&app).contains("Commands"));
    }

    #[test]
    fn typing_a_partial_command_and_enter_runs_the_selected_one() {
        let (mut app, _rx) = signed_in();
        press(&mut app, KeyCode::Char('/'));
        type_str(&mut app, "th");
        press(&mut app, KeyCode::Enter);
        assert!(app.palette.is_none());
        assert!(screen(&app).contains("Type to filter"), "应打开主题选择器");
    }

    #[test]
    fn unknown_commands_report_an_error_that_survives_until_the_next_key() {
        let (mut app, _rx) = signed_in();
        press(&mut app, KeyCode::Char('/'));
        type_str(&mut app, "zzz");
        press(&mut app, KeyCode::Enter);
        assert!(screen(&app).contains("Unknown command: /zzz"));
        app.handle(Event::Tick);
        assert!(screen(&app).contains("Unknown command"), "错误不随时间消失");
        press(&mut app, KeyCode::Char('x'));
        assert!(
            !screen(&app).contains("Unknown command"),
            "下一次按键清除错误"
        );
    }

    #[test]
    fn success_notices_expire_by_themselves() {
        let (mut app, _rx) = signed_in();
        // 用一个首页上不会出现的文案，避免和快捷项（如 “Saved books”）混淆。
        app.apply(Nav::success("Zebra stripes"));
        assert!(screen(&app).contains("Zebra stripes"));
        app.notice.as_mut().unwrap().expires = Some(Instant::now() - Duration::from_secs(1));
        app.handle(Event::Tick);
        assert!(!screen(&app).contains("Zebra stripes"));
    }

    #[test]
    fn commands_that_need_a_session_are_held_until_sign_in() {
        let (mut app, _rx) = signed_out();
        let nav = app.dispatch("/search dune");
        assert!(matches!(nav, Nav::Notice(Tone::Info, _)));
        assert_eq!(app.pending.as_deref(), Some("/search dune"));
        app.apply(nav);
        assert!(screen(&app).contains("Sign in to continue"));
    }

    #[test]
    fn login_does_not_need_a_session_and_quit_exits() {
        let (mut app, _rx) = signed_out();
        assert!(matches!(app.dispatch("/login"), Nav::Push(_)));
        assert!(matches!(app.dispatch("/quit"), Nav::Quit));
        assert!(matches!(app.dispatch("/theme"), Nav::Push(_)));
    }

    #[tokio::test]
    async fn successful_login_resumes_the_held_command() {
        let (mut app, _rx) = signed_out();
        app.dispatch("/search dune");
        let client = Arc::new(Client::builder().build().unwrap());
        app.apply(Nav::LoggedIn(client));
        assert!(app.client.is_some() && app.pending.is_none());
        assert_eq!(app.stack.len(), 1, "登录页关闭后进入被拦下的搜索");
        assert!(screen(&app).contains("Search: dune"), "{}", screen(&app));
    }

    #[test]
    fn config_subcommands_dispatch_and_unknown_ones_explain() {
        let (mut app, _rx) = signed_in();
        assert!(matches!(app.dispatch("/config"), Nav::Push(_)));
        assert!(matches!(app.dispatch("/config download"), Nav::Push(_)));
        match app.dispatch("/config kindle") {
            Nav::Notice(Tone::Error, m) => assert!(
                m.contains("Unknown setting") && m.contains("/config domain"),
                "{m}"
            ),
            _ => panic!("expected error"),
        }
    }

    #[test]
    fn slash_prefix_is_optional_when_dispatching() {
        let (mut app, _rx) = signed_in();
        assert!(matches!(app.dispatch("theme"), Nav::Push(_)));
        assert!(matches!(app.dispatch("  /theme  "), Nav::Push(_)));
    }

    // —— 页面栈 ——

    #[test]
    fn overlays_render_over_a_dimmed_base_and_both_stay_alive() {
        let (mut app, _rx) = signed_in();
        let (base, base_log) = probe(false);
        let (over, _over_log) = probe(true);
        let base_id = base.id;
        app.apply(Nav::Push(Box::new(base)));
        app.apply(Nav::Push(Box::new(over)));
        let s = screen(&app);
        assert!(s.contains("OVERLAY"));
        // 被盖住的页面仍能收到它自己的异步结果。
        app.handle(Event::Task(base_id, TaskMsg::Deleted(Ok(()))));
        assert!(base_log.borrow().contains(&"task".to_string()));
    }

    #[test]
    fn results_for_popped_pages_are_dropped() {
        let (mut app, _rx) = signed_in();
        let (p, log) = probe(false);
        let id = p.id;
        app.apply(Nav::Push(Box::new(p)));
        app.apply(Nav::Pop);
        app.handle(Event::Task(id, TaskMsg::Deleted(Ok(()))));
        assert!(
            !log.borrow().contains(&"task".to_string()),
            "已关闭页面不应再收到结果"
        );
        assert!(
            log.borrow().contains(&"close".to_string()),
            "弹出时要通知页面清理后台任务"
        );
    }

    #[test]
    fn popping_resumes_the_page_underneath() {
        let (mut app, _rx) = signed_in();
        let (under, log) = probe(false);
        let (top, _l) = probe(true);
        app.apply(Nav::Push(Box::new(under)));
        app.apply(Nav::Push(Box::new(top)));
        app.apply(Nav::Pop);
        assert!(log.borrow().contains(&"resume".to_string()));
    }

    #[test]
    fn replace_closes_the_old_top_and_keeps_the_rest() {
        let (mut app, _rx) = signed_in();
        let (a, a_log) = probe(false);
        let (b, _b_log) = probe(false);
        app.apply(Nav::Push(Box::new(a)));
        app.apply(Nav::Replace(Box::new(b)));
        assert_eq!(app.stack.len(), 1);
        assert!(a_log.borrow().contains(&"close".to_string()));
    }

    #[tokio::test]
    async fn switching_domain_replaces_the_failed_page_instead_of_stacking_on_it() {
        let (mut app, _rx) = signed_in();
        let (failed, log) = probe(false);
        app.apply(Nav::Push(Box::new(failed)));
        app.apply(Nav::SwitchDomain("/favorites".into()));
        assert_eq!(app.stack.len(), 1, "失败页被取代，栈深度不变");
        assert!(log.borrow().contains(&"close".to_string()));
        assert!(screen(&app).contains("Domain"));
    }

    #[test]
    fn actions_are_forwarded_to_the_page_with_that_id() {
        let (mut app, _rx) = signed_in();
        let (a, log) = probe(false);
        let id = a.id;
        app.apply(Nav::Push(Box::new(a)));
        app.apply(Nav::Action(id, Action::DeleteSelected));
        app.apply(Nav::Action(9_999_999, Action::DeleteSelected)); // 不存在的页面：忽略
        assert_eq!(
            log.borrow()
                .iter()
                .filter(|e| e.starts_with("action:"))
                .count(),
            1
        );
    }

    #[test]
    fn ctrl_k_opens_the_palette_only_on_pages_that_ask_for_it() {
        let (mut app, _rx) = signed_in();
        let (p, log) = probe(false);
        app.apply(Nav::Push(Box::new(p)));
        app.handle(Event::Key(ctrl('k')));
        assert!(app.palette.is_some());
        assert!(
            !log.borrow().iter().any(|e| e == "key:ctrl+k"),
            "Ctrl+K 被面板消费，页面收不到"
        );
    }

    #[test]
    fn keys_while_the_palette_is_open_never_reach_the_page() {
        let (mut app, _rx) = signed_in();
        let (p, log) = probe(false);
        app.apply(Nav::Push(Box::new(p)));
        app.handle(Event::Key(ctrl('k')));
        type_str(&mut app, "ab");
        assert!(log.borrow().iter().all(|e| !e.starts_with("key:a")));
    }

    // —— 主题 ——

    #[test]
    fn previewing_a_theme_changes_rendering_and_restores_on_none() {
        let (mut app, _rx) = signed_in();
        let before = app.active_theme().clone();
        app.apply(Nav::PreviewTheme(Some("dracula".into())));
        assert_ne!(*app.active_theme(), before);
        app.apply(Nav::PreviewTheme(None));
        assert_eq!(*app.active_theme(), before);
    }

    #[test]
    fn previewing_an_unknown_theme_name_falls_back_to_the_active_theme() {
        let (mut app, _rx) = signed_in();
        let before = app.active_theme().clone();
        app.apply(Nav::PreviewTheme(Some("no-such".into())));
        assert_eq!(*app.active_theme(), before);
    }

    #[test]
    fn unknown_saved_theme_falls_back_to_the_default() {
        let (tx, _rx) = unbounded_channel();
        let app = App::new(
            crate::test_support::app(),
            tx,
            None,
            (100, 30),
            Some("bogus"),
        );
        assert_eq!(app.theme_name, theme::DEFAULT_THEME);
        let (tx, _rx) = unbounded_channel();
        let app = App::new(
            crate::test_support::app(),
            tx,
            None,
            (100, 30),
            Some("mocha"),
        );
        assert_eq!(app.theme_name, "catppuccin-mocha", "旧别名被识别");
    }

    // —— 登录态 ——

    #[test]
    fn logout_asks_for_confirmation_and_not_signed_in_is_a_notice() {
        let (mut app, _rx) = signed_in();
        assert!(matches!(app.dispatch("/logout"), Nav::Push(_)));
        let (tx, _rx2) = unbounded_channel();
        let mut out = App::new(crate::test_support::app(), tx, None, (100, 30), None);
        out.close_all();
        // 这个上下文里没有会话：不弹确认，只提示"没有登录"。
        // （以前这里读的是开发机上真实的会话，本机登录过就会跳过整个断言。）
        assert!(!out.app.login().has_session());
        assert!(matches!(
            out.dispatch("/logout"),
            Nav::Notice(Tone::Info, _)
        ));
    }

    #[test]
    fn a_failed_logout_keeps_the_session_in_the_ui_and_reports() {
        let (mut app, _rx) = signed_in();
        let err = Arc::new(zlib_app::AppError::Client(
            zlib_eapi::ClientError::SessionExpired,
        ));
        app.handle(Event::Task(APP_ID, TaskMsg::LoggedOut(Err(err))));
        assert!(app.client.is_some());
        assert!(screen(&app).contains("Could not log out"));
    }

    #[tokio::test]
    async fn a_completed_logout_returns_to_the_login_form() {
        let (mut app, _rx) = signed_in();
        app.handle(Event::Task(APP_ID, TaskMsg::LoggedOut(Ok(()))));
        assert!(app.client.is_none());
        assert!(screen(&app).contains("Password"));
    }

    #[test]
    fn resize_is_forwarded_to_pages_and_updates_the_size() {
        let (mut app, _rx) = signed_in();
        app.handle(Event::Resize(60, 20));
        assert_eq!(app.size, (60, 20));
        draw(60, 20, |f| app.render(f));
    }

    #[test]
    fn rendering_never_panics_at_any_size_with_any_overlay() {
        let (mut app, _rx) = signed_in();
        press(&mut app, KeyCode::Char('/'));
        for (w, h) in [(1u16, 1u16), (10, 3), (31, 11), (80, 24), (300, 80)] {
            app.size = (w, h);
            draw(w, h, |f| app.render(f));
        }
        app.apply(Nav::error("a very long error message ".repeat(20)));
        draw(40, 10, |f| app.render(f));
    }

    // —— 图片层 ——

    #[test]
    fn the_image_layer_is_drawn_only_when_nothing_covers_the_page() {
        let (mut app, _rx) = signed_in();
        app.apply(Nav::Push(Box::new(ImageProbe { id: new_id() })));
        assert!(
            screen(&app).contains("IMAGE-LAYER"),
            "page on top: image layer must draw"
        );

        // 对话框压在上面：终端图片不会被"变暗"，还可能穿透对话框，所以必须不画。
        let (overlay, _log) = probe(true);
        app.apply(Nav::Push(Box::new(overlay)));
        assert!(
            !screen(&app).contains("IMAGE-LAYER"),
            "an overlay must hide the images"
        );

        app.apply(Nav::Pop);
        assert!(
            screen(&app).contains("IMAGE-LAYER"),
            "images return once the overlay closes"
        );
    }

    #[test]
    fn the_image_layer_is_hidden_while_the_command_palette_is_open() {
        let (mut app, _rx) = signed_in();
        app.apply(Nav::Push(Box::new(ImageProbe { id: new_id() })));
        // 书单类页面里命令面板由 Ctrl+K 打开（`/` 会交给页面自己处理）。
        app.handle(Event::Key(ctrl('k')));
        assert!(app.palette.is_some());
        assert!(!screen(&app).contains("IMAGE-LAYER"));
        press(&mut app, KeyCode::Esc);
        assert!(screen(&app).contains("IMAGE-LAYER"));
    }

    #[test]
    fn pages_that_draw_no_images_are_unaffected() {
        // 默认的 `render_images` 什么都不画：原有页面的屏幕内容不应出现图片层的任何痕迹。
        let (mut app, _rx) = signed_in();
        let (base, _log) = probe(false);
        app.apply(Nav::Push(Box::new(base)));
        assert!(!screen(&app).contains("IMAGE-LAYER"));
    }
}
