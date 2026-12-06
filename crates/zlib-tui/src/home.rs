//! 首页：渐变字标 + 命令提示（已登录），或登录入口（未登录）。对应 Go 的 `shell_home.go`。
//!
//! 字母用固定字形，终端缩放时字标不会变形；一条 Accent→Link 的渐变横跨所有列，
//! 同一列的所有行颜色相同（与 Crush 的 `ApplyForegroundGrad` 一致）。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::text;
use crate::theme::{Theme, blend_1d};
use crate::widgets::{self, bold, fg};

/// Z L I B 四个字母，每个 5 行 5 列。
const LETTERFORMS: [[&str; 5]; 4] = [
    ["█████", "   ██", "  ██ ", " ██  ", "█████"],
    ["█    ", "█    ", "█    ", "█    ", "█████"],
    ["█████", "  █  ", "  █  ", "  █  ", "█████"],
    ["████ ", "█   █", "████ ", "█   █", "████ "],
];

/// 已登录首页展示的命令（Rust 版只列出确实可用的命令）。
const SHORTCUTS: [(&str, &str); 6] = [
    ("search", "Search books"),
    ("favorites", "Saved books"),
    ("recommended", "Recommended"),
    ("history", "Download history"),
    ("config", "Settings"),
    ("theme", "Color theme"),
];

fn wordmark_rows() -> Vec<String> {
    (0..5)
        .map(|row| {
            LETTERFORMS
                .iter()
                .map(|letter| letter[row])
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

/// 按列给每个字符上色；空格保持无样式。
fn paint_ramp(s: &str, th: &Theme) -> Line<'static> {
    let ramp = blend_1d(text::width(s), th.accent, th.wordmark_ramp_end());
    let spans: Vec<Span<'static>> = s
        .chars()
        .enumerate()
        .map(|(i, c)| {
            if c == ' ' {
                Span::raw(" ")
            } else {
                Span::styled(
                    c.to_string(),
                    bold(ramp.get(i).copied().unwrap_or(th.accent)),
                )
            }
        })
        .collect();
    Line::from(spans)
}

/// 宽 < 32 或高 < 12 时用单行 “ZLIB” 代替五行字标。
fn logo(width: u16, height: u16, th: &Theme) -> Vec<Line<'static>> {
    if width < 32 || height < 12 {
        return vec![paint_ramp("ZLIB", th)];
    }
    wordmark_rows().iter().map(|r| paint_ramp(r, th)).collect()
}

fn shortcut_cell(name: &str, label: &str, width: usize) -> String {
    let command = format!("/{name}");
    if width < 30 {
        return text::truncate(&command, width);
    }
    let gap = 16usize.saturating_sub(text::width(&command)).max(2);
    text::truncate(&format!("{command}{}{label}", " ".repeat(gap)), width)
}

fn shortcut_lines(width: u16, th: &Theme) -> Vec<Line<'static>> {
    let styled = |name: &str, label: &str, w: usize| -> Vec<Span<'static>> {
        let cell = shortcut_cell(name, label, w);
        let cmd_len = text::width(&format!("/{name}")).min(text::width(&cell));
        let (cmd, rest): (String, String) = {
            let mut used = 0;
            let mut a = String::new();
            let mut b = String::new();
            for c in cell.chars() {
                let cw = text::width(&c.to_string());
                if used < cmd_len {
                    a.push(c);
                } else {
                    b.push(c);
                }
                used += cw;
            }
            (a, b)
        };
        vec![
            Span::styled(cmd, bold(th.accent)),
            Span::styled(rest, fg(th.muted)),
        ]
    };
    if width >= 76 {
        // 两列：每列 33 格，列间 4 格间隙。
        SHORTCUTS
            .chunks(2)
            .map(|pair| {
                let mut spans = Vec::new();
                for (i, (name, label)) in pair.iter().enumerate() {
                    let mut cell = styled(name, label, 33);
                    let used: usize = cell.iter().map(|s| text::width(&s.content)).sum();
                    cell.push(Span::raw(" ".repeat(33usize.saturating_sub(used))));
                    if i > 0 {
                        spans.push(Span::raw("    "));
                    }
                    spans.extend(cell);
                }
                Line::from(spans)
            })
            .collect()
    } else {
        // 单列：宽度取内容所需，且不超过终端宽度减 4。
        let need = SHORTCUTS
            .iter()
            .map(|(_, label)| 16 + text::width(label))
            .max()
            .unwrap_or(16);
        let row_w = need.min((width as usize).saturating_sub(4).max(1));
        SHORTCUTS
            .iter()
            .map(|(name, label)| Line::from(styled(name, label, row_w)))
            .collect()
    }
}

