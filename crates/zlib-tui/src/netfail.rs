//! 连接错误的统一描述：对应 Go 版本的 `neterr.go`。
//!
//! 所有页面用同一套话术和同一组恢复按键（`r` 重试、`d` 换域名、`esc` 返回）。
//! 原始传输错误（请求 URL、`error sending request for url ...`）永远不上屏，
//! 只以一行淡色的 `Details:` 给出去掉 URL 的传输层原因。

use std::error::Error as _;

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use zlib_app::AppError;
use zlib_eapi::ClientError;

use crate::text;
use crate::theme::Theme;
use crate::widgets::fg;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetFailure {
    /// 失败的主机；未知时为空。
    pub host: String,
    /// 一句话说明发生了什么。
    pub reason: String,
    /// 去掉 URL 的传输层原因。
    pub detail: String,
}

impl NetFailure {
    pub fn title(&self) -> String {
        if self.host.is_empty() {
            "Can't reach the server".to_string()
        } else {
            format!("Can't reach {}", self.host)
        }
    }
}

fn client_error(err: &AppError) -> Option<&ClientError> {
    match err {
        AppError::Client(c) => Some(c),
        AppError::Config(_) => None,
        _ => None,
    }
}

fn host_of_url(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_string()
}

/// 整条 source 链拼成小写文本，用来按关键字归类（reqwest 把根因藏在 source 里）。
fn chain_text(err: &ClientError) -> String {
    let mut parts = vec![err.to_string()];
    let mut source = err.source();
    while let Some(s) = source {
        parts.push(s.to_string());
        source = s.source();
    }
    parts.join(": ").to_lowercase()
}

/// 是不是连接问题（超时、TLS 握手超时、拒绝/断开、DNS 失败、DiamWall 拦截、重定向循环、下载停滞）。
/// 会话过期、取消、服务端业务应答都不是连接问题，返回 `None`。
pub fn describe(err: &AppError) -> Option<NetFailure> {
    let ce = client_error(err)?;
    let (host, reason) = match ce {
        ClientError::BotProtection { url, .. } => (
            host_of_url(url),
            "The domain is behind bot protection (DiamWall) and blocked the request.".to_string(),
        ),
        ClientError::RedirectLoop => (
            String::new(),
            "The server kept redirecting the request and never answered.".to_string(),
        ),
        ClientError::DownloadStalled(_) => (
            String::new(),
            "The server stopped sending data.".to_string(),
        ),
        ClientError::Network { host, source } => {
            let text = chain_text(ce);
            let reason = if text.contains("handshake")
                && (text.contains("timeout") || text.contains("timed out"))
            {
                "The secure connection (TLS handshake) did not finish in time."
            } else if source.is_timeout()
                || text.contains("timed out")
                || text.contains("timeout")
                || text.contains("deadline")
            {
                "The server took too long to answer."
            } else if text.contains("dns")
                || text.contains("no such host")
                || text.contains("failed to lookup")
                || text.contains("name or service not known")
                || text.contains("nodename nor servname")
            {
                "The domain name could not be resolved."
            } else {
                "The connection was refused or dropped."
            };
            let host = if host == "unknown host" {
                String::new()
            } else {
                host.clone()
            };
            (host, reason.to_string())
        }
        _ => return None,
    };
    Some(NetFailure {
        host,
        reason,
        detail: detail_of(ce),
    })
}

/// 传输层原因：取 source 链（最内层的描述最有用），URL 全部隐藏。
fn detail_of(err: &ClientError) -> String {
    let mut causes = Vec::new();
    let mut source = err.source();
    while let Some(s) = source {
        causes.push(s.to_string());
        source = s.source();
    }
    let raw = causes.last().cloned().unwrap_or_else(|| err.to_string());
    text::redact_urls(&raw)
}

/// 页面在请求失败时怎么展示：正文行、副标题、可用的按键。
pub struct LoadError {
    pub lines: Vec<Line<'static>>,
    pub subtitle: String,
    pub bindings: Vec<(&'static str, &'static str)>,
}

