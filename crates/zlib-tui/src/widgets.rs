//! 通用控件与页面骨架：按钮、对话框、进度条、spinner、底部按键提示、整页布局。
//!
//! 所有“操作”都用同一种无边框按钮（对应 Go 的 `renderActionButton`）：左右各 2 格内边距，
//! 静止时用 Surface 背景，聚焦时用 Accent 背景——靠填充色表示焦点，不加 `>` 前缀；
//! 聚焦的危险操作用 Error 色填充。

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::text;
use crate::theme::{Rgb, Theme};

/// bubbles 的 `spinner.Dot` 帧。
const SPINNER_FRAMES: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];

pub fn spinner(tick: usize) -> &'static str {
    SPINNER_FRAMES[tick % SPINNER_FRAMES.len()]
}

pub fn fg(c: Rgb) -> Style {
    Style::default().fg(c.color())
}

pub fn bold(c: Rgb) -> Style {
    fg(c).add_modifier(Modifier::BOLD)
}

/// 整屏背景/前景：设置主题的底色，让浅色主题在深色终端上（或反之）仍然可读。
pub fn paint_background(f: &mut Frame, area: Rect, th: &Theme) {
    f.render_widget(Clear, area);
    f.render_widget(
        Block::default().style(
            Style::default()
                .bg(th.background.color())
                .fg(th.title.color()),
        ),
        area,
    );
}

pub fn button(label: &str, focused: bool, danger: bool, th: &Theme) -> Span<'static> {
    let style = if focused {
        let bg = if danger { th.error } else { th.accent };
        Style::default()
            .fg(th.surface.color())
            .bg(bg.color())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(th.title.color()).bg(th.surface.color())
    };
    Span::styled(format!("  {label}  "), style)
}

/// 一行并排的按钮，按钮之间用面板背景色的空隙隔开（否则终端底色会从缝里透出来）。
pub fn button_row(labels: &[(&str, bool, bool)], gap_style: Style, th: &Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (label, focused, danger)) in labels.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", gap_style));
        }
        spans.push(button(label, *focused, *danger, th));
    }
    Line::from(spans)
}

/// 居中的矩形，尺寸不超过 `area`。
pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

/// 把整块区域压暗成 Muted 色（对应 Go 里用 `ansi.Strip` 后再染 Muted 做对话框背景）。
pub fn dim(buf: &mut Buffer, area: Rect, th: &Theme) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buf[(x, y)];
            cell.set_style(
                Style::default()
                    .fg(th.muted.color())
                    .bg(th.background.color())
                    .remove_modifier(Modifier::BOLD | Modifier::REVERSED),
            );
        }
    }
}

/// 在 `area` 里画一个圆角、Accent 边框、Surface 背景的对话框，返回内部区域（已留 1 格内边距）。
pub fn dialog(f: &mut Frame, area: Rect, w: u16, h: u16, th: &Theme) -> Rect {
    let rect = centered(area, w, h);
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(fg(th.accent))
        .style(Style::default().bg(th.surface.color()).fg(th.title.color()));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    )
}

/// `━` 填充 / `─` 空槽的水平进度条。
pub fn progress_line(width: usize, fraction: f64, fill: Rgb, empty: Rgb) -> Line<'static> {
    let fraction = fraction.clamp(0.0, 1.0);
    let filled = ((width as f64) * fraction).round() as usize;
    let filled = filled.min(width);
    Line::from(vec![
        Span::styled("━".repeat(filled), fg(fill)),
        Span::styled("─".repeat(width - filled), fg(empty)),
    ])
}

/// 底部按键提示：`key desc · key desc`，键用 Accent，说明用 Muted。放不下时从右往左丢弃。
pub fn hints(bindings: &[(&str, &str)], width: usize, th: &Theme) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for (i, (key, desc)) in bindings.iter().enumerate() {
        let sep = if i > 0 { 3 } else { 0 };
        let need = sep + text::width(key) + 1 + text::width(desc);
        if used + need > width {
            break;
        }
        if i > 0 {
            spans.push(Span::styled(" · ", fg(th.muted)));
        }
        spans.push(Span::styled((*key).to_string(), fg(th.accent)));
        spans.push(Span::styled(format!(" {desc}"), fg(th.muted)));
        used += need;
    }
    Line::from(spans)
}

/// 整页骨架（对应 Go 的 `screenView`）：标题、副标题、空行、正文、状态行、空行、按键提示。
/// 返回正文区域。终端太矮时退化为“标题 + Enlarge terminal + 提示”。
pub fn screen(
    f: &mut Frame,
    area: Rect,
    th: &Theme,
    title: &str,
    subtitle: &str,
    status: &str,
    bindings: &[(&str, &str)],
) -> Rect {
    paint_background(f, area, th);
    let w = area.width as usize;
    if area.height < 7 {
        let lines = [
            Line::from(Span::styled(text::truncate(title, w), bold(th.accent))),
            Line::from(Span::styled("Enlarge terminal", fg(th.muted))),
            hints(bindings, w, th),
        ];
        let n = (area.height as usize).min(lines.len());
        f.render_widget(Paragraph::new(lines[..n].to_vec()), area);
        return Rect::new(area.x, area.y, 0, 0);
    }
    let header = vec![
        Line::from(Span::styled(text::truncate(title, w), bold(th.accent))),
        Line::from(Span::styled(text::truncate(subtitle, w), fg(th.muted))),
    ];
    f.render_widget(
        Paragraph::new(header),
        Rect::new(area.x, area.y, area.width, 2),
    );
    let footer_y = area.bottom() - 1;
    f.render_widget(
        Paragraph::new(hints(bindings, w, th)),
        Rect::new(area.x, footer_y, area.width, 1),
    );
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text::truncate(status, w),
            fg(th.muted),
        ))),
        Rect::new(area.x, area.bottom() - 3, area.width, 1),
    );
    Rect::new(area.x, area.y + 3, area.width, area.height - 6)
}

