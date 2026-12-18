//! Netscape cookie 文件导入：对应 Go 版本 `internal/cli/cookies.go`。
//!
//! 用途：账号无法用密码登录（例如只能通过浏览器登录的账号）时，用浏览器扩展导出
//! `cookies.txt`，再用 `zlib login --cookies cookies.txt` 导入登录态。
//!
//! 只保留**适用于目标域名根路径**的 Cookie：会话文件把认证 Cookie 存在目标域名的根上，
//! 带路径作用域的 Cookie（`/private`）故意忽略，而不是放宽它们的作用域。
//! 解析是纯函数（不碰磁盘、不碰全局状态），便于测试：信任哪些镜像、家目录在哪，都由调用方显式传入。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use url::Url;
use zlib_config::Session;
use zlib_domain::{TrustedMirrors, parse_allowed_domain};

use crate::context::AppContext;
use crate::errors::{AppError, Result};

/// Cookie 文件大小上限：正常导出只有几 KB，拒绝把一个巨大的文件整个读进内存。
const MAX_COOKIE_FILE_BYTES: u64 = 4 << 20;

fn invalid(message: impl Into<String>) -> AppError {
    AppError::InvalidInput(message.into())
}

/// 目标必须是一个 HTTP(S) origin：不带用户信息、查询串、片段，路径只能是空或 `/`。
fn parse_target(raw: &str) -> Result<Url> {
    let raw = raw.trim();
    let url = Url::parse(raw)
        .ok()
        .filter(|u| (u.scheme() == "http" || u.scheme() == "https") && u.host_str().is_some())
        .ok_or_else(|| invalid(format!("invalid cookie target domain {raw:?}")))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err(invalid(format!(
            "cookie target must be an HTTP origin, got {raw:?}"
        )));
    }
    Ok(url)
}

fn parse_bool(value: &str, what: &str, line: usize) -> Result<bool> {
    match value.to_ascii_uppercase().as_str() {
        "TRUE" => Ok(true),
        "FALSE" => Ok(false),
        _ => Err(invalid(format!(
            "invalid {what} flag at line {line}: expected TRUE or FALSE, got {value:?}"
        ))),
    }
}

/// Cookie 的 domain 字段是否适用于目标主机：完全相同，或带“包含子域”标志时是目标的父域。
fn domain_matches(target_host: &str, cookie_domain: &str, include_subdomains: bool) -> bool {
    let target = target_host.trim_end_matches('.').to_ascii_lowercase();
    let cookie = cookie_domain.trim().trim_matches('.').to_ascii_lowercase();
    target == cookie || (include_subdomains && target.ends_with(&format!(".{cookie}")))
}

/// 解析 Netscape/Mozilla cookie 导出，只返回适用于 `target` 的未过期 Cookie。
/// `now_unix` 是当前 Unix 时间（秒）；过期时间为 0 表示会话 Cookie，永不过期。
pub fn parse_netscape_cookies(
    text: &str,
    target: &str,
    now_unix: i64,
) -> Result<HashMap<String, String>> {
    let target = parse_target(target)?;
    let host = target.host_str().unwrap_or_default();
    let mut cookies = HashMap::new();
    let mut header_seen = false;

    for (index, raw_line) in text.lines().enumerate() {
        let line_number = index + 1;
        let mut line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#HttpOnly_") {
            // 浏览器导出时给 HttpOnly Cookie 加的前缀：不是注释，是数据行。
            line = rest;
        } else if line.starts_with('#') {
            if line.contains("HTTP Cookie File") {
                header_seen = true;
            }
            continue;
        }
        if !header_seen {
            return Err(invalid("cookie file is not in Netscape format"));
        }

        let fields: Vec<&str> = line.splitn(7, '\t').collect();
        if fields.len() != 7 {
            return Err(invalid(format!(
                "invalid Netscape cookie at line {line_number}"
            )));
        }
        let include_subdomains = parse_bool(fields[1], "subdomain", line_number)?;
        let secure = parse_bool(fields[3], "secure", line_number)?;
        let expires: i64 = fields[4].parse().map_err(|_| {
            invalid(format!(
                "invalid expiry at line {line_number}: {:?}",
                fields[4]
            ))
        })?;

        if !domain_matches(host, fields[0], include_subdomains) {
            continue;
        }
        if !fields[2].is_empty() && fields[2] != "/" {
            continue; // 带路径作用域的 Cookie 不导入
        }
        if secure && target.scheme() != "https" {
            continue;
        }
        if expires > 0 && expires <= now_unix {
            continue; // 已过期
        }
        if fields[5].is_empty() {
            continue;
        }
        cookies.insert(fields[5].to_string(), fields[6].to_string());
    }
    if !header_seen {
        return Err(invalid("cookie file is not in Netscape format"));
    }
    Ok(cookies)
}

