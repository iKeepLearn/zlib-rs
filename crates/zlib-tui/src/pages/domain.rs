//! 域名页（`/config domain`，也是连接错误页 `d` 键打开的页面）与 doctor 页共用的逻辑。
//!
//! 行立刻出现，探测结果陆续填入：✓ 可用 / ✗ 不可用 / 旋转符号 检查中。你信任的镜像排在内置域名之前；
//! 组内可用的排在前面。`●` 标出当前域名。Enter 只会切换到“确认可用”的域名——
//! “可用”要求拿到 Z-Library 自己的 `/eapi/info/domains` 应答，而不是随便什么 200。
//! `a` 添加镜像：先探测，确认真的是 Z-Library 后再让你确认信任（信任意味着登录 Cookie 会发给它）；
//! `d` 移除镜像（需确认）；`r` 重新检查。

use std::sync::Arc;
use std::time::Instant;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use tokio::task::AbortHandle;
use zlib_app::{AppContext, AppError, DEFAULT_DOMAIN};
use zlib_eapi::{DomainCheck, parse_mirror_origin};

use crate::input::TextInput;
use crate::keys;
use crate::page::{Action, Cx, Nav, Page, ScreenId, TaskMsg, new_id};
use crate::pages::confirm::ConfirmPage;
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg, list_row};

/// 拿到 Z-Library 自己应答的才算可用。
pub fn is_usable(check: &DomainCheck) -> bool {
    check.is_available() && check.zlib_eapi
}

/// 切换域名：保存首选域名并（已登录时）用新域名重建客户端。
pub fn switch_task(cx: &Cx, id: ScreenId, domain: String) -> AbortHandle {
    let app = cx.app.clone();
    cx.spawn(id, async move {
        let result: Result<(String, Option<Arc<zlib_eapi::Client>>), AppError> = async {
            let saved = app.settings().set_preferred_domain(&domain)?;
            let client = if app.login().has_session() {
                Some(Arc::new(app.login().load_client().await?))
            } else {
                None
            };
            Ok((saved, client))
        }
        .await;
        TaskMsg::DomainSwitched(result.map_err(Arc::new))
    })
}