/// 把若干行渲染进 `area`，超出高度的行丢弃。
pub fn lines(f: &mut Frame, area: Rect, lines: Vec<Line<'static>>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let keep = lines.len().min(area.height as usize);
    f.render_widget(
        Paragraph::new(lines.into_iter().take(keep).collect::<Vec<_>>()),
        area,
    );
}

/// 一行带选中态的列表项（对应 Go 的 `styledListRow`）：选中为 `> ` 前缀 + Surface 背景 + 粗体。
pub fn list_row(label: &str, selected: bool, width: usize, th: &Theme) -> Line<'static> {
    let prefix = if selected { "> " } else { "  " };
    let body = text::fit(&format!("{prefix}{label}"), width.max(1));
    let mut style = fg(th.title);
    if selected {
        style = style.bg(th.surface.color()).add_modifier(Modifier::BOLD);
    }
    Line::from(Span::styled(body, style))
}

/// 在某一行右端叠画一段文字（外壳的反馈消息显示在标题行右端）。
pub fn put_right(buf: &mut Buffer, area: Rect, y: u16, content: &str, style: Style) {
    let w = text::width(content) as u16;
    if w == 0 || w + 1 > area.width || y >= area.bottom() {
        return;
    }
    let x = area.right() - w - 1;
    buf.set_string(x, y, content, style);
}

#[cfg(test)]
pub mod testing {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    /// 渲染并取出整屏文本，每行右侧空白去掉——页面测试用来断言“屏幕上能看到什么”。
    pub fn draw(
        width: u16,
        height: u16,
        mut render: impl FnMut(&mut ratatui::Frame),
    ) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| render(f)).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < width {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    pub fn screen_text(lines: &[String]) -> String {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{named_theme, DEFAULT_THEME};

    fn th() -> Theme {
        named_theme(DEFAULT_THEME).unwrap()
    }

    #[test]
    fn centered_never_exceeds_the_area() {
        let r = centered(Rect::new(0, 0, 40, 10), 100, 100);
        assert_eq!((r.width, r.height), (40, 10));
        let r = centered(Rect::new(0, 0, 80, 24), 20, 6);
        assert_eq!((r.x, r.y), (30, 9));
    }

    #[test]
    fn progress_line_fills_proportionally_and_clamps() {
        let total = |l: &Line<'_>| {
            l.spans
                .iter()
                .map(|s| text::width(&s.content))
                .sum::<usize>()
        };
        let t = th();
        for fraction in [-1.0, 0.0, 0.5, 1.0, 7.0] {
            let line = progress_line(20, fraction, t.accent, t.surface);
            assert_eq!(total(&line), 20, "fraction {fraction}");
        }
        let half = progress_line(20, 0.5, t.accent, t.surface);
        assert_eq!(half.spans[0].content.chars().count(), 10);
    }

    #[test]
    fn hints_drop_trailing_items_instead_of_overflowing() {
        let t = th();
        let line = hints(
            &[("↑/↓", "select"), ("enter", "download"), ("esc", "back")],
            18,
            &t,
        );
        let shown: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text::width(&shown) <= 18, "{shown:?}");
        assert!(shown.contains("select"));
        assert!(!shown.contains("back"));
    }

    #[test]
    fn list_row_marks_selection_with_prefix_and_fills_width() {
        let t = th();
        let row = list_row("Dune", true, 12, &t);
        let s: String = row.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(s.starts_with("> Dune"));
        assert_eq!(text::width(&s), 12);
        let plain: String = list_row("Dune", false, 12, &t)
            .spans
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert!(plain.starts_with("  Dune"));
    }

    #[test]
    fn screen_on_a_tiny_terminal_asks_to_enlarge() {
        let t = th();
        let out = testing::draw(30, 5, |f| {
            screen(f, f.area(), &t, "Profile", "", "", &[("esc", "back")]);
        });
        assert!(testing::screen_text(&out).contains("Enlarge terminal"));
    }

    #[test]
    fn screen_returns_a_body_between_header_and_footer() {
        let t = th();
        let mut body = Rect::default();
        let out = testing::draw(40, 12, |f| {
            body = screen(
                f,
                f.area(),
                &t,
                "Title",
                "sub",
                "status",
                &[("esc", "back")],
            );
        });
        assert_eq!((body.y, body.height), (3, 6));
        assert!(out[0].starts_with("Title"));
        assert!(out[1].starts_with("sub"));
        assert!(out[11].starts_with("esc back"));
    }

    #[test]
    fn dialog_draws_a_bordered_box_and_returns_padded_inner() {
        let t = th();
        let mut inner = Rect::default();
        let out = testing::draw(40, 12, |f| {
            inner = dialog(f, f.area(), 20, 6, &t);
        });
        assert_eq!((inner.width, inner.height), (16, 4));
        assert!(out.iter().any(|l| l.contains('╭')) && out.iter().any(|l| l.contains('╯')));
    }
}
