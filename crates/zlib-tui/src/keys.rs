//! 按键归一化：把 crossterm 的 `KeyEvent` 转成 `"ctrl+c"`、`"pgdown"`、`"enter"` 这样的
//! 短字符串，页面里就能像 Go 版本的 `msg.String()` 一样用一个 `match` 分发。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// 归一化后的按键名。字符键返回字符本身（空格返回 `"space"`）；
/// Ctrl/Alt 组合加前缀；Shift+Tab 返回 `"shift+tab"`。
pub fn name(key: &KeyEvent) -> String {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let base = match key.code {
        KeyCode::Char(' ') => "space".to_string(),
        KeyCode::Char(c) => {
            if ctrl {
                c.to_ascii_lowercase().to_string()
            } else {
                c.to_string()
            }
        }
        KeyCode::Enter => "enter".into(),
        KeyCode::Esc => "esc".into(),
        KeyCode::Tab => "tab".into(),
        KeyCode::BackTab => return "shift+tab".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Delete => "delete".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::PageUp => "pgup".into(),
        KeyCode::PageDown => "pgdown".into(),
        KeyCode::F(n) => format!("f{n}"),
        _ => return String::new(),
    };
    match (ctrl, alt) {
        (true, true) => format!("ctrl+alt+{base}"),
        (true, false) => format!("ctrl+{base}"),
        (false, true) => format!("alt+{base}"),
        (false, false) => base,
    }
}

/// 一个没有 Ctrl/Alt 的可打印字符键（输入框据此判断是否插入）。
pub fn printable(key: &KeyEvent) -> Option<char> {
    match key.code {
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
                && !c.is_control() =>
        {
            Some(c)
        }
        _ => None,
    }
}

#[cfg(test)]
pub fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[cfg(test)]
pub fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_bubbletea_convention() {
        assert_eq!(name(&key(KeyCode::Enter)), "enter");
        assert_eq!(name(&key(KeyCode::PageDown)), "pgdown");
        assert_eq!(name(&key(KeyCode::Char(' '))), "space");
        assert_eq!(name(&key(KeyCode::Char('q'))), "q");
        assert_eq!(name(&key(KeyCode::Char('Q'))), "Q");
        assert_eq!(name(&key(KeyCode::BackTab)), "shift+tab");
        assert_eq!(name(&ctrl('c')), "ctrl+c");
        assert_eq!(name(&ctrl('K')), "ctrl+k");
        assert_eq!(
            name(&KeyEvent::new(KeyCode::Left, KeyModifiers::ALT)),
            "alt+left"
        );
    }

    #[test]
    fn printable_excludes_control_and_alt_chords() {
        assert_eq!(printable(&key(KeyCode::Char('a'))), Some('a'));
        assert_eq!(printable(&key(KeyCode::Char('你'))), Some('你'));
        assert_eq!(printable(&ctrl('a')), None);
        assert_eq!(
            printable(&KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT)),
            None
        );
        assert_eq!(printable(&key(KeyCode::Enter)), None);
    }
}