/// 校验并构造要保存的会话（不写盘）：域名必须被信任，且必须带着两个认证 Cookie。
///
/// 一个文件可能匹配了域名却不含任何能认证的东西。在这里拒绝，比保存一个没用的会话、
/// 之后每条命令都报一个看不出原因的“session expired”要好得多。
///
/// `mirrors` 是用户当前信任的镜像（通常来自 `AppContext::trusted_mirrors`）：显式传入，不读任何全局表。
pub fn session_from_cookie_text(
    mirrors: &TrustedMirrors,
    text: &str,
    domain: &str,
    now_unix: i64,
) -> Result<Session> {
    let domain = parse_allowed_domain(domain, mirrors)
        .map_err(|e| AppError::Remote(zlib_domain::RemoteError::Domain(e)))?
        .into_inner();
    let cookies = parse_netscape_cookies(text, &domain, now_unix)?;
    if cookies.is_empty() {
        return Err(invalid(format!("no unexpired root cookies match {domain}")));
    }
    for name in ["remix_userid", "remix_userkey"] {
        if cookies.get(name).is_none_or(|v| v.trim().is_empty()) {
            return Err(invalid(format!(
                "cookie file has no {name} cookie for {domain}; export it while logged in"
            )));
        }
    }
    Ok(Session { cookies, domain })
}

