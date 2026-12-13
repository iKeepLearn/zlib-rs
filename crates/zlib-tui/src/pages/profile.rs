//! 个人资料页：账号信息 + 每日下载额度（已用/上限 + 横向进度条）。对应 Go 的 `profile_tui.go`。
//!
//! 宽终端（≥72 列）账号字段分两列；内容超出高度时 ↑/↓、PgUp/PgDn 滚动；
//! 请求失败 `r` 重试，连接错误时 `d` 换域名；Esc 返回。

use std::sync::Arc;
use std::time::Instant;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use zlib_eapi::UserProfile;

use crate::keys;
use crate::netfail;
use crate::page::{Cx, Err, Nav, Page, ScreenId, TaskMsg, new_id};
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg};

pub struct ProfilePage {
    id: ScreenId,
    state: State,
    scroll: usize,
    tick: usize,
}

enum State {
    Loading,
    Loaded(Box<UserProfile>),
    Failed(Err),
}

impl ProfilePage {
    pub fn new(cx: &Cx) -> Self {
        let mut page = Self {
            id: new_id(),
            state: State::Loading,
            scroll: 0,
            tick: 0,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &Cx) {
        self.state = State::Loading;
        self.scroll = 0;
        let Some(client) = cx.client.clone() else {
            self.state = State::Failed(Arc::new(zlib_app::AppError::Client(
                zlib_eapi::ClientError::NotLoggedIn,
            )));
            return;
        };
        cx.spawn(self.id, async move {
            TaskMsg::Profile(
                client
                    .profile()
                    .await
                    .map_err(|e| Arc::new(zlib_app::AppError::from(e))),
            )
        });
    }

    fn body_height(height: u16) -> usize {
        (height as usize).saturating_sub(6).max(1)
    }

    fn content(&self, width: u16, th: &Theme) -> Vec<Line<'static>> {
        match &self.state {
            State::Loaded(p) => render_profile(p, width as usize, th),
            _ => Vec::new(),
        }
    }
}

struct Field {
    label: &'static str,
    value: String,
}

fn section(title: &str, width: usize, th: &Theme) -> Line<'static> {
    let remaining = width.saturating_sub(text::width(title) + 1);
    if remaining < 2 {
        return Line::from(Span::styled(title.to_string(), bold(th.accent)));
    }
    Line::from(vec![
        Span::styled(title.to_string(), bold(th.accent)),
        Span::raw(" "),
        Span::styled("─".repeat(remaining), fg(th.surface)),
    ])
}

fn field_block(field: &Field, width: usize, th: &Theme) -> Vec<Line<'static>> {
    let mut out = vec![Line::from(Span::styled(
        field.label.to_string(),
        fg(th.muted),
    ))];
    for l in text::hard_wrap(&text::clean(&field.value), width.max(1)) {
        out.push(Line::from(Span::styled(l, fg(th.title))));
    }
    out
}

/// 把资料渲染成行（纯函数，便于测试）。
pub fn render_profile(p: &UserProfile, width: usize, th: &Theme) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut rows: Vec<Line<'static>> = Vec::new();
    if !p.name.is_empty() {
        rows.push(Line::from(Span::styled(
            text::clean(&p.name),
            bold(th.title),
        )));
        rows.push(Line::raw(""));
    }
    if !p.quota_known {
        rows.push(section("DAILY DOWNLOADS", width, th));
        rows.push(Line::from(Span::styled("Quota unavailable", fg(th.muted))));
    } else {
        let limits = &p.download_limit;
        let title = "DAILY DOWNLOADS";
        let usage = format!("{} / {} used", limits.daily_amount, limits.daily_allowed);
        let gap = width.saturating_sub(text::width(title) + text::width(&usage));
        if gap >= 2 {
            rows.push(Line::from(vec![
                Span::styled(title, bold(th.accent)),
                Span::raw(" ".repeat(gap)),
                Span::styled(usage, bold(th.title)),
            ]));
        } else {
            rows.push(Line::from(Span::styled(title, bold(th.accent))));
            rows.push(Line::from(Span::styled(usage, bold(th.title))));
        }
        let fraction = if limits.daily_allowed > 0 {
            (limits.daily_amount as f64 / limits.daily_allowed as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        rows.push(widgets::progress_line(
            width,
            fraction,
            th.remaining_color(limits.daily_remaining),
            th.surface,
        ));
    }

    let yes_no =
        |v: Option<bool>, yes: &str, no: &str| v.map(|b| if b { yes } else { no }.to_string());
    let mut fields: Vec<Field> = Vec::new();
    let mut add = |label: &'static str, value: Option<String>| {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            fields.push(Field { label, value: v });
        }
    };
    add("Email", Some(p.email.clone()));
    add("Kindle email", Some(p.kindle_email.clone()));
    add("Plan", yes_no(p.premium, "Premium", "Standard"));
    add("Email confirmed", yes_no(p.confirmed, "Yes", "No"));
    add("Donation", yes_no(p.donations_active, "Active", "Inactive"));
    add("Donation expires", Some(p.donations_expire.clone()));

    if !fields.is_empty() {
        rows.push(Line::raw(""));
        rows.push(section("ACCOUNT", width, th));
        if width >= 72 {
            let col = (width - 3) / 2;
            for (i, pair) in fields.chunks(2).enumerate() {
                let left = field_block(&pair[0], col, th);
                let right = pair
                    .get(1)
                    .map(|f| field_block(f, width - col - 3, th))
                    .unwrap_or_default();
                for r in 0..left.len().max(right.len()) {
                    let l = left.get(r).cloned().unwrap_or_default();
                    let used: usize = l.spans.iter().map(|s| text::width(&s.content)).sum();
                    let mut spans = l.spans;
                    if let Some(rl) = right.get(r) {
                        spans.push(Span::raw(" ".repeat(col.saturating_sub(used) + 3)));
                        spans.extend(rl.spans.clone());
                    }
                    rows.push(Line::from(spans));
                }
                if (i + 1) * 2 < fields.len() {
                    rows.push(Line::raw(""));
                }
            }
        } else {
            for field in &fields {
                rows.extend(field_block(field, width, th));
                rows.push(Line::raw(""));
            }
            rows.pop();
        }
    }
    if !p.personal_domains.is_empty() {
        rows.push(Line::raw(""));
        rows.push(section("PERSONAL DOMAINS", width, th));
        for d in &p.personal_domains {
            for l in text::hard_wrap(&text::clean(d), width) {
                rows.push(Line::from(Span::styled(l, fg(th.title))));
            }
        }
    }
    rows
}