pub fn probe_task(cx: &Cx, id: ScreenId, index: usize, domain: String) -> AbortHandle {
    let app = cx.app.clone();
    cx.spawn(id, async move {
        TaskMsg::Probe {
            index,
            check: app.domains().probe(&domain, true).await,
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Mirror,
    Builtin,
}

struct Row {
    domain: String,
    group: Group,
    check: Option<DomainCheck>,
}

enum Mode {
    List,
    Add {
        input: TextInput,
        error: Option<String>,
        checking: bool,
    },
}

pub struct DomainPage {
    id: ScreenId,
    /// 应用上下文：重建行列表时读设置，创建时取自 `Cx`。
    app: AppContext,
    /// 连接错误页打开本页时：关闭后重新执行的命令。
    resume: Option<String>,
    rows: Vec<Row>,
    focused: Option<String>,
    current: String,
    mode: Mode,
    tasks: Vec<AbortHandle>,
    /// 通过探测、等待用户确认信任的镜像。
    candidate: Option<String>,
    /// 等待确认移除的镜像。
    removing: Option<String>,
    tick: usize,
}

impl DomainPage {
    pub fn new(cx: &Cx, resume: Option<String>) -> Self {
        let mut page = Self {
            id: new_id(),
            app: cx.app.clone(),
            resume,
            rows: Vec::new(),
            focused: None,
            current: cx.app.domains().current_domain(),
            mode: Mode::List,
            tasks: Vec::new(),
            candidate: None,
            removing: None,
            tick: 0,
        };
        page.rebuild_rows();
        page.focused = page.order().first().map(|i| page.rows[*i].domain.clone());
        page.recheck(cx);
        page
    }

    fn rebuild_rows(&mut self) {
        let mirrors = self.app.settings().user_mirrors();
        let mut rows: Vec<Row> = mirrors
            .iter()
            .map(|d| Row {
                domain: d.clone(),
                group: Group::Mirror,
                check: None,
            })
            .collect();
        for d in self.app.domains().known_domains() {
            if !mirrors.contains(&d) {
                rows.push(Row {
                    domain: d,
                    group: Group::Builtin,
                    check: None,
                });
            }
        }
        self.rows = rows;
    }

    fn recheck(&mut self, cx: &Cx) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
        for row in &mut self.rows {
            row.check = None;
        }
        let domains: Vec<(usize, String)> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| (i, r.domain.clone()))
            .collect();
        for (i, d) in domains {
            self.tasks.push(probe_task(cx, self.id, i, d));
        }
    }

    /// 显示顺序：镜像在前；组内 可用 → 检查中 → 不可用；其余保持原顺序。
    fn order(&self) -> Vec<usize> {
        let rank = |r: &Row| match &r.check {
            Some(c) if is_usable(c) => 0,
            None => 1,
            Some(_) => 2,
        };
        let mut idx: Vec<usize> = (0..self.rows.len()).collect();
        idx.sort_by_key(|i| (self.rows[*i].group, rank(&self.rows[*i]), *i));
        idx
    }

    fn focused_row(&self) -> Option<usize> {
        let domain = self.focused.as_ref()?;
        self.rows.iter().position(|r| &r.domain == domain)
    }

    fn move_focus(&mut self, delta: isize) {
        let order = self.order();
        if order.is_empty() {
            return;
        }
        let pos = self
            .focused_row()
            .and_then(|r| order.iter().position(|i| *i == r))
            .unwrap_or(0);
        let next = (pos as isize + delta).clamp(0, order.len() as isize - 1) as usize;
        self.focused = Some(self.rows[order[next]].domain.clone());
    }

    fn pending(&self) -> usize {
        self.rows.iter().filter(|r| r.check.is_none()).count()
    }

    fn close(&self) -> Nav {
        match &self.resume {
            Some(cmd) => Nav::Many(vec![Nav::Pop, Nav::Run(cmd.clone())]),
            None => Nav::Pop,
        }
    }

    fn describe(check: &DomainCheck) -> String {
        if check.detail.is_empty() {
            format!("{:?}", check.status)
        } else {
            text::clean(&check.detail)
        }
    }

    fn list_key(&mut self, name: &str, cx: &Cx) -> Nav {
        match name {
            "esc" | "q" | "ctrl+c" => return self.close(),
            "up" | "k" => self.move_focus(-1),
            "down" | "j" => self.move_focus(1),
            "r" => self.recheck(cx),
            "a" => {
                self.mode = Mode::Add {
                    input: TextInput::new(),
                    error: None,
                    checking: false,
                }
            }
            "d" => {
                if let Some(i) = self.focused_row() {
                    if self.rows[i].group == Group::Mirror {
                        let domain = self.rows[i].domain.clone();
                        self.removing = Some(domain.clone());
                        return Nav::Push(Box::new(
                            ConfirmPage::new(
                                "Stop trusting this mirror?",
                                &domain,
                                "Remove",
                                true,
                                Nav::Action(self.id, Action::RemoveMirror),
                            )
                            .note("Built-in domains cannot be removed"),
                        ));
                    }
                    return Nav::info("Only mirrors you added can be removed");
                }
            }
            "enter" => {
                let Some(i) = self.focused_row() else {
                    return Nav::None;
                };
                let row = &self.rows[i];
                return match &row.check {
                    None => Nav::info(format!("Still checking {}", row.domain)),
                    Some(c) if is_usable(c) => {
                        if row.domain == self.current {
                            return Nav::info(format!("Already using {}", row.domain));
                        }
                        switch_task(cx, self.id, row.domain.clone());
                        Nav::None
                    }
                    Some(c) => Nav::error(format!(
                        "{} is not available: {}",
                        row.domain,
                        Self::describe(c)
                    )),
                };
            }
            _ => {}
        }
        Nav::None
    }

    fn add_key(&mut self, key: &KeyEvent, name: &str, cx: &Cx) -> Nav {
        let Mode::Add {
            input,
            error,
            checking,
        } = &mut self.mode
        else {
            return Nav::None;
        };
        if *checking {
            if matches!(name, "esc" | "ctrl+c") {
                *checking = false;
            }
            return Nav::None;
        }
        match name {
            "esc" | "ctrl+c" => self.mode = Mode::List,
            "enter" => match parse_mirror_origin(input.value().trim()) {
                Err(e) => *error = Some(text::redact_urls(&text::clean(&e.to_string()))),
                Ok(origin) => {
                    if self.rows.iter().any(|r| r.domain == origin) {
                        *error = Some(format!("{origin} is already in the list"));
                    } else {
                        *checking = true;
                        *error = None;
                        let id = self.id;
                        let app = cx.app.clone();
                        cx.spawn(id, async move {
                            TaskMsg::MirrorChecked(app.domains().probe(&origin, true).await)
                        });
                    }
                }
            },
            _ => {
                if input.handle_key(key) {
                    *error = None;
                }
            }
        }
        Nav::None
    }
}

impl Page for DomainPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        let name = keys::name(&key);
        match self.mode {
            Mode::List => self.list_key(&name, cx),
            Mode::Add { .. } => self.add_key(&key, &name, cx),
        }
    }

    fn on_paste(&mut self, pasted: &str, _cx: &Cx) -> Nav {
        if let Mode::Add {
            input,
            error,
            checking: false,
        } = &mut self.mode
        {
            input.insert_str(pasted);
            *error = None;
        }
        Nav::None
    }

    fn on_task(&mut self, msg: TaskMsg, _cx: &Cx) -> Nav {
        match msg {
            TaskMsg::Probe { index, check } => {
                if let Some(row) = self.rows.get_mut(index) {
                    if row.domain == check.domain {
                        row.check = Some(check);
                    }
                }
            }
            TaskMsg::MirrorChecked(check) => {
                if let Mode::Add {
                    error, checking, ..
                } = &mut self.mode
                {
                    if !*checking {
                        return Nav::None; // 用户已取消。
                    }
                    *checking = false;
                    if is_usable(&check) {
                        self.candidate = Some(check.domain.clone());
                        let name = check.domain.clone();
                        return Nav::Push(Box::new(
                            ConfirmPage::new("Trust this mirror?", &name, "Trust", false, Nav::Action(self.id, Action::TrustMirror))
                                .note("It answered like Z-Library. Your login cookies will be sent to it."),
                        ));
                    }
                    *error = Some(format!(
                        "{} did not answer like Z-Library: {}",
                        check.domain,
                        Self::describe(&check)
                    ));
                }
            }
            TaskMsg::MirrorSaved(result) => {
                self.candidate = None;
                match result {
                    Ok(origin) => {
                        self.mode = Mode::List;
                        self.rebuild_rows();
                        if let Some(i) = self.rows.iter().position(|r| r.domain == origin) {
                            self.focused = Some(origin.clone());
                            // 刚探测过且通过：直接标为可用，避免重复请求。
                            self.rows[i].check = Some(DomainCheck {
                                domain: origin.clone(),
                                status: zlib_eapi::DomainStatus::Healthy,
                                http_status: Some(200),
                                final_url: origin.clone(),
                                detail: String::new(),
                                zlib_eapi: true,
                            });
                        }
                        return Nav::success(format!("Trusted {origin}"));
                    }
                    Err(e) => return Nav::error(text::redact_urls(&text::clean(&e.to_string()))),
                }
            }
            TaskMsg::MirrorRemoved(result) => {
                self.removing = None;
                match result {
                    Ok(origin) => {
                        if self.current == origin {
                            self.current = DEFAULT_DOMAIN.to_string();
                        }
                        self.rebuild_rows();
                        self.focused = self.order().first().map(|i| self.rows[*i].domain.clone());
                        return Nav::success(format!("Removed {origin}"));
                    }
                    Err(e) => return Nav::error(text::redact_urls(&text::clean(&e.to_string()))),
                }
            }
            TaskMsg::DomainSwitched(result) => match result {
                Ok((domain, client)) => {
                    self.current = domain.clone();
                    let mut navs = Vec::new();
                    if client.is_some() {
                        navs.push(Nav::SetClient(client));
                    }
                    navs.push(Nav::success(format!("Using {domain}")));
                    if self.resume.is_some() {
                        navs.push(self.close());
                    }
                    return Nav::Many(navs);
                }
                Err(e) => return Nav::error(text::redact_urls(&text::clean(&e.to_string()))),
            },
            _ => {}
        }
        Nav::None
    }

    fn on_action(&mut self, action: Action, cx: &Cx) -> Nav {
        match action {
            Action::TrustMirror => {
                if let Some(origin) = self.candidate.clone() {
                    let app = cx.app.clone();
                    cx.spawn(self.id, async move {
                        TaskMsg::MirrorSaved(
                            app.settings().add_user_mirror(&origin).map_err(Arc::new),
                        )
                    });
                }
            }
            Action::RemoveMirror => {
                if let Some(origin) = self.removing.clone() {
                    let app = cx.app.clone();
                    cx.spawn(self.id, async move {
                        TaskMsg::MirrorRemoved(
                            app.settings()
                                .remove_user_mirror(&origin)
                                .map(|()| origin)
                                .map_err(Arc::new),
                        )
                    });
                }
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
        let pending = self.pending();
        let subtitle = if pending > 0 {
            format!(
                "{} Checking {} of {} domains…",
                widgets::spinner(self.tick),
                self.rows.len() - pending,
                self.rows.len()
            )
        } else {
            format!("Current: {}", self.current)
        };
        let order = self.order();
        let focused = self.focused_row();
        let status = match focused.map(|i| &self.rows[i]) {
            Some(Row { check: Some(c), .. }) if !is_usable(c) => Self::describe(c),
            Some(Row {
                check: None,
                domain,
                ..
            }) => format!("Checking {domain}…"),
            _ => String::new(),
        };
        let bindings: &[(&str, &str)] = match self.mode {
            Mode::List => &[
                ("↑/↓", "select"),
                ("enter", "use"),
                ("a", "add mirror"),
                ("d", "remove"),
                ("r", "re-check"),
                ("esc", "back"),
            ],
            Mode::Add { .. } => &[("enter", "check"), ("esc", "cancel")],
        };
        let body = widgets::screen(f, area, th, "Domain", &subtitle, &status, bindings);
        if body.height == 0 {
            return;
        }
        let w = body.width as usize;
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut last_group: Option<Group> = None;
        let has_mirrors = self.rows.iter().any(|r| r.group == Group::Mirror);
        for &i in &order {
            let row = &self.rows[i];
            if has_mirrors && last_group != Some(row.group) {
                if last_group.is_some() {
                    lines.push(Line::raw(""));
                }
                lines.push(Line::from(Span::styled(
                    if row.group == Group::Mirror {
                        "Your mirrors"
                    } else {
                        "Built-in"
                    },
                    bold(th.accent),
                )));
            }
            last_group = Some(row.group);
            let mark = match &row.check {
                None => widgets::spinner(self.tick).to_string(),
                Some(c) if is_usable(c) => "✓".to_string(),
                Some(_) => "✗".to_string(),
            };
            let current = if row.domain == self.current {
                "●"
            } else {
                " "
            };
            let line = if focused == Some(i) {
                list_row(&format!("{current} {mark} {}", row.domain), true, w, th)
            } else {
                // 状态符号单独着色：✓ 绿、✗ 红、检查中 淡色。
                let color = match &row.check {
                    Some(c) if is_usable(c) => th.success,
                    Some(_) => th.error,
                    None => th.muted,
                };
                let tail = text::fit(&format!(" {}", row.domain), w.saturating_sub(5));
                Line::from(vec![
                    Span::styled(format!("  {current} "), fg(th.title)),
                    Span::styled(mark, fg(color)),
                    Span::styled(tail, fg(th.title)),
                ])
            };
            lines.push(line);
        }
        if let Mode::Add {
            input,
            error,
            checking,
        } = &self.mode
        {
            lines.push(Line::raw(""));
            if *checking {
                lines.push(Line::from(Span::styled(
                    format!("{} Checking the mirror…", widgets::spinner(self.tick)),
                    fg(th.accent),
                )));
            } else {
                let mut spans = vec![Span::styled("Mirror URL  ", bold(th.accent))];
                spans.extend(input.spans(w.saturating_sub(12).max(1), true, th));
                lines.push(Line::from(spans));
                if let Some(e) = error {
                    for l in text::wrap(e, w) {
                        lines.push(Line::from(Span::styled(l, fg(th.error))));
                    }
                }
            }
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

    fn page(rows: Vec<(&str, Group, Option<DomainCheck>)>) -> DomainPage {
        DomainPage {
            id: 1,
            app: crate::test_support::app(),
            resume: None,
            rows: rows
                .into_iter()
                .map(|(d, g, c)| Row {
                    domain: d.into(),
                    group: g,
                    check: c,
                })
                .collect(),
            focused: None,
            current: "https://a.example".into(),
            mode: Mode::List,
            tasks: vec![],
            candidate: None,
            removing: None,
            tick: 0,
        }
    }

    #[test]
    fn a_domain_is_usable_only_when_healthy_and_zlib_answered() {
        assert!(is_usable(&check("x", DomainStatus::Healthy, true)));
        assert!(
            !is_usable(&check("x", DomainStatus::Healthy, false)),
            "200 + 非 Z-Library 应答不算可用"
        );
        assert!(!is_usable(&check("x", DomainStatus::Challenged, true)));
    }

    #[test]
    fn rows_are_ordered_mirrors_first_then_available_pending_unavailable() {
        let p = page(vec![
            (
                "https://b1",
                Group::Builtin,
                Some(check("https://b1", DomainStatus::NetworkError, false)),
            ),
            (
                "https://b2",
                Group::Builtin,
                Some(check("https://b2", DomainStatus::Healthy, true)),
            ),
            ("https://b3", Group::Builtin, None),
            (
                "https://m1",
                Group::Mirror,
                Some(check("https://m1", DomainStatus::HttpError, false)),
            ),
        ]);
        let names: Vec<&str> = p
            .order()
            .iter()
            .map(|i| p.rows[*i].domain.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["https://m1", "https://b2", "https://b3", "https://b1"]
        );
    }

    #[test]
    fn focus_follows_the_domain_when_results_reorder_the_rows() {
        let mut p = page(vec![
            ("https://x", Group::Builtin, None),
            ("https://y", Group::Builtin, None),
        ]);
        p.focused = Some("https://y".into());
        // x 检查通过 → 排到前面；焦点必须仍在 y 上。
        p.on_task(
            TaskMsg::Probe {
                index: 0,
                check: check("https://x", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        assert_eq!(p.focused.as_deref(), Some("https://y"));
        assert_eq!(p.focused_row(), Some(1));
    }

    #[test]
    fn a_stale_probe_for_a_different_row_is_ignored() {
        let mut p = page(vec![("https://x", Group::Builtin, None)]);
        p.on_task(
            TaskMsg::Probe {
                index: 0,
                check: check("https://other", DomainStatus::Healthy, true),
            },
            &cx(),
        );
        assert!(
            p.rows[0].check.is_none(),
            "重建行之后迟到的探测不能写进别的行"
        );
    }

    #[test]
    fn enter_refuses_unavailable_domains_with_the_reason() {
        let mut bad = check("https://bad", DomainStatus::DiamWallBlocked, false);
        bad.detail = "DiamWall anti-bot response".into();
        let mut p = page(vec![("https://bad", Group::Builtin, Some(bad))]);
        p.focused = Some("https://bad".into());
        match p.on_key(key(KeyCode::Enter), &cx()) {
            Nav::Notice(crate::page::Tone::Error, m) => {
                assert!(m.contains("not available") && m.contains("DiamWall"), "{m}")
            }
            _ => panic!("expected an error notice"),
        }
    }

    #[test]
    fn enter_on_a_pending_row_says_it_is_still_checking() {
        let mut p = page(vec![("https://x", Group::Builtin, None)]);
        p.focused = Some("https://x".into());
        assert!(matches!(
            p.on_key(key(KeyCode::Enter), &cx()),
            Nav::Notice(crate::page::Tone::Info, _)
        ));
    }

    #[test]
    fn enter_on_the_current_domain_is_a_no_op_notice() {
        let mut p = page(vec![(
            "https://a.example",
            Group::Builtin,
            Some(check("https://a.example", DomainStatus::Healthy, true)),
        )]);
        p.focused = Some("https://a.example".into());
        match p.on_key(key(KeyCode::Enter), &cx()) {
            Nav::Notice(_, m) => assert!(m.contains("Already using")),
            _ => panic!("expected notice"),
        }
    }

    #[test]
    fn only_mirrors_can_be_removed() {
        let mut p = page(vec![
            ("https://b", Group::Builtin, None),
            ("https://m", Group::Mirror, None),
        ]);
        p.focused = Some("https://b".into());
        assert!(matches!(
            p.on_key(key(KeyCode::Char('d')), &cx()),
            Nav::Notice(..)
        ));
        p.focused = Some("https://m".into());
        assert!(matches!(
            p.on_key(key(KeyCode::Char('d')), &cx()),
            Nav::Push(_)
        ));
        assert_eq!(p.removing.as_deref(), Some("https://m"));
    }

    #[test]
    fn adding_a_mirror_validates_the_url_before_probing() {
        let mut p = page(vec![]);
        p.on_key(key(KeyCode::Char('a')), &cx());
        for c in "http://not-https.example".chars() {
            p.on_key(key(KeyCode::Char(c)), &cx());
        }
        p.on_key(key(KeyCode::Enter), &cx());
        match &p.mode {
            Mode::Add {
                error, checking, ..
            } => {
                assert!(error.is_some(), "非法镜像地址要在探测前报错");
                assert!(!*checking, "不应发起探测");
            }
            _ => panic!("should stay in add mode"),
        }
    }

    #[test]
    fn a_mirror_that_does_not_answer_like_zlib_is_not_offered_for_trust() {
        let mut p = page(vec![]);
        p.mode = Mode::Add {
            input: TextInput::new(),
            error: None,
            checking: true,
        };
        let nav = p.on_task(
            TaskMsg::MirrorChecked(check("https://fake.example", DomainStatus::Healthy, false)),
            &cx(),
        );
        assert!(
            matches!(nav, Nav::None),
            "200 但不是 Z-Library 应答：不能进入信任确认"
        );
        match &p.mode {
            Mode::Add { error, .. } => assert!(
                error
                    .as_deref()
                    .is_some_and(|e| e.contains("did not answer like Z-Library"))
            ),
            _ => panic!(),
        }
    }

    #[test]
    fn a_verified_mirror_asks_for_confirmation_before_being_trusted() {
        let mut p = page(vec![]);
        p.mode = Mode::Add {
            input: TextInput::new(),
            error: None,
            checking: true,
        };
        let nav = p.on_task(
            TaskMsg::MirrorChecked(check("https://real.example", DomainStatus::Healthy, true)),
            &cx(),
        );
        assert!(matches!(nav, Nav::Push(_)));
        assert_eq!(p.candidate.as_deref(), Some("https://real.example"));
    }

    #[test]
    fn cancelling_the_check_drops_a_late_answer() {
        let mut p = page(vec![]);
        p.mode = Mode::Add {
            input: TextInput::new(),
            error: None,
            checking: true,
        };
        p.on_key(key(KeyCode::Esc), &cx()); // checking → 取消检查
        let nav = p.on_task(
            TaskMsg::MirrorChecked(check("https://real.example", DomainStatus::Healthy, true)),
            &cx(),
        );
        assert!(matches!(nav, Nav::None) && p.candidate.is_none());
    }

    #[test]
    fn closing_with_a_resume_command_reruns_it() {
        let mut p = page(vec![]);
        p.resume = Some("/search dune".into());
        match p.on_key(key(KeyCode::Esc), &cx()) {
            Nav::Many(v) => assert!(matches!(&v[1], Nav::Run(c) if c == "/search dune")),
            _ => panic!("expected pop + run"),
        }
        let mut plain = page(vec![]);
        assert!(matches!(plain.on_key(key(KeyCode::Esc), &cx()), Nav::Pop));
    }

    #[test]
    fn switching_domain_updates_the_marker_and_propagates_the_new_client() {
        let mut p = page(vec![]);
        let client = Arc::new(zlib_eapi::Client::builder().build().unwrap());
        match p.on_task(
            TaskMsg::DomainSwitched(Ok(("https://new.example".into(), Some(client)))),
            &cx(),
        ) {
            Nav::Many(v) => {
                assert!(matches!(v[0], Nav::SetClient(Some(_))));
                assert!(
                    matches!(&v[1], Nav::Notice(crate::page::Tone::Success, m) if m.contains("new.example"))
                );
            }
            _ => panic!("expected client + notice"),
        }
        assert_eq!(p.current, "https://new.example");
    }

    #[test]
    fn render_marks_current_available_and_unavailable_domains() {
        let mut bad = check("https://down.example", DomainStatus::NetworkError, false);
        bad.detail = "connection failed".into();
        let mut p = page(vec![
            (
                "https://a.example",
                Group::Builtin,
                Some(check("https://a.example", DomainStatus::Healthy, true)),
            ),
            ("https://down.example", Group::Builtin, Some(bad)),
            ("https://wait.example", Group::Builtin, None),
        ]);
        p.focused = Some("https://down.example".into());
        let screen = screen_text(&draw(100, 24, |f| p.render(f, f.area(), &th())));
        assert!(screen.contains("● ✓ https://a.example"), "{screen}");
        assert!(screen.contains("✗ https://down.example") && screen.contains("connection failed"));
        assert!(screen.contains("Checking 2 of 3 domains"));
    }

    #[test]
    fn render_groups_mirrors_under_their_own_heading() {
        let p = page(vec![
            (
                "https://m.example",
                Group::Mirror,
                Some(check("https://m.example", DomainStatus::Healthy, true)),
            ),
            (
                "https://b.example",
                Group::Builtin,
                Some(check("https://b.example", DomainStatus::Healthy, true)),
            ),
        ]);
        let screen = screen_text(&draw(100, 24, |f| p.render(f, f.area(), &th())));
        let (mirrors, builtin) = (
            screen.find("Your mirrors").unwrap(),
            screen.find("Built-in").unwrap(),
        );
        assert!(mirrors < builtin);
    }

    #[test]
    fn rendering_never_panics_on_small_terminals() {
        let th = th();
        let mut p = page(vec![
            ("https://m.example", Group::Mirror, None),
            ("https://b.example", Group::Builtin, None),
        ]);
        for (w, h) in [(1u16, 1u16), (20, 6), (40, 8), (150, 50)] {
            draw(w, h, |f| p.render(f, f.area(), &th));
        }
        p.mode = Mode::Add {
            input: TextInput::new(),
            error: Some("bad".into()),
            checking: false,
        };
        draw(30, 10, |f| p.render(f, f.area(), &th));
    }
}
