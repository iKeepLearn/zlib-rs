//! ISBN 规范化。对应 Go 版本 `internal/metasource/isbn.go`。
//!
//! 与 `zlib-core::eapi` 里的 ISBN 校验逻辑的区别：这里的目的是把任意来源
//! （文件名、用户输入、各数据源返回的字段）的 ISBN 统一规范化成 ISBN-13，
//! 作为跨数据源匹配候选书籍的键；`zlib-core` 里的版本服务于清洗 EAPI 原始
//! 响应字段。两者刻意保持独立实现，没有相互依赖——它们的失败模式和调用
//! 场景不同，共享代码反而会把两个不同目的耦合在一起。

/// 把 `s` 规范化为合法的 ISBN-13，不是 ISBN 时返回 `None`。忽略连字符和
/// 空格，合法的 ISBN-10 会被转换成 ISBN-13，这样不管来源用哪种形式，
/// 同一本书总能得到同一个键。
pub fn normalize_isbn(s: &str) -> Option<String> {
    // 先处理显式的 "ISBN" 前缀（如 "ISBN: 978-..."），再按字符过滤。
    let trimmed = s.trim();
    if trimmed.len() > 4 {
        let upper = trimmed.to_uppercase();
        if let Some(stripped) = upper.strip_prefix("ISBN") {
            let rest = stripped.trim_start_matches([':', '-', ' ']);
            return normalize_isbn(rest);
        }
    }

    let mut digits = String::with_capacity(s.len());
    let chars: Vec<char> = trimmed.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '0'..='9' => digits.push(c),
            'x' | 'X' if i == chars.len() - 1 => digits.push('X'),
            '-' | ' ' => {}
            _ => return None,
        }
    }

    if all_same(&digits) {
        return None;
    }

    match digits.len() {
        10 => {
            if !valid_isbn10(&digits) {
                return None;
            }
            let core = format!("978{}", &digits[..9]);
            let check = isbn13_check(&core);
            Some(format!("{core}{check}"))
        }
        13 => {
            let last = digits.as_bytes()[12];
            if last == b'X' || isbn13_check(&digits[..12]) != last as char {
                return None;
            }
            Some(digits)
        }
        _ => None,
    }
}

fn all_same(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    bytes.iter().all(|&b| b == bytes[0])
}

fn valid_isbn10(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 10 {
        return false;
    }
    let mut sum = 0i32;
    for (i, item) in bytes.iter().enumerate().take(10) {
        let v = if item == &b'X' {
            if i != 9 {
                return false;
            }
            10
        } else if item.is_ascii_digit() {
            (item - b'0') as i32
        } else {
            return false;
        };
        sum += v * (10 - i as i32);
    }
    sum % 11 == 0
}

/// 计算前 12 位数字对应的 ISBN-13 校验位。
fn isbn13_check(first12: &str) -> char {
    let bytes = first12.as_bytes();
    let mut sum = 0i32;
    for (i, item) in bytes.iter().enumerate().take(12) {
        let mut d = (item - b'0') as i32;
        if i % 2 == 1 {
            d *= 3;
        }
        sum += d;
    }
    let check = (10 - sum % 10) % 10;
    (b'0' + check as u8) as char
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_isbn13() {
        assert_eq!(
            normalize_isbn("978-0-13-468599-1"),
            Some("9780134685991".to_string())
        );
    }

    #[test]
    fn converts_valid_isbn10_to_isbn13() {
        assert_eq!(
            normalize_isbn("0134685997"),
            Some("9780134685991".to_string())
        );
    }

    #[test]
    fn strips_isbn_prefix() {
        assert_eq!(
            normalize_isbn("ISBN: 978-0-13-468599-1"),
            Some("9780134685991".to_string())
        );
    }

    #[test]
    fn rejects_invalid_checksum() {
        assert_eq!(normalize_isbn("9780134685992"), None);
    }

    #[test]
    fn rejects_non_isbn_text() {
        assert_eq!(normalize_isbn("not an isbn"), None);
    }

    #[test]
    fn rejects_all_same_digit() {
        assert_eq!(normalize_isbn("0000000000"), None);
    }

    #[test]
    fn isbn10_with_x_check_digit() {
        // 0-306-40615-2 是常见的示例 ISBN-10，但我们验证一个真实的以 X 结尾的例子：
        // 0-9752298-0-X 是一个合法的 ISBN-10（校验位为 X）。
        assert!(valid_isbn10("097522980X"));
    }
}