impl Page for ProfilePage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        let name = keys::name(&key);
        match name.as_str() {
            "esc" | "q" | "ctrl+c" => return Nav::Pop,
            "r" if matches!(self.state, State::Failed(_)) => {
                self.load(cx);
                return Nav::None;
            }
            "d" => {
                if let State::Failed(err) = &self.state {
                    if netfail::is_network(err) {
                        return Nav::SwitchDomain("/profile".into());
                    }
                }
            }
            _ => {}
        }
        // 滚动：最大偏移由内容行数和可视高度决定。
        let th =
            crate::theme::named_theme(crate::theme::DEFAULT_THEME).expect("default theme exists");
        let total = self.content(cx.width, &th).len();
        let view = Self::body_height(cx.height);
        let max = total.saturating_sub(view);
        match name.as_str() {
            "up" | "k" => self.scroll = self.scroll.saturating_sub(1),
            "down" | "j" => self.scroll = (self.scroll + 1).min(max),
            "pgup" => self.scroll = self.scroll.saturating_sub(view),
            "pgdown" => self.scroll = (self.scroll + view).min(max),
            "home" => self.scroll = 0,
            "end" => self.scroll = max,
            _ => {}
        }
        Nav::None
    }

    fn on_task(&mut self, msg: TaskMsg, _cx: &Cx) -> Nav {
        if let TaskMsg::Profile(result) = msg {
            self.state = match result {
                Ok(p) => State::Loaded(Box::new(p)),
                Err(e) => State::Failed(e),
            };
        }
        Nav::None
    }

    fn on_tick(&mut self, _now: Instant, _cx: &Cx) -> Nav {
        self.tick = self.tick.wrapping_add(1);
        Nav::None
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        match &self.state {
            State::Loading => {
                let body = widgets::screen(f, area, th, "Profile", "", "", &[("esc", "back")]);
                widgets::lines(
                    f,
                    body,
                    vec![Line::from(Span::styled(
                        widgets::spinner(self.tick),
                        fg(th.accent),
                    ))],
                );
            }
            State::Failed(err) => {
                let view = netfail::load_error(
                    err,
                    area.width as usize,
                    true,
                    "Could not load profile",
                    th,
                );
                let body =
                    widgets::screen(f, area, th, "Profile", &view.subtitle, "", &view.bindings);
                widgets::lines(f, body, view.lines);
            }
            State::Loaded(_) => {
                let all = self.content(area.width, th);
                let view = Self::body_height(area.height);
                let scrollable = all.len() > view;
                let status = if scrollable {
                    let max = all.len() - view;
                    format!("{}%", (self.scroll * 100).checked_div(max).unwrap_or(100))
                } else {
                    String::new()
                };
                let mut bindings: Vec<(&str, &str)> = vec![("esc", "back")];
                if scrollable {
                    bindings.insert(0, ("↑/↓", "scroll"));
                }
                let body = widgets::screen(f, area, th, "Profile", "", &status, &bindings);
                widgets::lines(f, body, all.into_iter().skip(self.scroll).collect());
            }
        }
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
    use zlib_eapi::{ClientError, DownloadLimit};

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

    fn sample() -> UserProfile {
        UserProfile {
            download_limit: DownloadLimit {
                daily_amount: 7,
                daily_allowed: 10,
                daily_remaining: 3,
            },
            name: "Reader".into(),
            email: "me@example.com".into(),
            premium: Some(true),
            confirmed: Some(false),
            quota_known: true,
            personal_domains: vec!["z.example.org".into()],
            ..Default::default()
        }
    }

    fn text_of(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn loaded() -> ProfilePage {
        ProfilePage {
            id: 1,
            state: State::Loaded(Box::new(sample())),
            scroll: 0,
            tick: 0,
        }
    }

    #[test]
    fn quota_shows_used_over_allowed_and_a_bar() {
        let t = text_of(&render_profile(&sample(), 60, &th()));
        assert!(t.contains("7 / 10 used"), "{t}");
        assert!(t.contains('━') && t.contains('─'));
    }

    #[test]
    fn unknown_quota_is_not_reported_as_exhausted() {
        let mut p = sample();
        p.quota_known = false;
        p.download_limit = DownloadLimit::default(); // 全 0：绝不能显示成“0 / 0 已用完”
        let t = text_of(&render_profile(&p, 60, &th()));
        assert!(t.contains("Quota unavailable"));
        assert!(!t.contains("used"));
    }

    #[test]
    fn account_fields_use_two_columns_only_on_wide_terminals() {
        let wide = text_of(&render_profile(&sample(), 100, &th()));
        let row = wide
            .lines()
            .find(|l| l.contains("Email") && !l.contains("confirmed"))
            .or_else(|| wide.lines().find(|l| l.contains("Email")))
            .unwrap();
        assert!(row.contains("Plan"), "宽屏下 Email 与 Plan 同一行: {row:?}");
        let narrow = text_of(&render_profile(&sample(), 50, &th()));
        let row = narrow.lines().find(|l| l.contains("Email")).unwrap();
        assert!(!row.contains("Plan"), "{row:?}");
    }

    #[test]
    fn optional_fields_are_skipped_when_absent() {
        let t = text_of(&render_profile(
            &UserProfile {
                quota_known: true,
                ..Default::default()
            },
            60,
            &th(),
        ));
        assert!(!t.contains("ACCOUNT"));
        assert!(!t.contains("Plan"));
        assert!(!t.contains("PERSONAL DOMAINS"));
    }

    #[test]
    fn plan_and_confirmation_render_as_words() {
        let t = text_of(&render_profile(&sample(), 60, &th()));
        assert!(t.contains("Premium"));
        assert!(t.contains("Email confirmed") && t.contains("No"));
    }

    #[test]
    fn loaded_page_renders_name_and_footer() {
        let screen = screen_text(&draw(80, 24, |f| loaded().render(f, f.area(), &th())));
        assert!(
            screen.contains("Profile") && screen.contains("Reader") && screen.contains("esc back")
        );
    }

    #[test]
    fn scrolling_is_clamped_to_the_content() {
        let mut page = loaded();
        let small = Cx { height: 10, ..cx() };
        for _ in 0..50 {
            page.on_key(key(KeyCode::Down), &small);
        }
        let total = page.content(small.width, &th()).len();
        assert_eq!(page.scroll, total - ProfilePage::body_height(small.height));
        for _ in 0..50 {
            page.on_key(key(KeyCode::Up), &small);
        }
        assert_eq!(page.scroll, 0);
    }

    #[test]
    fn connection_error_offers_domain_switch_and_retry() {
        let err = Arc::new(zlib_app::AppError::Client(ClientError::RedirectLoop));
        let mut page = ProfilePage {
            id: 1,
            state: State::Failed(err),
            scroll: 0,
            tick: 0,
        };
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th())));
        assert!(
            screen.contains("d domain") && screen.contains("r retry"),
            "{screen}"
        );
        assert!(
            matches!(page.on_key(key(KeyCode::Char('d')), &cx()), Nav::SwitchDomain(ref r) if r == "/profile")
        );
    }

    #[test]
    fn session_error_has_no_domain_key() {
        let err = Arc::new(zlib_app::AppError::Client(ClientError::SessionExpired));
        let mut page = ProfilePage {
            id: 1,
            state: State::Failed(err),
            scroll: 0,
            tick: 0,
        };
        assert!(matches!(
            page.on_key(key(KeyCode::Char('d')), &cx()),
            Nav::None
        ));
    }

    #[tokio::test]
    async fn retry_after_failure_returns_to_loading() {
        let err = Arc::new(zlib_app::AppError::Client(ClientError::SessionExpired));
        let mut page = ProfilePage {
            id: 1,
            state: State::Failed(err),
            scroll: 3,
            tick: 0,
        };
        page.on_key(key(KeyCode::Char('r')), &cx());
        // 没有客户端：重试立即以 NotLoggedIn 失败，而不是卡在 Loading。
        assert!(matches!(page.state, State::Failed(_)));
        assert_eq!(page.scroll, 0);
    }
}