/// `can_switch`：外壳能否打开域名页（TUI 里为真）。`resume` 是失败的命令名，用于提示文案。
pub fn load_error(
    err: &AppError,
    width: usize,
    can_switch: bool,
    fallback_subtitle: &str,
    th: &Theme,
) -> LoadError {
    let err_style = fg(th.error);
    let plain = Style::default().fg(th.title.color());
    let muted = fg(th.muted);
    match describe(err) {
        None => {
            let message = text::redact_urls(&text::clean(&err.to_string()));
            LoadError {
                lines: indented(&format!("✗ {message}"), width, err_style),
                subtitle: fallback_subtitle.to_string(),
                bindings: vec![("r", "retry"), ("esc", "back")],
            }
        }
        Some(f) => {
            let next = if can_switch {
                "Press d to choose another domain, or r to retry."
            } else {
                "Press r to retry, or use /config domain to pick another domain."
            };
            let mut lines = indented(&format!("✗ {}", f.title()), width, err_style);
            lines.push(Line::raw(""));
            lines.extend(indented(
                &format!(
                    "{} This domain may be blocked or down; another one usually works.",
                    f.reason
                ),
                width,
                plain,
            ));
            lines.push(Line::raw(""));
            lines.extend(indented(next, width, plain));
            if !f.detail.is_empty() {
                lines.push(Line::raw(""));
                lines.extend(indented(&format!("Details: {}", f.detail), width, muted));
            }
            let mut bindings = vec![("r", "retry")];
            if can_switch {
                bindings.insert(0, ("d", "domain"));
            }
            bindings.push(("esc", "back"));
            LoadError {
                lines,
                subtitle: fallback_subtitle.to_string(),
                bindings,
            }
        }
    }
}

/// 换行后每行缩进两格。
fn indented(text_in: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let inner = width.saturating_sub(2).max(1);
    text::wrap(text_in, inner)
        .into_iter()
        .map(|l| Line::from(Span::styled(format!("  {l}"), style)))
        .collect()
}

/// 是否是连接问题（页面据此决定要不要响应 `d`）。
pub fn is_network(err: &AppError) -> bool {
    describe(err).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DEFAULT_THEME, named_theme};

    fn app(err: ClientError) -> AppError {
        AppError::Client(err)
    }

    #[test]
    fn bot_protection_names_the_host_without_the_url() {
        let f = describe(&app(ClientError::BotProtection {
            status_code: 513,
            url: "https://z-lib.gd/eapi/x?sig=secret".into(),
        }))
        .unwrap();
        assert_eq!(f.host, "z-lib.gd");
        assert!(f.reason.contains("DiamWall"));
        assert!(!format!("{f:?}").contains("secret"));
    }

    #[test]
    fn session_and_domain_errors_are_not_connection_problems() {
        for e in [
            ClientError::SessionExpired,
            ClientError::NotLoggedIn,
            ClientError::LoginFailed("bad".into()),
            ClientError::EapiRejected("nope".into()),
            ClientError::Domain(zlib_eapi::DomainError::DomainNotAllowed("x".into())),
        ] {
            assert!(describe(&app(e)).is_none());
        }
    }

    #[test]
    fn redirect_loop_and_stall_are_connection_problems() {
        assert!(is_network(&app(ClientError::RedirectLoop)));
        assert!(is_network(&app(ClientError::DownloadStalled(
            std::time::Duration::from_secs(120)
        ))));
    }

    #[test]
    fn title_falls_back_when_host_is_unknown() {
        let f = describe(&app(ClientError::RedirectLoop)).unwrap();
        assert_eq!(f.title(), "Can't reach the server");
    }

    #[test]
    fn domain_key_is_offered_only_for_connection_errors_inside_the_shell() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let net = app(ClientError::RedirectLoop);
        let view = load_error(&net, 60, true, "x", &th);
        assert!(view.bindings.contains(&("d", "domain")));
        let view = load_error(&net, 60, false, "x", &th);
        assert!(!view.bindings.iter().any(|(k, _)| *k == "d"));

        let session = app(ClientError::SessionExpired);
        let view = load_error(&session, 60, true, "Could not load", &th);
        assert!(
            !view.bindings.iter().any(|(k, _)| *k == "d"),
            "会话过期没有 d 键"
        );
        assert_eq!(view.subtitle, "Could not load");
    }

    #[test]
    fn non_network_error_text_never_shows_urls() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let err = app(ClientError::DownloadFailed(
            "GET https://cdn.example/f?sig=abc failed".into(),
        ));
        let view = load_error(&err, 80, true, "x", &th);
        let text: String = view
            .lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect();
        assert!(!text.contains("cdn.example"), "{text}");
        assert!(text.contains("[URL hidden]"));
    }

    #[test]
    fn host_extraction_handles_paths_and_queries() {
        assert_eq!(host_of_url("https://a.b/c?d=e"), "a.b");
        assert_eq!(host_of_url("a.b/c"), "a.b");
    }
}