fn plain_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|s| text::width(&s.content)).sum()
}

/// 渲染首页。`footer_rows`：底部留给提示行的高度。
pub fn render(f: &mut Frame, area: Rect, th: &Theme, signed_in: bool) {
    widgets::paint_background(f, area, th);
    let footer = 1u16;
    let available = area.height.saturating_sub(footer) as usize;
    if available == 0 {
        return;
    }
    let mut rows = logo(area.width, area.height, th);
    if !signed_in {
        if available.saturating_sub(rows.len()) >= 3 {
            rows.push(Line::raw(""));
            rows.push(Line::from(Span::styled(
                "Sign in to Z-Library",
                bold(th.title),
            )));
        }
        if available.saturating_sub(rows.len()) >= 3 {
            rows.push(Line::raw(""));
        }
        if rows.len() < available {
            rows.push(Line::from(widgets::button("Log in", true, false, th)));
        }
        if rows.len() < available {
            rows.push(Line::from(Span::styled("Email and password", fg(th.muted))));
        }
    } else if available.saturating_sub(rows.len()) >= 4 {
        let gap = if available >= 16 { 2 } else { 1 };
        let room = available.saturating_sub(rows.len() + gap + 1);
        if room > 0 {
            for _ in 0..gap {
                rows.push(Line::raw(""));
            }
            rows.extend(shortcut_lines(area.width, th).into_iter().take(room));
        }
    }
    rows.truncate(available);

    let top = (available - rows.len()) / 2;
    let centered: Vec<Line<'static>> = rows
        .into_iter()
        .map(|line| {
            let pad = (area.width as usize).saturating_sub(plain_width(&line)) / 2;
            let mut spans = vec![Span::raw(" ".repeat(pad))];
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect();
    let body = Rect::new(
        area.x,
        area.y + top as u16,
        area.width,
        (available - top) as u16,
    );
    widgets::lines(f, body, centered);

    let hint = if signed_in {
        "/ commands · ctrl+c quit"
    } else {
        "enter log in · ctrl+c quit"
    };
    let footer_rect = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    f.render_widget(
        ratatui::widgets::Paragraph::new(Line::from(Span::styled(
            format!(" {hint}"),
            fg(th.muted),
        ))),
        footer_rect,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DEFAULT_THEME, named_theme};
    use crate::widgets::testing::{draw, screen_text};

    fn th() -> Theme {
        named_theme(DEFAULT_THEME).unwrap()
    }

    #[test]
    fn wordmark_is_five_rows_of_equal_width() {
        let rows = wordmark_rows();
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().all(|r| text::width(r) == 23), "{rows:?}");
    }

    #[test]
    fn signed_in_home_lists_commands_in_two_columns_when_wide() {
        let t = th();
        let out = draw(100, 30, |f| render(f, f.area(), &t, true));
        let screen = screen_text(&out);
        assert!(screen.contains("/search") && screen.contains("/favorites"));
        let row = out.iter().find(|l| l.contains("/search")).unwrap();
        assert!(row.contains("/favorites"), "宽终端应并排两列: {row:?}");
    }

    #[test]
    fn signed_in_home_uses_one_column_when_narrow() {
        let t = th();
        let out = draw(60, 30, |f| render(f, f.area(), &t, true));
        let row = out.iter().find(|l| l.contains("/search")).unwrap();
        assert!(!row.contains("/favorites"), "{row:?}");
        assert!(screen_text(&out).contains("/theme"));
    }

    #[test]
    fn signed_out_home_shows_the_login_button_and_no_command_list() {
        let t = th();
        let screen = screen_text(&draw(80, 24, |f| render(f, f.area(), &t, false)));
        assert!(screen.contains("Sign in to Z-Library"));
        assert!(screen.contains("Log in"));
        assert!(screen.contains("Email and password"));
        assert!(!screen.contains("/search"));
    }

    #[test]
    fn tiny_terminal_falls_back_to_the_plain_word() {
        let t = th();
        let screen = screen_text(&draw(28, 10, |f| render(f, f.area(), &t, true)));
        assert!(screen.contains("ZLIB"));
        assert!(!screen.contains('█'));
    }

    #[test]
    fn rendering_never_panics_on_degenerate_sizes() {
        let t = th();
        for (w, h) in [(1, 1), (5, 2), (31, 11), (200, 3), (80, 1)] {
            for signed_in in [true, false] {
                draw(w, h, |f| render(f, f.area(), &t, signed_in));
            }
        }
    }
}
