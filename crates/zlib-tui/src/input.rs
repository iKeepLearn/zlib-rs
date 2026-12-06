//! 单行文本输入框（支持遮罩、粘贴、横向滚动、宽字符）。
//!
//! ratatui 没有内置输入组件。光标位置按 `char` 下标存储，渲染时再换算成显示列，
//! 这样中日韩输入下光标不会落在字符中间。

use crossterm::event::KeyEvent;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use unicode_width::UnicodeWidthChar;

use crate::keys;
use crate::theme::Theme;

#[derive(Clone, Debug, Default)]
pub struct TextInput {
    chars: Vec<char>,
    cursor: usize,
    /// 密码框：显示为 •，永不泄露真实内容。
    pub masked: bool,
    pub placeholder: String,
}

impl TextInput {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_value(value: &str) -> Self {
        let mut input = Self::new();
        input.set_value(value);
        input
    }

    pub fn masked() -> Self {
        Self {
            masked: true,
            ..Self::default()
        }
    }

    pub fn value(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn set_value(&mut self, value: &str) {
        self.chars = value.chars().filter(|c| !c.is_control()).collect();
        self.cursor = self.chars.len();
    }

    #[cfg(test)]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// 插入文本（粘贴）。控制字符（含换行）被丢弃：这是单行框，且避免粘贴内容里夹带转义序列。
    pub fn insert_str(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    /// 处理编辑/移动按键；返回是否消费了该按键（调用方据此决定是否继续分发）。
    pub fn handle_key(&mut self, key: &KeyEvent) -> bool {
        if let Some(c) = keys::printable(key) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
            return true;
        }
        match keys::name(key).as_str() {
            "left" | "ctrl+b" => self.cursor = self.cursor.saturating_sub(1),
            "right" | "ctrl+f" => self.cursor = (self.cursor + 1).min(self.chars.len()),
            "home" | "ctrl+a" => self.cursor = 0,
            "end" | "ctrl+e" => self.cursor = self.chars.len(),
            "backspace" => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.chars.remove(self.cursor);
                }
            }
            "delete" => {
                if self.cursor < self.chars.len() {
                    self.chars.remove(self.cursor);
                }
            }
            // 删到行首。
            "ctrl+u" => {
                self.chars.drain(..self.cursor);
                self.cursor = 0;
            }
            // 删前一个词：先吃空白，再吃非空白。
            "ctrl+w" => {
                let mut start = self.cursor;
                while start > 0 && self.chars[start - 1].is_whitespace() {
                    start -= 1;
                }
                while start > 0 && !self.chars[start - 1].is_whitespace() {
                    start -= 1;
                }
                self.chars.drain(start..self.cursor);
                self.cursor = start;
            }
            _ => return false,
        }
        true
    }

    fn shown(&self) -> Vec<char> {
        if self.masked {
            vec!['•'; self.chars.len()]
        } else {
            self.chars.clone()
        }
    }

    /// 渲染成恰好 `width` 列的 spans。输入超出宽度时横向滚动，保证光标可见。
    pub fn spans(&self, width: usize, focused: bool, th: &Theme) -> Vec<Span<'static>> {
        let text_style = Style::default().fg(th.title.color());
        let cursor_style = Style::default()
            .fg(th.background.color())
            .bg(th.title.color())
            .add_modifier(Modifier::BOLD);
        let muted = Style::default().fg(th.muted.color());
        if width == 0 {
            return vec![];
        }
        if self.chars.is_empty() {
            let mut spans = Vec::new();
            let mut used = 0;
            if focused {
                spans.push(Span::styled(" ", cursor_style));
                used = 1;
            }
            let hint: String = self
                .placeholder
                .chars()
                .scan(0usize, |w, c| {
                    *w += c.width().unwrap_or(0);
                    (*w + used <= width).then_some(c)
                })
                .collect();
            used += crate::text::width(&hint);
            spans.push(Span::styled(hint, muted));
            if used < width {
                spans.push(Span::raw(" ".repeat(width - used)));
            }
            return spans;
        }

        let shown = self.shown();
        let col = |c: char| c.width().unwrap_or(0);
        // 起点：保证 [start, cursor] 的宽度 + 光标格 ≤ width。
        let mut start = 0;
        let mut before: usize = shown[..self.cursor].iter().map(|c| col(*c)).sum();
        while before + 1 > width && start < self.cursor {
            before -= col(shown[start]);
            start += 1;
        }
        let mut spans = Vec::new();
        let mut used = 0;
        let mut plain = String::new();
        for (i, &c) in shown.iter().enumerate().skip(start) {
            let w = col(c);
            if used + w > width {
                break;
            }
            if focused && i == self.cursor {
                if !plain.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut plain), text_style));
                }
                spans.push(Span::styled(c.to_string(), cursor_style));
            } else {
                plain.push(c);
            }
            used += w;
        }
        if !plain.is_empty() {
            spans.push(Span::styled(plain, text_style));
        }
        if focused && self.cursor == shown.len() && used < width {
            spans.push(Span::styled(" ", cursor_style));
            used += 1;
        }
        if used < width {
            spans.push(Span::raw(" ".repeat(width - used)));
        }
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{ctrl, key};
    use crate::theme::{DEFAULT_THEME, named_theme};
    use crossterm::event::KeyCode;

    fn typed(input: &mut TextInput, s: &str) {
        for c in s.chars() {
            input.handle_key(&key(KeyCode::Char(c)));
        }
    }

    fn rendered_width(spans: &[Span<'_>]) -> usize {
        spans.iter().map(|s| crate::text::width(&s.content)).sum()
    }

    #[test]
    fn typing_and_editing_in_the_middle() {
        let mut input = TextInput::new();
        typed(&mut input, "helo");
        input.handle_key(&key(KeyCode::Left));
        input.handle_key(&key(KeyCode::Char('l')));
        assert_eq!(input.value(), "hello");
        input.handle_key(&key(KeyCode::Backspace));
        assert_eq!(input.value(), "helo");
        input.handle_key(&key(KeyCode::Home));
        input.handle_key(&key(KeyCode::Delete));
        assert_eq!(input.value(), "elo");
    }

    #[test]
    fn backspace_and_delete_at_edges_are_noops() {
        let mut input = TextInput::with_value("ab");
        input.handle_key(&key(KeyCode::Home));
        input.handle_key(&key(KeyCode::Backspace));
        assert_eq!(input.value(), "ab");
        input.handle_key(&key(KeyCode::End));
        input.handle_key(&key(KeyCode::Delete));
        assert_eq!(input.value(), "ab");
    }

    #[test]
    fn cjk_cursor_moves_by_character() {
        let mut input = TextInput::new();
        typed(&mut input, "你好吗");
        input.handle_key(&key(KeyCode::Left));
        input.handle_key(&key(KeyCode::Backspace));
        assert_eq!(input.value(), "你吗");
        assert_eq!(input.cursor(), 1);
    }

    #[test]
    fn ctrl_u_and_ctrl_w_delete_text() {
        let mut input = TextInput::with_value("foo bar baz");
        input.handle_key(&ctrl('w'));
        assert_eq!(input.value(), "foo bar ");
        input.handle_key(&ctrl('w'));
        assert_eq!(input.value(), "foo ");
        input.handle_key(&ctrl('u'));
        assert_eq!(input.value(), "");
    }

    #[test]
    fn paste_drops_control_characters_and_newlines() {
        let mut input = TextInput::new();
        input.insert_str("a\nb\x1b[31mc\td");
        assert!(!input.value().contains('\n'));
        assert!(!input.value().contains('\x1b'));
        assert!(!input.value().contains('\t'));
    }

    #[test]
    fn modified_keys_are_not_inserted_as_text() {
        let mut input = TextInput::new();
        assert!(!input.handle_key(&ctrl('s')), "Ctrl+S 留给表单提交");
        assert!(input.is_empty());
    }

    #[test]
    fn masked_input_never_renders_the_secret() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let mut input = TextInput::masked();
        typed(&mut input, "hunter2");
        let text: String = input
            .spans(20, true, &th)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert!(!text.contains("hunter2"));
        assert!(text.contains("•••••••"));
        assert_eq!(input.value(), "hunter2", "遮罩只影响显示");
    }

    #[test]
    fn spans_always_fill_exactly_the_requested_width() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        for value in [
            "",
            "abc",
            "a much longer value than the box",
            "你好世界你好世界你好世界",
        ] {
            for width in [1usize, 5, 12] {
                let input = TextInput::with_value(value);
                for focused in [true, false] {
                    let spans = input.spans(width, focused, &th);
                    assert_eq!(
                        rendered_width(&spans),
                        width,
                        "value={value:?} width={width} focused={focused}"
                    );
                }
            }
        }
    }

    #[test]
    fn scrolling_keeps_the_cursor_visible() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let input = TextInput::with_value("0123456789abcdef"); // 光标在末尾
        let text: String = input
            .spans(6, true, &th)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert!(text.contains("def"), "末尾应可见: {text:?}");
        assert!(!text.contains("012"), "开头应已滚出: {text:?}");
    }

    #[test]
    fn placeholder_shows_only_when_empty() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let mut input = TextInput::new();
        input.placeholder = "Title".into();
        let text: String = input
            .spans(10, false, &th)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert!(text.contains("Title"));
        typed(&mut input, "x");
        let text: String = input
            .spans(10, false, &th)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert!(!text.contains("Title"));
    }
}
