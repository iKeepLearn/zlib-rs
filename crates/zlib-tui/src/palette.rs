//! 命令面板：居中的对话框，盖在当前页面上。对应 Go 的 `shell_palette.go`。
//!
//! 输入以 `/` 开头；输入内容过滤命令（前缀匹配在前，包含匹配在后）；
//! ↑/↓ 循环（首尾相接）；Tab 补全；Enter 执行——即使只输入了命令名的一部分
//! （`/th` 会选中 `/theme`）；带空格表示已有参数（`/search dune`），原样执行。

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use crate::input::TextInput;
use crate::keys;
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg};

pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "search",
        description: "Search books with filters",
    },
    Command {
        name: "favorites",
        description: "Show favorite books",
    },
    Command {
        name: "recommended",
        description: "Show recommended books",
    },
    Command {
        name: "most-popular",
        description: "Show most popular books",
    },
    Command {
        name: "history",
        description: "Show download history",
    },
    Command {
        name: "profile",
        description: "Show account profile and download quota",
    },
    Command {
        name: "config",
        description: "View or edit domain and download settings",
    },
    Command {
        name: "theme",
        description: "Choose a color theme",
    },
    Command {
        name: "doctor",
        description: "Find working Z-Library domains",
    },
    Command {
        name: "login",
        description: "Log in with email and password",
    },
    Command {
        name: "logout",
        description: "Delete the saved session",
    },
    Command {
        name: "quit",
        description: "Exit zlib",
    },
];

/// 过滤命令：前缀匹配在前，其余“包含”匹配在后。输入含空格（已在写参数）时没有候选。
pub fn matches(value: &str) -> Vec<&'static Command> {
    let Some(rest) = value.strip_prefix('/') else {
        return Vec::new();
    };
    if rest.contains(' ') {
        return Vec::new();
    }
    let mut out: Vec<&Command> = COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(rest))
        .collect();
    if !rest.is_empty() {
        out.extend(
            COMMANDS
                .iter()
                .filter(|c| !c.name.starts_with(rest) && c.name.contains(rest)),
        );
    }
    out
}

/// 对话框一次显示几个命令：宽/高足够时两行一项（名称 + 描述），80×24 下 5 项；否则每项一行。
pub fn visible_rows(width: u16, height: u16) -> usize {
    if two_line(width, height) {
        5
    } else {
        (height as usize).saturating_sub(10).clamp(1, 8)
    }
}

fn two_line(width: u16, height: u16) -> bool {
    width >= 56 && height >= 18
}

pub enum Outcome {
    Stay,
    Close,
    /// 要执行的完整命令文本（含 `/`）。
    Run(String),
}

pub struct Palette {
    input: TextInput,
    selection: usize,
    offset: usize,
}

impl Palette {
    pub fn new() -> Self {
        Self {
            input: TextInput::with_value("/"),
            selection: 0,
            offset: 0,
        }
    }

    #[cfg(test)]
    pub fn value(&self) -> String {
        self.input.value()
    }

    pub fn paste(&mut self, text: &str) {
        self.input.insert_str(text);
        self.selection = 0;
        self.offset = 0;
    }

    fn ensure_visible(&mut self, rows: usize, count: usize) {
        let rows = rows.max(1);
        self.offset = self.offset.min(count.saturating_sub(rows));
        if self.selection < self.offset {
            self.offset = self.selection;
        } else if self.selection >= self.offset + rows {
            self.offset = self.selection + 1 - rows;
        }
    }

    pub fn on_key(&mut self, key: &KeyEvent, rows: usize) -> Outcome {
        let value = self.input.value();
        let items = matches(&value);
        match keys::name(key).as_str() {
            "esc" | "ctrl+c" => return Outcome::Close,
            "up" if !items.is_empty() => {
                self.selection = (self.selection + items.len() - 1) % items.len()
            }
            "down" if !items.is_empty() => self.selection = (self.selection + 1) % items.len(),
            "tab" => {
                if let Some(cmd) = items.get(self.selection.min(items.len().saturating_sub(1))) {
                    self.input.set_value(&format!("/{}", cmd.name));
                    self.selection = 0;
                }
            }
            "enter" => {
                if value.contains(' ') || items.is_empty() {
                    return Outcome::Run(value);
                }
                let idx = self.selection.min(items.len() - 1);
                return Outcome::Run(format!("/{}", items[idx].name));
            }
            _ => {
                if self.input.handle_key(key) {
                    self.selection = 0;
                    self.offset = 0;
                    // 把 “/” 删光 = 退出面板。
                    if self.input.is_empty() {
                        return Outcome::Close;
                    }
                }
            }
        }
        let count = matches(&self.input.value()).len();
        self.ensure_visible(rows, count);
        Outcome::Stay
    }

    pub fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let (w, h) = (area.width, area.height);
        let value = self.input.value();
        let items = matches(&value);
        let selected = self.selection.min(items.len().saturating_sub(1));

