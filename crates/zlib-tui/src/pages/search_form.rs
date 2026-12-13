//! 搜索表单：查询词 + 年份范围 + 语言 + 格式 + 精确匹配 + 排序。对应 Go 的 `search_filter_form.go`。
//!
//! 约定：Tab/↓ 前进，Shift+Tab/↑ 后退；Enter 在查询框里直接提交，在语言/格式/排序上打开选择器，
//! 在精确匹配上切换；Ctrl+S 任何位置提交。校验错误显示在对应字段正下方，编辑该字段后清除，
//! 无效年份留在表单上。语言/格式是多选（Space 切换，Ctrl+A 全选/清空），排序是单选；
//! 格式一项都不选 = 不限格式。

use std::sync::Arc;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use zlib_eapi::{Client, Extension, Language, OrderOption, SearchOptions};

use crate::input::TextInput;
use crate::keys;
use crate::page::{Cx, Nav, Page, ScreenId, new_id};
use crate::pages::list::{ListPage, Source};
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg};

pub const ALL_LANGUAGES: [Language; 15] = [
    Language::English,
    Language::Chinese,
    Language::Russian,
    Language::French,
    Language::German,
    Language::Spanish,
    Language::Japanese,
    Language::Korean,
    Language::Italian,
    Language::Portuguese,
    Language::Arabic,
    Language::Dutch,
    Language::Polish,
    Language::Turkish,
    Language::Hindi,
];

pub const ALL_FORMATS: [Extension; 11] = [
    Extension::Epub,
    Extension::Pdf,
    Extension::Mobi,
    Extension::Azw3,
    Extension::Azw,
    Extension::Fb2,
    Extension::Txt,
    Extension::Rtf,
    Extension::Djvu,
    Extension::Djv,
    Extension::Lit,
];

/// `None` = 默认（不发送 order 参数）。
pub const ALL_ORDERS: [Option<OrderOption>; 11] = [
    None,
    Some(OrderOption::BestMatch),
    Some(OrderOption::Popular),
    Some(OrderOption::Newest),
    Some(OrderOption::Recent),
    Some(OrderOption::Date),
    Some(OrderOption::Year),
    Some(OrderOption::TitleAZ),
    Some(OrderOption::TitleZA),
    Some(OrderOption::FileSizeDesc),
    Some(OrderOption::FileSizeAsc),
];

pub fn order_label(order: Option<OrderOption>) -> &'static str {
    match order {
        None => "Default",
        Some(OrderOption::BestMatch) => "Best match",
        Some(OrderOption::Popular) => "Most popular",
        Some(OrderOption::Newest) => "Newest",
        Some(OrderOption::Recent) => "Recently updated",
        Some(OrderOption::Date) => "Date",
        Some(OrderOption::Year) => "Year",
        Some(OrderOption::TitleAZ) => "Title A–Z",
        Some(OrderOption::TitleZA) => "Title Z–A",
        Some(OrderOption::FileSizeDesc) => "Largest first",
        Some(OrderOption::FileSizeAsc) => "Smallest first",
    }
}

fn years_label(from: Option<u32>, to: Option<u32>) -> String {
    match (from, to) {
        (Some(a), Some(b)) => format!("{a}–{b}"),
        (Some(a), None) => format!("from {a}"),
        (None, Some(b)) => format!("to {b}"),
        (None, None) => String::new(),
    }
}

