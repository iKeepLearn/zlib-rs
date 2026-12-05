//! 交互式输入：登录时询问邮箱和密码。
//!
//! 为什么要有交互方式：`--password xxx` 会把密码留在 shell 历史和进程列表（`ps`）里。
//! 不带参数时在终端里询问，密码不回显；参数形式仍然保留，给脚本用。
//! 提示一律写到 **stderr**，stdout 保持干净（`zlib login | ...` 之类的用法不会混进提示文字）。
//! stdin 不是终端（管道/重定向）时按行读取，这样 `printf 'a@b.c\npw\n' | zlib login` 也能工作。

use std::io::{self, BufRead, IsTerminal, Write};

use anyhow::{bail, Result};

/// 解析邮箱输入：去掉首尾空白；空输入使用默认值（上次登录的邮箱），都没有就报错。
pub fn resolve_email(input: &str, default: Option<&str>) -> Result<String> {
    let typed = input.trim();
    if !typed.is_empty() {
        return Ok(typed.to_string());
    }
    match default.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => Ok(d.to_string()),
        None => bail!("email is required"),
    }
}

/// 密码**不做 trim**：空格可能就是密码的一部分。只去掉读行时带进来的换行符。
pub fn resolve_password(raw: &str) -> Result<String> {
    let password = raw.trim_end_matches(['\n', '\r']);
    if password.is_empty() {
        bail!("password is required");
    }
    Ok(password.to_string())
}

fn read_stdin_line() -> Result<Option<String>> {
    let mut line = String::new();
    // 0 字节 = EOF（stdin 被关闭）。
    Ok(if io::stdin().lock().read_line(&mut line)? == 0 {
        None
    } else {
        Some(line)
    })
}

/// 询问邮箱；有默认值时显示在方括号里，直接回车采用它。
pub fn ask_email(default: Option<&str>) -> Result<String> {
    let mut err = io::stderr();
    match default.filter(|d| !d.trim().is_empty()) {
        Some(d) => write!(err, "Email [{d}]: ")?,
        None => write!(err, "Email: ")?,
    }
    err.flush()?;
    let line = read_stdin_line()?;
    // 终端里用户的回车会被回显成换行；管道输入不会，补上一个，免得后面的输出黏在提示符后面。
    if !io::stdin().is_terminal() {
        writeln!(err)?;
    }
    match line {
        Some(line) => resolve_email(&line, default),
        None => bail!("email is required (stdin was closed)"),
    }
}

/// 询问密码：在终端里不回显；stdin 不是终端时按行读取。
pub fn ask_password() -> Result<String> {
    let mut err = io::stderr();
    write!(err, "Password: ")?;
    err.flush()?;
    let raw = if io::stdin().is_terminal() {
        let password = rpassword::read_password()?;
        // 不回显时用户按下的回车不会换行，补一个，免得后面的输出接在提示符后面。
        writeln!(err)?;
        password
    } else {
        let line = read_stdin_line()?;
        writeln!(err)?;
        match line {
            Some(line) => line,
            None => bail!("password is required (stdin was closed)"),
        }
    };
    resolve_password(&raw)
}

/// 把“是否同意”的输入解析成布尔值：只有明确的 `y` / `yes`（不区分大小写）才算同意，
/// 回车、其它任何输入都算不同意——涉及信任域名这类安全决定，默认必须是“否”。
pub fn parse_yes(input: &str) -> bool {
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// 询问一个 [y/N] 问题（提示写到 stderr）。stdin 被关闭（EOF）视为“否”。
pub fn confirm(question: &str) -> Result<bool> {
    let mut err = io::stderr();
    write!(err, "{question} [y/N] ")?;
    err.flush()?;
    let line = read_stdin_line()?;
    if !io::stdin().is_terminal() {
        writeln!(err)?;
    }
    Ok(line.is_some_and(|l| parse_yes(&l)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_email_wins_over_the_default_and_is_trimmed() {
        assert_eq!(
            resolve_email("  me@example.com \n", Some("old@example.com")).unwrap(),
            "me@example.com"
        );
    }

    #[test]
    fn empty_email_uses_the_default() {
        assert_eq!(
            resolve_email("\n", Some("old@example.com")).unwrap(),
            "old@example.com"
        );
        assert_eq!(
            resolve_email("   ", Some(" old@example.com ")).unwrap(),
            "old@example.com"
        );
    }

    #[test]
    fn empty_email_without_a_default_is_an_error() {
        assert!(resolve_email("\n", None).is_err());
        assert!(
            resolve_email("\n", Some("   ")).is_err(),
            "空白默认值等于没有默认值"
        );
    }

    #[test]
    fn password_keeps_inner_and_edge_spaces() {
        assert_eq!(
            resolve_password(" pa ss \n").unwrap(),
            " pa ss ",
            "空格可能是密码的一部分，不能 trim"
        );
    }

    #[test]
    fn password_strips_only_line_endings() {
        assert_eq!(resolve_password("secret\r\n").unwrap(), "secret");
        assert_eq!(resolve_password("secret\n").unwrap(), "secret");
        assert_eq!(resolve_password("secret").unwrap(), "secret");
    }

    #[test]
    fn only_an_explicit_yes_counts_as_consent() {
        for yes in ["y", "Y", "yes", "YES", " yes \n"] {
            assert!(parse_yes(yes), "{yes:?}");
        }
        for no in ["", "\n", "n", "no", "yep", "ok", "1", "true", "y es"] {
            assert!(!parse_yes(no), "{no:?} 不是明确的同意");
        }
    }

    #[test]
    fn empty_password_is_an_error() {
        assert!(resolve_password("\n").is_err());
        assert!(resolve_password("").is_err());
        assert!(resolve_password("\r\n").is_err());
    }
}
