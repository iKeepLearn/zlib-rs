//! 连接错误的统一描述：对应 Go 版本的 `neterr.go`。
//!
//! 所有页面用同一套话术和同一组恢复按键（`r` 重试、`d` 换域名、`esc` 返回）。
//! 原始传输错误（请求 URL、`error sending request for url ...`）永远不上屏，
//! 只以一行淡色的 `Details:` 给出去掉 URL 的传输层原因。
//!
//! # 只认语义，不认传输层
//!
//! 这里直接匹配 `zlib-domain` 的 [`RemoteError`]：连接失败的**原因**是
//! [`UnreachableKind`] 的一个值，由适配器（`zlib-eapi`）在构造错误的那一刻判定。
//! 以前这个文件要把错误链拼成小写文本、再按 `"handshake"` / `"dns"` 这类关键字去猜，
//! 还得认识 `reqwest::Error`；现在不需要了，关键字分类和它的测试都搬到了适配器里
//! （`zlib-eapi` 的 `classify_unreachable`）。

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use zlib_app::AppError;
use zlib_domain::{RemoteError, UnreachableKind};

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

/// 适配器在拿不到主机名时填的占位文本（`ClientError::network_from`）。上屏时当作"未知"。
const UNKNOWN_HOST: &str = "unknown host";