        if w < 32 || h < 12 {
            // 太小放不下对话框：退化为紧凑的整屏版本。
            widgets::paint_background(f, area, th);
            let row = items
                .get(selected)
                .map_or("No matching commands".to_string(), |c| {
                    format!("> /{}", c.name)
                });
            widgets::lines(
                f,
                area,
                vec![
                    Line::from(Span::styled("Commands", bold(th.accent))),
                    Line::from(Span::styled(
                        text::truncate(&format!("> {value}"), w as usize),
                        fg(th.title),
                    )),
                    Line::from(Span::styled(text::truncate(&row, w as usize), fg(th.title))),
                    Line::from(Span::styled("Esc close", fg(th.muted))),
                ],
            );
            return;
        }

        let panel_w = 70.min(w - 2);
        let two = two_line(w, h);
        let rows = visible_rows(w, h);
        let list_h = rows * if two { 2 } else { 1 };
        // 边框 2 + 上下内边距 2 + 标题/输入/空行 3 + 列表 + 空行/提示 2
        let panel_h = (list_h + 9) as u16;
        let inner = widgets::dialog(f, area, panel_w, panel_h, th);
        let iw = inner.width as usize;
        let surface = Style::default().bg(th.surface.color()).fg(th.title.color());

        let mut content: Vec<Line<'static>> = vec![
            Line::from(Span::styled(
                "Commands",
                bold(th.accent).bg(th.surface.color()),
            )),
            {
                let mut spans = vec![Span::styled("> ", fg(th.accent).bg(th.surface.color()))];
                spans.extend(self.input.spans(iw.saturating_sub(2), true, th));
                Line::from(spans)
            },
            Line::raw(""),
        ];
        if items.is_empty() {
            content.push(Line::from(Span::styled(
                "  No matching commands",
                fg(th.muted).bg(th.surface.color()),
            )));
        }
        let start = self.offset.min(items.len().saturating_sub(rows));
        let start = if selected < start {
            selected
        } else if selected >= start + rows {
            selected + 1 - rows
        } else {
            start
        };
        for (i, cmd) in items.iter().enumerate().skip(start).take(rows) {
            let sel = i == selected;
            let (name_style, desc_style) = if sel {
                let s = Style::default()
                    .fg(th.surface.color())
                    .bg(th.accent.color());
                (s.add_modifier(Modifier::BOLD), s)
            } else {
                (surface, fg(th.muted).bg(th.surface.color()))
            };
            let prefix = if sel { "> " } else { "  " };
            content.push(Line::from(Span::styled(
                text::fit(&format!("{prefix}/{}", cmd.name), iw),
                name_style,
            )));
            if two {
                content.push(Line::from(Span::styled(
                    text::fit(&format!("  {}", cmd.description), iw),
                    desc_style,
                )));
            }
        }
        while content.len() < list_h + 3 {
            content.push(Line::raw(""));
        }
        content.push(Line::raw(""));
        let bindings: Vec<(&str, &str)> = if iw < 48 {
            vec![("↑/↓", "choose"), ("Enter", "run"), ("Esc", "close")]
        } else {
            vec![
                ("↑/↓", "choose"),
                ("Tab", "complete"),
                ("Enter", "run"),
                ("Esc", "close"),
            ]
        };
        let hint = widgets::hints(&bindings, iw, th);
        content.push(Line::from(
            hint.spans
                .into_iter()
                .map(|s| Span::styled(s.content, s.style.bg(th.surface.color())))
                .collect::<Vec<_>>(),
        ));
        let body = Rect::new(
            inner.x,
            inner.y + 1,
            inner.width,
            inner.height.saturating_sub(1),
        );
        widgets::lines(f, body, content);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{ctrl, key};
    use crate::theme::{named_theme, DEFAULT_THEME};
    use crate::widgets::testing::{draw, screen_text};
    use crossterm::event::KeyCode;

    fn names(value: &str) -> Vec<&'static str> {
        matches(value).iter().map(|c| c.name).collect()
    }

    #[test]
    fn bare_slash_lists_every_command_in_declared_order() {
        let all = names("/");
        assert_eq!(all.len(), COMMANDS.len());
        assert_eq!(all[0], "search");
        assert_eq!(*all.last().unwrap(), "quit");
    }

    #[test]
    fn prefix_matches_come_before_substring_matches() {
        // "o" 是 favorites(包含)/ recommended(包含)/ doctor(包含)/ most-popular(包含)… 没有以 o 开头的命令。
        // "re" 以 recommended 开头；config/… 不含 "re"；"history" 不含。
        assert_eq!(names("/re"), vec!["recommended"]);
        // "log": login/logout 前缀；无其它。
        assert_eq!(names("/log"), vec!["login", "logout"]);
        // "t": theme 前缀在前，其余仅包含 t 的在后（search 不含 t? 含）。
        let t = names("/t");
        assert_eq!(t[0], "theme");
        assert!(t.len() > 1 && t.contains(&"history"));
    }

    #[test]
    fn typing_a_space_means_arguments_so_there_are_no_candidates() {
        assert!(names("/search dune").is_empty());
        assert!(names("search").is_empty(), "没有斜杠不是命令");
    }

    #[test]
    fn enter_runs_the_selected_command_even_when_partially_typed() {
        let mut p = Palette::new();
        for c in "th".chars() {
            p.on_key(&key(KeyCode::Char(c)), 5);
        }
        match p.on_key(&key(KeyCode::Enter), 5) {
            Outcome::Run(cmd) => assert_eq!(cmd, "/theme"),
            _ => panic!("expected Run"),
        }
    }

    #[test]
    fn enter_with_arguments_runs_the_text_as_typed() {
        let mut p = Palette::new();
        for c in "search dune".chars() {
            p.on_key(&key(KeyCode::Char(c)), 5);
        }
        match p.on_key(&key(KeyCode::Enter), 5) {
            Outcome::Run(cmd) => assert_eq!(cmd, "/search dune"),
            _ => panic!("expected Run"),
        }
    }

    #[test]
    fn unknown_command_is_passed_through_so_dispatch_can_report_it() {
        let mut p = Palette::new();
        for c in "zzz".chars() {
            p.on_key(&key(KeyCode::Char(c)), 5);
        }
        match p.on_key(&key(KeyCode::Enter), 5) {
            Outcome::Run(cmd) => assert_eq!(cmd, "/zzz"),
            _ => panic!("expected Run"),
        }
    }

    #[test]
    fn selection_wraps_in_both_directions() {
        let mut p = Palette::new();
        p.on_key(&key(KeyCode::Up), 5);
        assert_eq!(
            p.selection,
            COMMANDS.len() - 1,
            "从第一项向上应回到最后一项"
        );
        p.on_key(&key(KeyCode::Down), 5);
        assert_eq!(p.selection, 0, "从最后一项向下应回到第一项");
    }

    #[test]
    fn window_scrolls_to_keep_the_selection_visible() {
        let mut p = Palette::new();
        for _ in 0..7 {
            p.on_key(&key(KeyCode::Down), 5);
        }
        assert_eq!(p.selection, 7);
        assert!(p.offset <= 7 && 7 < p.offset + 5, "offset={}", p.offset);
        for _ in 0..7 {
            p.on_key(&key(KeyCode::Up), 5);
        }
        assert_eq!(p.offset, 0);
    }

    #[test]
    fn tab_completes_the_selected_command_into_the_input() {
        let mut p = Palette::new();
        p.on_key(&key(KeyCode::Char('h')), 5);
        p.on_key(&key(KeyCode::Tab), 5);
        assert_eq!(p.value(), "/history");
    }

    #[test]
    fn deleting_the_slash_or_pressing_esc_closes() {
        let mut p = Palette::new();
        assert!(matches!(
            p.on_key(&key(KeyCode::Backspace), 5),
            Outcome::Close
        ));
        let mut p = Palette::new();
        assert!(matches!(p.on_key(&key(KeyCode::Esc), 5), Outcome::Close));
        let mut p = Palette::new();
        assert!(matches!(p.on_key(&ctrl('c'), 5), Outcome::Close));
    }

    #[test]
    fn dialog_at_80x24_shows_five_commands_with_descriptions() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let p = Palette::new();
        let screen = screen_text(&draw(80, 24, |f| p.render(f, f.area(), &th)));
        for name in [
            "/search",
            "/favorites",
            "/recommended",
            "/most-popular",
            "/history",
        ] {
            assert!(screen.contains(name), "missing {name}");
        }
        assert!(!screen.contains("/profile"), "第 6 项应在可视窗口之外");
        assert!(screen.contains("Search books with filters"));
        assert!(screen.contains("Tab complete"));
    }

    #[test]
    fn narrow_dialog_uses_one_line_per_command() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let p = Palette::new();
        let screen = screen_text(&draw(50, 24, |f| p.render(f, f.area(), &th)));
        assert!(!screen.contains("Search books with filters"));
        assert!(screen.contains("/search"));
    }

    #[test]
    fn tiny_terminal_degrades_to_a_compact_view() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let p = Palette::new();
        let screen = screen_text(&draw(30, 8, |f| p.render(f, f.area(), &th)));
        assert!(screen.contains("Commands") && screen.contains("Esc close"));
    }

    #[test]
    fn empty_filter_shows_a_no_match_message() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let mut p = Palette::new();
        for c in "qqq".chars() {
            p.on_key(&key(KeyCode::Char(c)), 5);
        }
        let screen = screen_text(&draw(80, 24, |f| p.render(f, f.area(), &th)));
        assert!(screen.contains("No matching commands"));
    }
}