/// 当前筛选条件的一行摘要（结果状态行、加载页、空结果页共用）；没有筛选时为空串。
pub fn summarize(opts: &SearchOptions) -> String {
    let mut parts: Vec<String> = Vec::new();
    let years = years_label(opts.from_year, opts.to_year);
    if !years.is_empty() {
        parts.push(years);
    }
    if !opts.languages.is_empty() {
        parts.push(
            opts.languages
                .iter()
                .map(|l| format!("{l:?}"))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if !opts.extensions.is_empty() {
        parts.push(
            opts.extensions
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if opts.exact {
        parts.push("exact".to_string());
    }
    if opts.order.is_some() {
        parts.push(order_label(opts.order).to_string());
    }
    parts.join(" · ")
}

fn active_filters(opts: &SearchOptions) -> usize {
    [
        opts.from_year.is_some() || opts.to_year.is_some(),
        !opts.languages.is_empty(),
        !opts.extensions.is_empty(),
        opts.exact,
        opts.order.is_some(),
    ]
    .iter()
    .filter(|b| **b)
    .count()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Picker {
    Languages,
    Formats,
    Order,
}

const F_QUERY: usize = 0;
const F_FROM: usize = 1;
const F_TO: usize = 2;
const F_LANG: usize = 3;
const F_FORMAT: usize = 4;
const F_EXACT: usize = 5;
const F_ORDER: usize = 6;
const F_BUTTON: usize = 7;
const FIELD_COUNT: usize = 8;
const LABEL_W: usize = 12;

pub struct SearchFormPage {
    id: ScreenId,
    client: Option<Arc<Client>>,
    query: TextInput,
    from_year: TextInput,
    to_year: TextInput,
    languages: Vec<Language>,
    formats: Vec<Extension>,
    exact: bool,
    order: Option<OrderOption>,
    focus: usize,
    picker: Option<(Picker, usize)>,
    error: Option<(usize, String)>,
    /// 从结果页（Ctrl+F）打开时，提交后要替换掉那一页而不是叠在它上面。
    replaces_list: bool,
}

impl SearchFormPage {
    pub fn new(
        query: &str,
        opts: SearchOptions,
        client: Option<Arc<Client>>,
        replaces_list: bool,
    ) -> Self {
        let mut q = TextInput::with_value(query);
        q.placeholder = "Title, author or ISBN".into();
        let year = |y: Option<u32>| {
            let mut i = TextInput::with_value(&y.map(|v| v.to_string()).unwrap_or_default());
            i.placeholder = "Any".into();
            i
        };
        Self {
            id: new_id(),
            client,
            query: q,
            from_year: year(opts.from_year),
            to_year: year(opts.to_year),
            languages: opts.languages,
            formats: opts.extensions,
            exact: opts.exact,
            order: opts.order,
            focus: F_QUERY,
            picker: None,
            error: None,
            replaces_list,
        }
    }

    fn parse_year(input: &TextInput, label: &str) -> Result<Option<u32>, String> {
        let raw = input.value();
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        match raw.parse::<u32>() {
            Ok(y) if (SearchOptions::MIN_YEAR..=SearchOptions::MAX_YEAR).contains(&y) => {
                Ok(Some(y))
            }
            _ => Err(format!("{label} must be a year such as 1999")),
        }
    }

    /// 校验并构造搜索参数；失败时返回出错的字段和说明。
    fn build(&self) -> Result<(String, SearchOptions), (usize, String)> {
        let query = text::clean(&self.query.value());
        if query.is_empty() {
            return Err((
                F_QUERY,
                "Enter a title, author or ISBN to search for".into(),
            ));
        }
        let from = Self::parse_year(&self.from_year, "From year").map_err(|e| (F_FROM, e))?;
        let to = Self::parse_year(&self.to_year, "To year").map_err(|e| (F_TO, e))?;
        if let (Some(a), Some(b)) = (from, to) {
            if b < a {
                return Err((F_TO, "To year must not be before the from year".into()));
            }
        }
        Ok((
            query,
            SearchOptions {
                exact: self.exact,
                from_year: from,
                to_year: to,
                languages: self.languages.clone(),
                extensions: self.formats.clone(),
                order: self.order,
            },
        ))
    }

    /// 不做校验的当前表单状态（无效年份按“未设置”算）；只用于统计“N active”。
    fn current_options(&self) -> SearchOptions {
        SearchOptions {
            exact: self.exact,
            from_year: self.from_year.value().trim().parse().ok(),
            to_year: self.to_year.value().trim().parse().ok(),
            languages: self.languages.clone(),
            extensions: self.formats.clone(),
            order: self.order,
        }
    }

    fn submit(&mut self, cx: &Cx) -> Nav {
        match self.build() {
            Err((field, message)) => {
                self.focus = field;
                self.error = Some((field, message));
                Nav::None
            }
            Ok((query, opts)) => {
                let Some(client) = self.client.clone() else {
                    return Nav::info("Sign in to continue. Press Enter to sign in.");
                };
                let list = Box::new(ListPage::new(cx, client, Source::Search { query, opts }));
                if self.replaces_list {
                    Nav::Many(vec![Nav::Pop, Nav::Replace(list)])
                } else {
                    Nav::Replace(list)
                }
            }
        }
    }

    fn clear_error_for(&mut self, field: usize) {
        if self.error.as_ref().is_some_and(|(f, _)| *f == field) {
            self.error = None;
        }
    }

    fn open_picker(&mut self, picker: Picker) {
        let cursor = match picker {
            Picker::Order => ALL_ORDERS
                .iter()
                .position(|o| *o == self.order)
                .unwrap_or(0),
            _ => 0,
        };
        self.picker = Some((picker, cursor));
    }

    fn picker_len(picker: Picker) -> usize {
        match picker {
            Picker::Languages => ALL_LANGUAGES.len(),
            Picker::Formats => ALL_FORMATS.len(),
            Picker::Order => ALL_ORDERS.len(),
        }
    }

    fn picker_key(&mut self, picker: Picker, cursor: usize, name: &str) {
        let len = Self::picker_len(picker);
        let mut cursor = cursor;
        match name {
            "esc" | "ctrl+c" | "q" => {
                self.picker = None;
                return;
            }
            "up" | "k" => cursor = (cursor + len - 1) % len,
            "down" | "j" => cursor = (cursor + 1) % len,
            "home" => cursor = 0,
            "end" => cursor = len - 1,
            "space" | "enter" => match picker {
                // 多选：Space 切换，Enter 完成；单选：Space/Enter 都是“选中并关闭”。
                Picker::Languages if name == "space" => {
                    toggle(&mut self.languages, ALL_LANGUAGES[cursor])
                }
                Picker::Formats if name == "space" => {
                    toggle(&mut self.formats, ALL_FORMATS[cursor])
                }
                Picker::Languages | Picker::Formats => {
                    self.picker = None;
                    return;
                }
                Picker::Order => {
                    self.order = ALL_ORDERS[cursor];
                    self.picker = None;
                    return;
                }
            },
            // Ctrl+A：未全选则全选，已全选则清空（格式清空 = 不限）。
            "ctrl+a" => match picker {
                Picker::Languages => select_all(&mut self.languages, &ALL_LANGUAGES),
                Picker::Formats => select_all(&mut self.formats, &ALL_FORMATS),
                Picker::Order => {}
            },
            _ => {}
        }
        self.picker = Some((picker, cursor));
    }

    fn describe_focus(&self) -> &'static str {
        match self.focus {
            F_QUERY => "Title, author or ISBN to search for",
            F_FROM => "Earliest publication year (optional)",
            F_TO => "Latest publication year (optional)",
            F_LANG => "Enter chooses languages; none selected means any language",
            F_FORMAT => "Enter chooses file formats; none selected means any format",
            F_EXACT => "Space toggles exact phrase matching",
            F_ORDER => "Enter chooses how results are sorted",
            _ => "Enter searches",
        }
    }
}

fn toggle<T: PartialEq + Copy>(set: &mut Vec<T>, item: T) {
    if let Some(i) = set.iter().position(|x| *x == item) {
        set.remove(i);
    } else {
        set.push(item);
    }
}

fn select_all<T: PartialEq + Copy>(set: &mut Vec<T>, all: &[T]) {
    if set.len() == all.len() {
        set.clear();
    } else {
        *set = all.to_vec();
    }
}

impl Page for SearchFormPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        let name = keys::name(&key);
        if let Some((picker, cursor)) = self.picker {
            self.picker_key(picker, cursor, &name);
            return Nav::None;
        }
        match name.as_str() {
            "esc" | "ctrl+c" => return Nav::Pop,
            "ctrl+s" => return self.submit(cx),
            "tab" | "down" => self.focus = (self.focus + 1) % FIELD_COUNT,
            "shift+tab" | "up" => self.focus = (self.focus + FIELD_COUNT - 1) % FIELD_COUNT,
            "enter" => match self.focus {
                F_QUERY | F_BUTTON => return self.submit(cx),
                F_FROM | F_TO => self.focus += 1,
                F_LANG => self.open_picker(Picker::Languages),
                F_FORMAT => self.open_picker(Picker::Formats),
                F_EXACT => self.exact = !self.exact,
                F_ORDER => self.open_picker(Picker::Order),
                _ => {}
            },
            "space" if self.focus == F_EXACT => self.exact = !self.exact,
            "space" if self.focus == F_LANG => self.open_picker(Picker::Languages),
            "space" if self.focus == F_FORMAT => self.open_picker(Picker::Formats),
            "space" if self.focus == F_ORDER => self.open_picker(Picker::Order),
            _ => {
                let focus = self.focus;
                let input = match focus {
                    F_QUERY => Some(&mut self.query),
                    F_FROM => Some(&mut self.from_year),
                    F_TO => Some(&mut self.to_year),
                    _ => None,
                };
                if let Some(input) = input {
                    // 年份框只收数字，别的字符根本进不去，省得事后报错。
                    if focus != F_QUERY
                        && keys::printable(&key).is_some_and(|c| !c.is_ascii_digit())
                    {
                        return Nav::None;
                    }
                    if input.handle_key(&key) {
                        self.clear_error_for(focus);
                    }
                }
            }
        }
        Nav::None
    }

    fn on_paste(&mut self, pasted: &str, _cx: &Cx) -> Nav {
        if self.picker.is_some() {
            return Nav::None;
        }
        let focus = self.focus;
        match focus {
            F_QUERY => self.query.insert_str(pasted),
            F_FROM => self.from_year.insert_str(
                &pasted
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>(),
            ),
            F_TO => self.to_year.insert_str(
                &pasted
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>(),
            ),
            _ => return Nav::None,
        }
        self.clear_error_for(focus);
        Nav::None
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        let bindings: &[(&str, &str)] = &[
            ("tab", "next"),
            ("enter", "choose/search"),
            ("ctrl+s", "search"),
            ("esc", "cancel"),
        ];
        let body = widgets::screen(
            f,
            area,
            th,
            "Search",
            "Find books by title, author or ISBN",
            self.describe_focus(),
            bindings,
        );
        if body.height == 0 {
            return;
        }
        let form_w = (body.width as usize).min(100);
        let value_w = form_w.saturating_sub(LABEL_W).max(1);
        let boxed = area.height >= 20;
        let mut lines: Vec<Line<'static>> = Vec::new();

        // 查询框：足够高时是圆角“聊天输入框”，聚焦时 Accent 边框；矮终端退化为一行提示符。
        if boxed {
            let color = if self.focus == F_QUERY {
                th.accent
            } else {
                th.muted
            };
            lines.push(Line::from(Span::styled(
                format!("╭{}╮", "─".repeat(form_w.saturating_sub(2))),
                fg(color),
            )));
            let mut spans = vec![Span::styled("│ ", fg(color))];
            spans.extend(
                self.query
                    .spans(form_w.saturating_sub(4), self.focus == F_QUERY, th),
            );
            spans.push(Span::styled(" │", fg(color)));
            lines.push(Line::from(spans));
            lines.push(Line::from(Span::styled(
                format!("╰{}╯", "─".repeat(form_w.saturating_sub(2))),
                fg(color),
            )));
        } else {
            let mut spans = vec![Span::styled(
                text::pad("Search", LABEL_W),
                if self.focus == F_QUERY {
                    bold(th.accent)
                } else {
                    fg(th.muted)
                },
            )];
            spans.extend(self.query.spans(value_w, self.focus == F_QUERY, th));
            lines.push(Line::from(spans));
        }
        self.push_error(&mut lines, F_QUERY, form_w, th);

        // “Filters ─── N active” 分节标题。
        let active = active_filters(&self.current_options());
        let head = format!(
            "Filters {}",
            if active > 0 {
                format!("{active} active")
            } else {
                String::new()
            }
        );
        let rule = form_w.saturating_sub(text::width(&head) + 1);
        lines.push(Line::from(vec![
            Span::styled("Filters", bold(th.accent)),
            Span::styled(
                format!(
                    " {}",
                    "─".repeat(rule.saturating_sub(if active > 0 {
                        text::width(&format!("{active} active")) + 2
                    } else {
                        0
                    }))
                ),
                fg(th.surface),
            ),
            Span::styled(
                if active > 0 {
                    format!(" {active} active")
                } else {
                    String::new()
                },
                fg(th.muted),
            ),
        ]));

        let row = |index: usize, label: &str, content: Vec<Span<'static>>| -> Line<'static> {
            let label_style = if self.focus == index {
                bold(th.accent)
            } else {
                fg(th.muted)
            };
            let mut spans = vec![Span::styled(text::pad(label, LABEL_W), label_style)];
            spans.extend(content);
            Line::from(spans)
        };
        // 未设置的值（Any / Default / [ ]）用 Muted，设置了的用正文色。
        let value = |s: String, set: bool| -> Vec<Span<'static>> {
            vec![Span::styled(
                text::truncate(&s, value_w),
                if set { fg(th.title) } else { fg(th.muted) },
            )]
        };
        lines.push(row(
            F_FROM,
            "From year",
            self.from_year.spans(value_w, self.focus == F_FROM, th),
        ));
        self.push_error(&mut lines, F_FROM, form_w, th);
        lines.push(row(
            F_TO,
            "To year",
            self.to_year.spans(value_w, self.focus == F_TO, th),
        ));
        self.push_error(&mut lines, F_TO, form_w, th);
        let langs = self
            .languages
            .iter()
            .map(|l| format!("{l:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(row(
            F_LANG,
            "Languages",
            value(
                if langs.is_empty() {
                    "Any".into()
                } else {
                    langs.clone()
                },
                !langs.is_empty(),
            ),
        ));
        let formats = self
            .formats
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(row(
            F_FORMAT,
            "Formats",
            value(
                if formats.is_empty() {
                    "Any".into()
                } else {
                    formats.clone()
                },
                !formats.is_empty(),
            ),
        ));
        lines.push(row(
            F_EXACT,
            "Exact match",
            value(
                if self.exact {
                    "[x]".into()
                } else {
                    "[ ]".into()
                },
                self.exact,
            ),
        ));
        lines.push(row(
            F_ORDER,
            "Sort",
            value(order_label(self.order).to_string(), self.order.is_some()),
        ));
        lines.push(Line::raw(""));
        lines.push(Line::from(widgets::button(
            "Search",
            self.focus == F_BUTTON,
            false,
            th,
        )));
        widgets::lines(f, body, lines);

        if let Some((picker, cursor)) = self.picker {
            self.render_picker(f, area, th, picker, cursor);
        }
    }
}

impl SearchFormPage {
    /// 校验错误显示在字段正下方，换行而不是截断，这样原因始终可读。
    fn push_error(&self, lines: &mut Vec<Line<'static>>, field: usize, width: usize, th: &Theme) {
        if let Some((f, message)) = &self.error {
            if *f == field {
                for l in text::wrap(message, width.saturating_sub(2).max(1)) {
                    lines.push(Line::from(Span::styled(format!("  {l}"), fg(th.error))));
                }
            }
        }
    }

    fn render_picker(&self, f: &mut Frame, area: Rect, th: &Theme, picker: Picker, cursor: usize) {
        widgets::dim(f.buffer_mut(), area, th);
        let (title, labels, selected): (&str, Vec<String>, Vec<bool>) = match picker {
            Picker::Languages => (
                "Languages",
                ALL_LANGUAGES.iter().map(|l| format!("{l:?}")).collect(),
                ALL_LANGUAGES
                    .iter()
                    .map(|l| self.languages.contains(l))
                    .collect(),
            ),
            Picker::Formats => (
                "Formats",
                ALL_FORMATS.iter().map(ToString::to_string).collect(),
                ALL_FORMATS
                    .iter()
                    .map(|e| self.formats.contains(e))
                    .collect(),
            ),
            Picker::Order => (
                "Sort order",
                ALL_ORDERS
                    .iter()
                    .map(|o| order_label(*o).to_string())
                    .collect(),
                ALL_ORDERS.iter().map(|o| *o == self.order).collect(),
            ),
        };
        let multi = picker != Picker::Order;
        let rows = (area.height as usize)
            .saturating_sub(8)
            .clamp(3, labels.len());
        let inner = widgets::dialog(f, area, 40.min(area.width), (rows + 6) as u16, th);
        let surface = ratatui::style::Style::default()
            .bg(th.surface.color())
            .fg(th.title.color());
        let start = if cursor >= rows { cursor + 1 - rows } else { 0 };
        let mut lines = vec![
            Line::from(Span::styled(title, bold(th.accent).bg(th.surface.color()))),
            Line::raw(""),
        ];
        for i in start..(start + rows).min(labels.len()) {
            let mark = match (multi, selected[i]) {
                (true, true) => "[x]",
                (true, false) => "[ ]",
                (false, true) => "(•)",
                (false, false) => "( )",
            };
            let text_row = text::fit(
                &format!(
                    "{} {mark} {}",
                    if i == cursor { ">" } else { " " },
                    labels[i]
                ),
                inner.width as usize,
            );
            let style = if i == cursor {
                surface.add_modifier(ratatui::style::Modifier::BOLD)
            } else {
                surface
            };
            lines.push(Line::from(Span::styled(text_row, style)));
        }
        lines.push(Line::raw(""));
        let hint = if multi {
            "space toggle · ctrl+a all · enter done"
        } else {
            "enter select · esc close"
        };
        lines.push(Line::from(Span::styled(
            text::truncate(hint, inner.width as usize),
            fg(th.muted).bg(th.surface.color()),
        )));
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

    fn th() -> Theme {
        named_theme(DEFAULT_THEME).unwrap()
    }

    fn form() -> SearchFormPage {
        SearchFormPage::new("", SearchOptions::default(), None, false)
    }

    fn typ(page: &mut SearchFormPage, s: &str) {
        for c in s.chars() {
            page.on_key(key(KeyCode::Char(c)), &cx());
        }
    }

    #[test]
    fn empty_query_is_rejected_with_an_error_under_the_query_field() {
        let mut page = form();
        page.on_key(ctrl('s'), &cx());
        assert!(matches!(page.error, Some((F_QUERY, _))));
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th())));
        assert!(screen.contains("Enter a title, author or ISBN"));
    }

    #[test]
    fn invalid_years_stay_on_the_form_and_focus_the_field() {
        let mut page = SearchFormPage::new("dune", SearchOptions::default(), None, false);
        page.from_year.set_value("20x4");
        assert_eq!(page.build().unwrap_err().0, F_FROM);
        page.from_year.set_value("0");
        assert_eq!(page.build().unwrap_err().0, F_FROM, "0 不是有效年份");
        page.from_year.set_value("999");
        assert_eq!(
            page.build().unwrap_err().0,
            F_FROM,
            "年份必须是四位数（与命令行一致）"
        );
        page.from_year.set_value("2010");
        page.to_year.set_value("2000");
        let (field, message) = page.build().unwrap_err();
        assert_eq!(field, F_TO);
        assert!(message.contains("before"));
        page.on_key(ctrl('s'), &cx());
        assert_eq!(page.focus, F_TO, "提交失败时焦点跳到出错字段");
    }

    #[test]
    fn year_boxes_only_accept_digits() {
        let mut page = form();
        page.focus = F_FROM;
        typ(&mut page, "19a9x9");
        assert_eq!(page.from_year.value(), "1999");
        page.on_paste("20-24 ab", &cx());
        assert_eq!(page.from_year.value(), "19992024");
    }

    #[test]
    fn editing_a_field_clears_its_error() {
        let mut page = form();
        page.on_key(ctrl('s'), &cx());
        assert!(page.error.is_some());
        typ(&mut page, "d");
        assert!(page.error.is_none());
    }

    #[test]
    fn build_produces_options_without_an_order_by_default() {
        let mut page =
            SearchFormPage::new("  dune \n messiah ", SearchOptions::default(), None, false);
        page.exact = true;
        let (query, opts) = page.build().unwrap();
        assert_eq!(query, "dune messiah", "查询词折叠空白");
        assert!(
            opts.exact && opts.order.is_none(),
            "未设置排序时不能发送 order"
        );
    }

    #[test]
    fn language_picker_toggles_with_space_and_closes_with_enter() {
        let mut page = form();
        page.focus = F_LANG;
        page.on_key(key(KeyCode::Enter), &cx());
        assert!(page.picker.is_some());
        page.on_key(key(KeyCode::Char(' ')), &cx()); // English
        page.on_key(key(KeyCode::Down), &cx());
        page.on_key(key(KeyCode::Char(' ')), &cx()); // Chinese
        assert_eq!(page.languages, vec![Language::English, Language::Chinese]);
        page.on_key(key(KeyCode::Char(' ')), &cx()); // 再按取消 Chinese
        assert_eq!(page.languages, vec![Language::English]);
        page.on_key(key(KeyCode::Enter), &cx());
        assert!(page.picker.is_none());
    }

    #[test]
    fn ctrl_a_selects_all_formats_then_clears_them() {
        let mut page = form();
        page.focus = F_FORMAT;
        page.on_key(key(KeyCode::Enter), &cx());
        page.on_key(ctrl('a'), &cx());
        assert_eq!(page.formats.len(), ALL_FORMATS.len());
        page.on_key(ctrl('a'), &cx());
        assert!(page.formats.is_empty(), "全选后再按一次应清空 = 不限格式");
    }

    #[test]
    fn sort_picker_selects_one_option_and_can_return_to_default() {
        let mut page = form();
        page.focus = F_ORDER;
        page.on_key(key(KeyCode::Enter), &cx());
        page.on_key(key(KeyCode::Down), &cx());
        page.on_key(key(KeyCode::Enter), &cx());
        assert_eq!(page.order, Some(OrderOption::BestMatch));
        assert!(page.picker.is_none());
        page.on_key(key(KeyCode::Enter), &cx()); // 重新打开，光标应在当前项
        assert_eq!(page.picker, Some((Picker::Order, 1)));
        page.on_key(key(KeyCode::Up), &cx());
        page.on_key(key(KeyCode::Enter), &cx());
        assert_eq!(page.order, None);
    }

    #[test]
    fn esc_in_a_picker_closes_only_the_picker() {
        let mut page = form();
        page.focus = F_LANG;
        page.on_key(key(KeyCode::Enter), &cx());
        assert!(matches!(page.on_key(key(KeyCode::Esc), &cx()), Nav::None));
        assert!(page.picker.is_none());
        assert!(matches!(page.on_key(key(KeyCode::Esc), &cx()), Nav::Pop));
    }

    #[test]
    fn exact_match_toggles_with_space_or_enter() {
        let mut page = form();
        page.focus = F_EXACT;
        page.on_key(key(KeyCode::Char(' ')), &cx());
        assert!(page.exact);
        page.on_key(key(KeyCode::Enter), &cx());
        assert!(!page.exact);
    }

    #[test]
    fn enter_moves_through_the_year_fields_then_on() {
        let mut page = form();
        page.focus = F_FROM;
        page.on_key(key(KeyCode::Enter), &cx());
        assert_eq!(page.focus, F_TO);
    }

    #[test]
    fn summary_lists_only_active_filters_in_a_stable_order() {
        assert_eq!(summarize(&SearchOptions::default()), "");
        let opts = SearchOptions {
            exact: true,
            from_year: Some(2000),
            to_year: Some(2010),
            languages: vec![Language::English, Language::Chinese],
            extensions: vec![Extension::Epub],
            order: Some(OrderOption::Newest),
        };
        assert_eq!(
            summarize(&opts),
            "2000–2010 · English, Chinese · EPUB · exact · Newest"
        );
        assert_eq!(
            summarize(&SearchOptions {
                from_year: Some(1999),
                ..Default::default()
            }),
            "from 1999"
        );
        assert_eq!(
            summarize(&SearchOptions {
                to_year: Some(1999),
                ..Default::default()
            }),
            "to 1999"
        );
        assert_eq!(active_filters(&opts), 5);
        assert_eq!(active_filters(&SearchOptions::default()), 0);
    }

    #[test]
    fn unset_values_read_as_any_default_and_empty_box() {
        let screen = screen_text(&draw(80, 24, |f| form().render(f, f.area(), &th())));
        for want in [
            "Any",
            "Default",
            "[ ]",
            "Filters",
            "Languages",
            "Formats",
            "Exact match",
            "Sort",
        ] {
            assert!(screen.contains(want), "missing {want:?}\n{screen}");
        }
    }

    #[test]
    fn filters_header_counts_active_ones() {
        let opts = SearchOptions {
            exact: true,
            languages: vec![Language::French],
            ..Default::default()
        };
        let page = SearchFormPage::new("x", opts, None, false);
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th())));
        assert!(screen.contains("2 active"), "{screen}");
    }

    #[test]
    fn short_terminals_use_a_plain_prompt_instead_of_a_box() {
        let tall = screen_text(&draw(80, 24, |f| form().render(f, f.area(), &th())));
        assert!(tall.contains('╭'));
        let short = screen_text(&draw(80, 16, |f| form().render(f, f.area(), &th())));
        assert!(!short.contains('╭') && short.contains("Search"), "{short}");
    }

    #[tokio::test]
    async fn submit_replaces_the_form_with_a_loading_result_list() {
        let client = Arc::new(Client::builder().build().unwrap());
        let mut page = SearchFormPage::new("dune", SearchOptions::default(), Some(client), false);
        assert!(matches!(
            page.on_key(key(KeyCode::Enter), &cx()),
            Nav::Replace(_)
        ));
    }

    #[tokio::test]
    async fn submit_from_the_results_page_pops_the_form_then_replaces_the_old_list() {
        let client = Arc::new(Client::builder().build().unwrap());
        let mut page = SearchFormPage::new("dune", SearchOptions::default(), Some(client), true);
        match page.on_key(ctrl('s'), &cx()) {
            Nav::Many(v) => {
                assert!(matches!(v[0], Nav::Pop));
                assert!(matches!(v[1], Nav::Replace(_)));
            }
            _ => panic!("expected pop + replace"),
        }
    }

    #[test]
    fn rendering_never_panics_on_degenerate_sizes() {
        let th = th();
        for (w, h) in [(1u16, 1u16), (20, 6), (40, 10), (200, 60)] {
            let mut page = form();
            draw(w, h, |f| page.render(f, f.area(), &th));
            page.focus = F_LANG;
            page.on_key(key(KeyCode::Enter), &cx());
            draw(w, h, |f| page.render(f, f.area(), &th));
        }
    }
}