fn remote_error(err: &AppError) -> Option<&RemoteError> {
    match err {
        AppError::Remote(r) => Some(r),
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

/// 连接失败的每一种原因对应的一句话。穷尽 `match`（没有 `_`）：
/// `UnreachableKind` 新增变体时这里会编译失败，而不是悄悄落到"连接被拒绝"。
fn unreachable_reason(kind: UnreachableKind) -> &'static str {
    match kind {
        UnreachableKind::HandshakeTimeout => {
            "The secure connection (TLS handshake) did not finish in time."
        }
        UnreachableKind::Timeout => "The server took too long to answer.",
        UnreachableKind::Dns => "The domain name could not be resolved.",
        UnreachableKind::Other => "The connection was refused or dropped.",
    }
}

/// 是不是连接问题（超时、TLS 握手超时、拒绝/断开、DNS 失败、DiamWall 拦截、重定向循环、下载停滞）。
/// 会话过期、取消、服务端业务应答都不是连接问题，返回 `None`。
///
/// 哪些算连接问题，和 [`RemoteError::is_connection_problem`] 的定义一致；这里多做的是
/// 为每一种给出面向用户的话术。
pub fn describe(err: &AppError) -> Option<NetFailure> {
    let re = remote_error(err)?;
    let (host, reason, detail) = match re {
        RemoteError::BotProtection { url, .. } => (
            host_of_url(url),
            "The domain is behind bot protection (DiamWall) and blocked the request.".to_string(),
            // 这一类没有更内层的原因：整句错误文本就是细节（里面的 URL 在下面统一去掉）。
            re.to_string(),
        ),
        RemoteError::RedirectLoop => (
            String::new(),
            "The server kept redirecting the request and never answered.".to_string(),
            re.to_string(),
        ),
        RemoteError::DownloadStalled(_) => (
            String::new(),
            "The server stopped sending data.".to_string(),
            re.to_string(),
        ),
        RemoteError::Unreachable {
            host, kind, detail, ..
        } => {
            let host = if host == UNKNOWN_HOST {
                String::new()
            } else {
                host.clone()
            };
            (host, unreachable_reason(*kind).to_string(), detail.clone())
        }
        _ => return None,
    };
    Some(NetFailure {
        host,
        reason,
        // 适配器给的 `detail` 是错误链最内层的原因，最适合给用户看；URL 一律隐藏。
        detail: text::redact_urls(&detail),
    })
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

    fn app(err: RemoteError) -> AppError {
        AppError::Remote(err)
    }

    /// 一个连不上的错误；`host`、`detail` 由调用方给，`message` 模拟 reqwest 带 URL 的原始文本。
    fn unreachable(host: &str, kind: UnreachableKind, detail: &str) -> AppError {
        app(RemoteError::Unreachable {
            host: host.into(),
            kind,
            message: "error sending request for url (https://z-lib.gd/eapi/x?sig=secret)".into(),
            detail: detail.into(),
        })
    }

    #[test]
    fn bot_protection_names_the_host_without_the_url() {
        let f = describe(&app(RemoteError::BotProtection {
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
            RemoteError::SessionExpired,
            RemoteError::NotLoggedIn,
            RemoteError::LoginFailed("bad".into()),
            RemoteError::EapiRejected("nope".into()),
            RemoteError::Domain(zlib_domain::DomainError::DomainNotAllowed("x".into())),
        ] {
            assert!(describe(&app(e)).is_none());
        }
    }

    #[test]
    fn redirect_loop_and_stall_are_connection_problems() {
        assert!(is_network(&app(RemoteError::RedirectLoop)));
        assert!(is_network(&app(RemoteError::DownloadStalled(
            std::time::Duration::from_secs(120)
        ))));
    }

    #[test]
    fn title_falls_back_when_host_is_unknown() {
        let f = describe(&app(RemoteError::RedirectLoop)).unwrap();
        assert_eq!(f.title(), "Can't reach the server");
    }

    #[test]
    fn domain_key_is_offered_only_for_connection_errors_inside_the_shell() {
        let th = named_theme(DEFAULT_THEME).unwrap();
        let net = app(RemoteError::RedirectLoop);
        let view = load_error(&net, 60, true, "x", &th);
        assert!(view.bindings.contains(&("d", "domain")));
        let view = load_error(&net, 60, false, "x", &th);
        assert!(!view.bindings.iter().any(|(k, _)| *k == "d"));

        let session = app(RemoteError::SessionExpired);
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
        let err = app(RemoteError::DownloadFailed(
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
    fn every_unreachable_kind_gets_its_own_reason() {
        // 失败模式：有人给 `UnreachableKind` 加了变体，或者把两个原因的话术写成一样，
        // 用户就看不出是超时、握手失败还是域名解析不了。
        let table = [
            (UnreachableKind::Timeout, "took too long"),
            (UnreachableKind::HandshakeTimeout, "TLS handshake"),
            (UnreachableKind::Dns, "could not be resolved"),
            (UnreachableKind::Other, "refused or dropped"),
        ];
        for (kind, expected) in table {
            let f = describe(&unreachable("z-lib.gd", kind, "x")).unwrap();
            assert!(f.reason.contains(expected), "{kind:?}: {}", f.reason);
            assert_eq!(f.host, "z-lib.gd");
        }
    }

    #[test]
    fn the_kind_decides_the_reason_not_the_host_name() {
        // 以前拿整串文本去匹配关键字，一个叫 `dns.example` 的主机会被误判成 DNS 失败。
        // 现在原因来自适配器判定好的 `kind`，主机名里写什么都不影响。
        let f = describe(&unreachable(
            "dns.example",
            UnreachableKind::Other,
            "connection refused",
        ))
        .unwrap();
        assert!(f.reason.contains("refused or dropped"), "{}", f.reason);
    }

    #[test]
    fn an_unknown_host_is_shown_as_the_generic_title() {
        let f = describe(&unreachable("unknown host", UnreachableKind::Timeout, "x")).unwrap();
        assert_eq!(f.host, "");
        assert_eq!(f.title(), "Can't reach the server");
    }

    #[test]
    fn the_details_line_comes_from_the_inner_cause_and_hides_urls() {
        let f = describe(&unreachable(
            "z-lib.gd",
            UnreachableKind::Other,
            "tcp connect error to https://z-lib.gd/x?sig=secret: Connection refused",
        ))
        .unwrap();
        assert!(f.detail.contains("Connection refused"), "{}", f.detail);
        assert!(!f.detail.contains("secret"), "{}", f.detail);
        // 外层的 `message`（带请求 URL）不会出现在任何字段里。
        assert!(!format!("{f:?}").contains("error sending request"), "{f:?}");
    }

    #[test]
    fn errors_that_are_not_remote_failures_are_not_connection_problems() {
        // 配置文件损坏等错误和换域名无关。
        let err = AppError::InvalidInput("bad".into());
        assert!(describe(&err).is_none());
    }

    #[test]
    fn the_tui_agrees_with_the_domain_layer_on_what_a_connection_problem_is() {
        // 失败模式：领域层新增一种"连接问题"，TUI 的 `describe` 没跟上，
        // 页面就不再提供 `d` 键。两边对每个变体的判断必须一致。
        let all = [
            RemoteError::NotLoggedIn,
            RemoteError::SessionExpired,
            RemoteError::LoginFailed("x".into()),
            RemoteError::ChallengeFailed,
            RemoteError::MirrorUnverified,
            RemoteError::EapiRejected("x".into()),
            RemoteError::DownloadFailed("x".into()),
            RemoteError::Io("x".into()),
            RemoteError::Json("x".into()),
            RemoteError::HttpStatus {
                status: 500,
                url: String::new(),
            },
            RemoteError::Domain(zlib_domain::DomainError::EmptyQuery),
            RemoteError::RedirectLoop,
            RemoteError::DownloadStalled(std::time::Duration::from_secs(1)),
            RemoteError::BotProtection {
                status_code: 513,
                url: String::new(),
            },
            RemoteError::Unreachable {
                host: "h".into(),
                kind: UnreachableKind::Dns,
                message: "m".into(),
                detail: "d".into(),
            },
        ];
        for e in all {
            let expected = e.is_connection_problem();
            let text = format!("{e:?}");
            assert_eq!(is_network(&app(e)), expected, "{text}");
        }
    }

    #[test]
    fn host_extraction_handles_paths_and_queries() {
        assert_eq!(host_of_url("https://a.b/c?d=e"), "a.b");
        assert_eq!(host_of_url("a.b/c"), "a.b");
    }
}