/// 展开开头的 `~`（`~/x`、`~\x`、单独的 `~`），家目录由调用方给出。
/// 找不到家目录时原样返回——宁可让后面的"文件不存在"报错，也不要猜一个目录。
pub fn expand_tilde_with(home: Option<&Path>, raw: &str) -> PathBuf {
    if raw == "~" {
        return home
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(h) = home
    {
        return h.join(rest);
    }
    PathBuf::from(raw)
}

/// 同 [`expand_tilde_with`]，家目录取自 `dirs::home_dir()`。
///
/// **过渡期**：CLI 还在直接用它。新代码请用 `AppContext::expand_tilde`，家目录来自上下文。
pub fn expand_tilde(raw: &str) -> PathBuf {
    expand_tilde_with(dirs::home_dir().as_deref(), raw)
}

/// 从文件导入登录态并保存为会话，返回（域名，导入的 Cookie 数）。
/// 信任的镜像、家目录、会话的保存位置都取自 `ctx`。
pub fn import_cookie_file(ctx: &AppContext, file: &Path, domain: &str) -> Result<(String, usize)> {
    let path = ctx.expand_tilde(&file.to_string_lossy());
    let meta = std::fs::metadata(&path)
        .map_err(|e| invalid(format!("open cookie file {}: {e}", path.display())))?;
    if meta.len() > MAX_COOKIE_FILE_BYTES {
        return Err(invalid(format!(
            "cookie file is too large ({} bytes; limit {MAX_COOKIE_FILE_BYTES})",
            meta.len()
        )));
    }
    let bytes = std::fs::read(&path)
        .map_err(|e| invalid(format!("read cookie file {}: {e}", path.display())))?;
    let text = String::from_utf8_lossy(&bytes);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let session = session_from_cookie_text(&ctx.trusted_mirrors(), &text, domain, now)?;
    let (count, domain) = (session.cookies.len(), session.domain.clone());
    ctx.store().save_session(&session)?;
    Ok((domain, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;

    #[test]
    fn filters_cookies_for_the_target_domain() {
        let text = "# Netscape HTTP Cookie File\n\
.example.com\tTRUE\t/\tTRUE\t1800000000\tremix_userid\t123\n\
#HttpOnly_.example.com\tTRUE\t/\tTRUE\t0\tremix_userkey\tsecret\n\
.example.com\tTRUE\t/\tFALSE\t1600000000\texpired\told\n\
.other.example\tTRUE\t/\tFALSE\t1800000000\tother\tvalue\n\
.example.com\tTRUE\t/private\tFALSE\t1800000000\tprivate\tvalue\n";
        let cookies = parse_netscape_cookies(text, "https://sub.example.com", NOW).unwrap();
        assert_eq!(cookies.len(), 2, "{cookies:?}");
        assert_eq!(cookies["remix_userid"], "123");
        assert_eq!(
            cookies["remix_userkey"], "secret",
            "#HttpOnly_ 前缀的行是数据行，不是注释"
        );
    }

    #[test]
    fn secure_cookies_are_skipped_for_http_targets() {
        let text = "# Netscape HTTP Cookie File\n\
.example.com\tTRUE\t/\tTRUE\t0\tsecure_cookie\tsecret\n\
.example.com\tTRUE\t/\tFALSE\t0\tplain_cookie\tvalue\n";
        let cookies = parse_netscape_cookies(text, "http://example.com", NOW).unwrap();
        assert!(
            !cookies.contains_key("secure_cookie"),
            "Secure Cookie 不能导入到 HTTP 目标"
        );
        assert_eq!(cookies["plain_cookie"], "value");
    }

    #[test]
    fn a_file_without_the_netscape_header_is_rejected() {
        for text in [
            "not a Netscape cookie file\n",
            "",
            "# just a comment\n",
            ".a.com\tTRUE\t/\tFALSE\t0\tk\tv\n",
        ] {
            let err = parse_netscape_cookies(text, "https://example.com", NOW).unwrap_err();
            assert!(
                err.to_string().contains("not in Netscape format"),
                "{text:?} -> {err}"
            );
        }
    }

    #[test]
    fn malformed_lines_report_the_line_number() {
        let header = "# Netscape HTTP Cookie File\n";
        for (body, want) in [
            (".a.com\tTRUE\t/\tFALSE\t0\tonly-six-fields\n", "line 2"),
            (
                ".a.com\tMAYBE\t/\tFALSE\t0\tk\tv\n",
                "subdomain flag at line 2",
            ),
            (".a.com\tTRUE\t/\tNOPE\t0\tk\tv\n", "secure flag at line 2"),
            (".a.com\tTRUE\t/\tFALSE\tsoon\tk\tv\n", "expiry at line 2"),
        ] {
            let err = parse_netscape_cookies(&format!("{header}{body}"), "https://a.com", NOW)
                .unwrap_err();
            assert!(err.to_string().contains(want), "{body:?} -> {err}");
        }
    }

    #[test]
    fn crlf_line_endings_are_accepted() {
        let text = "# Netscape HTTP Cookie File\r\n.example.com\tTRUE\t/\tFALSE\t0\tk\tv\r\n";
        let cookies = parse_netscape_cookies(text, "https://example.com", NOW).unwrap();
        assert_eq!(
            cookies["k"], "v",
            "Windows 导出的文件行尾是 \\r\\n，值里不能带 \\r"
        );
    }

    #[test]
    fn session_cookies_with_zero_expiry_never_expire_and_past_ones_do() {
        let text = "# Netscape HTTP Cookie File\n\
.a.com\tTRUE\t/\tFALSE\t0\tsession\tyes\n\
.a.com\tTRUE\t/\tFALSE\t1700000000\tjust-expired\tno\n\
.a.com\tTRUE\t/\tFALSE\t1700000001\tstill-valid\tyes\n";
        let cookies = parse_netscape_cookies(text, "https://a.com", NOW).unwrap();
        assert!(cookies.contains_key("session") && cookies.contains_key("still-valid"));
        assert!(
            !cookies.contains_key("just-expired"),
            "到期时刻恰好等于现在也算过期"
        );
    }

    #[test]
    fn domain_matching_respects_the_subdomain_flag() {
        assert!(domain_matches("z-lib.gd", ".z-lib.gd", false));
        assert!(domain_matches("sub.z-lib.gd", ".z-lib.gd", true));
        assert!(
            !domain_matches("sub.z-lib.gd", ".z-lib.gd", false),
            "FALSE 表示只匹配该主机本身"
        );
        assert!(
            !domain_matches("evilz-lib.gd", "z-lib.gd", true),
            "后缀匹配必须在点边界上"
        );
        assert!(
            domain_matches("Z-LIB.GD.", ".z-lib.gd", false),
            "大小写与末尾点不敏感"
        );
    }

    #[test]
    fn target_must_be_a_plain_http_origin() {
        for bad in [
            "z-lib.gd",
            "ftp://z-lib.gd",
            "https://z-lib.gd/path",
            "https://z-lib.gd/?q=1",
            "https://u:p@z-lib.gd",
            "https://z-lib.gd/#x",
            "",
        ] {
            assert!(parse_target(bad).is_err(), "{bad:?} 应被拒绝");
        }
        assert!(
            parse_target("https://z-lib.gd").is_ok() && parse_target("https://z-lib.gd/").is_ok()
        );
    }

    #[test]
    fn a_valid_file_becomes_a_session_for_the_trusted_domain() {
        let text = "# Netscape HTTP Cookie File\n\
.z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userid\t123\n\
.z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userkey\tsecret\n";
        let session =
            session_from_cookie_text(&TrustedMirrors::new(), text, "https://z-lib.gd", NOW)
                .unwrap();
        assert_eq!(session.domain, "https://z-lib.gd");
        assert_eq!(session.cookies.len(), 2);
        assert_eq!(session.cookies["remix_userkey"], "secret");
    }

    #[test]
    fn a_file_without_auth_cookies_is_rejected_and_names_the_missing_one() {
        let only_language =
            "# Netscape HTTP Cookie File\n.z-lib.gd\tTRUE\t/\tTRUE\t0\tsiteLanguage\ten\n";
        let err = session_from_cookie_text(
            &TrustedMirrors::new(),
            only_language,
            "https://z-lib.gd",
            NOW,
        )
        .unwrap_err();
        assert!(err.to_string().contains("remix_userid"), "{err}");

        let no_key =
            "# Netscape HTTP Cookie File\n.z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userid\t123\n";
        let err = session_from_cookie_text(&TrustedMirrors::new(), no_key, "https://z-lib.gd", NOW)
            .unwrap_err();
        assert!(err.to_string().contains("remix_userkey"), "{err}");

        let blank_key = "# Netscape HTTP Cookie File\n.z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userid\t1\n.z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userkey\t  \n";
        assert!(
            session_from_cookie_text(&TrustedMirrors::new(), blank_key, "https://z-lib.gd", NOW)
                .is_err(),
            "全空白的值不算有认证 Cookie"
        );
    }

    #[test]
    fn a_file_for_another_domain_matches_nothing() {
        let text =
            "# Netscape HTTP Cookie File\n.other.example\tTRUE\t/\tTRUE\t0\tremix_userid\t1\n";
        let err = session_from_cookie_text(&TrustedMirrors::new(), text, "https://z-lib.gd", NOW)
            .unwrap_err();
        assert!(
            err.to_string().contains("no unexpired root cookies match"),
            "{err}"
        );
    }

    #[test]
    fn untrusted_domains_are_refused_before_any_cookie_is_read() {
        let text = "# Netscape HTTP Cookie File\n.evil.example\tTRUE\t/\tTRUE\t0\tremix_userid\t1\n.evil.example\tTRUE\t/\tTRUE\t0\tremix_userkey\tk\n";
        assert!(
            session_from_cookie_text(&TrustedMirrors::new(), text, "https://evil.example", NOW)
                .is_err(),
            "登录凭据只能交给被信任的域名"
        );
    }

    #[test]
    fn a_user_trusted_mirror_is_accepted_only_when_the_caller_passes_it_in() {
        // 失败模式：旧实现读进程全局表，漏掉 `install_user_mirrors` 就会拒绝一个已保存的镜像。
        // 现在信任关系完全由参数决定：同一份文件，传不传镜像，结果不同且可预测。
        let text = "# Netscape HTTP Cookie File\n.mirror.example\tTRUE\t/\tTRUE\t0\tremix_userid\t1\n.mirror.example\tTRUE\t/\tTRUE\t0\tremix_userkey\tk\n";
        assert!(
            session_from_cookie_text(&TrustedMirrors::new(), text, "https://mirror.example", NOW)
                .is_err()
        );
        let trusted = TrustedMirrors::from_origins(&["mirror.example".to_string()]).0;
        let session =
            session_from_cookie_text(&trusted, text, "https://mirror.example", NOW).unwrap();
        assert_eq!(session.domain, "https://mirror.example");
    }

    #[test]
    fn missing_and_oversized_files_give_clear_errors() {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(root.path());
        let err = import_cookie_file(
            &ctx,
            Path::new("/definitely/not/here.txt"),
            "https://z-lib.gd",
        )
        .unwrap_err();
        assert!(err.to_string().contains("open cookie file"), "{err}");
        let big = root.path().join("big.txt");
        std::fs::write(&big, vec![b'#'; (MAX_COOKIE_FILE_BYTES + 1) as usize]).unwrap();
        let err = import_cookie_file(&ctx, &big, "https://z-lib.gd").unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
    }

    #[test]
    fn importing_a_valid_file_saves_the_session_into_the_context_store_only() {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(root.path());
        let file = root.path().join("cookies.txt");
        std::fs::write(
            &file,
            "# Netscape HTTP Cookie File\n.z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userid\t123\n.z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userkey\tsecret\n",
        )
        .unwrap();

        let (domain, count) = import_cookie_file(&ctx, &file, "https://z-lib.gd").unwrap();
        assert_eq!((domain.as_str(), count), ("https://z-lib.gd", 2));
        assert_eq!(
            ctx.store().load_session().unwrap().cookies["remix_userkey"],
            "secret"
        );
    }

    #[test]
    fn tilde_expansion_uses_the_given_home() {
        let home = Path::new("/home/someone");
        assert_eq!(
            expand_tilde_with(Some(home), "~"),
            PathBuf::from("/home/someone")
        );
        assert_eq!(
            expand_tilde_with(Some(home), "~/cookies.txt"),
            PathBuf::from("/home/someone/cookies.txt")
        );
        // 没有家目录：原样返回，不去猜。
        assert_eq!(expand_tilde_with(None, "~/x"), PathBuf::from("~/x"));
        assert_eq!(expand_tilde_with(None, "~"), PathBuf::from("~"));
    }

    #[test]
    fn tilde_expansion_only_applies_to_a_leading_tilde_slash() {
        assert_eq!(expand_tilde("/abs/x"), PathBuf::from("/abs/x"));
        assert_eq!(expand_tilde("~other/x"), PathBuf::from("~other/x"));
        assert_eq!(expand_tilde("a/~/b"), PathBuf::from("a/~/b"));
    }
}
