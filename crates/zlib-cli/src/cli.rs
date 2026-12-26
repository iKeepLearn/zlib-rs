//! CLI 命令定义（clap derive）。对应 Go 版本的 Cobra 命令树。
//!
//! 设计原则：这个文件里的每个命令处理函数只做三件事——解析参数、调用
//! `zlib-app` 里的用例、把结果渲染成文本（渲染在 `output.rs`）。不出现业务编排逻辑
//! （那些在 `zlib-app`），也不直接碰 `zlib-config`/`zlib-eapi` 的细节实现。
//!
//! 交互式界面（搜索表单、书单浏览）在 `zlib-tui`（`zlib tui`）；这里的命令都是一次性的、可脚本化的，
//! 带 `--json` 的命令输出与 Go 版本相同的 JSON 结构。`meta`/`weread` 两个命令是本地
//! 电子书元数据查询/应用，以及微信读书登录与导入——它们没有 `--json` 输出，保持原样的
//! 人类可读文本。

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use zlib_app::{AppContext, DeliveryTargets, UpdateOutcome};
use zlib_domain::DomainCheck;

use crate::ebookmeta;
use crate::filters::SearchFilters;
use crate::output;
use crate::prompt;
use crate::spinner::with_spinner;
use crate::weread;

#[derive(Parser)]
#[command(name = "zlib", version = env!("CARGO_PKG_VERSION"), about = "Search, download, and send Z-Library books to Kindle or WeRead; look up and edit e-book metadata. For the interactive interface run `zlib tui`.")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Log in to Z-Library and save the session.
    ///
    /// Without --email/--password you are asked for them (the password is not echoed).
    /// Prefer that over --password, which stays in your shell history and the process list.
    /// Use --cookies to import a Netscape cookie file exported from a logged-in browser.
    Login {
        /// Account email (asked interactively when omitted).
        #[arg(long)]
        email: Option<String>,
        /// Account password (asked interactively, without echo, when omitted).
        #[arg(long)]
        password: Option<String>,
        /// Z-Library domain to use (a built-in domain or a mirror you trust).
        #[arg(long)]
        domain: Option<String>,
        /// Import a Netscape cookie file instead of logging in with a password.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["email", "password"])]
        cookies: Option<PathBuf>,
    },
    /// Clear the saved session.
    Logout,
    /// Search for books.
    ///
    /// Several words are joined into one query: zlib search the three body problem.
    Search {
        #[arg(required = true, num_args = 1.., value_name = "QUERY")]
        query: Vec<String>,
        /// Page number.
        #[arg(short = 'p', long, default_value_t = 1)]
        page: u32,
        /// Results per page.
        #[arg(short = 'n', long, visible_alias = "limit", default_value_t = 50)]
        count: u32,
        #[command(flatten)]
        filters: SearchFilters,
        /// Show full titles instead of truncating them.
        #[arg(long)]
        full_title: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Download a book by its id:hash ID.
    ///
    /// The destination is --dir, else the saved download directory (zlib config download-dir,
    /// or ZLIB_DOWNLOAD_DIR), else the current directory.
    Download {
        book_id: String,
        /// Directory to save into.
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        send_to_kindle: bool,
        #[arg(long)]
        send_to_weread: bool,
    },
    /// Show the account's recommended books.
    Recommended {
        #[arg(long)]
        full_title: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show the most popular books.
    #[command(visible_alias = "most-popular")]
    Popular {
        #[arg(long)]
        full_title: bool,
        #[arg(long)]
        json: bool,
    },
    /// List the account's saved (favorited) books.
    #[command(visible_alias = "favorites")]
    Saved {
        #[arg(short = 'p', long, default_value_t = 1)]
        page: u32,
        #[arg(long)]
        full_title: bool,
        #[arg(long)]
        json: bool,
    },
    /// List the account's download history.
    History {
        #[arg(short = 'p', long, default_value_t = 1)]
        page: u32,
        #[arg(long)]
        full_title: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show the account profile and today's download quota.
    Profile {
        #[arg(long)]
        json: bool,
    },
    /// Check which Z-Library domains work from this network.
    Doctor {
        /// Print the available domains as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Update zlib to the latest GitHub release.
    ///
    /// Downloads the archive for the current platform, verifies it against the
    /// release's SHA256SUMS.txt and replaces the running executable in place.
    Update {
        /// Only check whether a newer release exists; do not install it.
        #[arg(long)]
        check: bool,
    },
    /// Manage the mirror domains you trust.
    Mirrors {
        #[command(subcommand)]
        action: MirrorsAction,
    },
    /// Show or change settings (domain, download directory).
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    /// Remove a remote download-history entry (local files are untouched).
    DeleteHistory {
        /// A numeric book ID, or an id:hash reference (the hash is ignored).
        book_id: String,
    },
    /// Show, or look up and apply, a local e-book file's metadata.
    Meta {
        /// Path to a local EPUB file.
        file: PathBuf,
        /// Look the book up in public catalogues instead of just printing
        /// the file's current metadata.
        #[arg(long)]
        fetch: bool,
        /// With --fetch, search for this title instead of the file's own.
        #[arg(long)]
        title: Option<String>,
        /// With --fetch, search for these authors (separated by "&")
        /// instead of the file's own.
        #[arg(long)]
        authors: Option<String>,
        /// With --fetch, search by this ISBN instead of the file's own.
        #[arg(long)]
        isbn: Option<String>,
        /// Apply the Nth candidate from a previous --fetch (1-based) and
        /// write every field it proposes that the file does not already
        /// have, skipping anything a low-confidence match should not
        /// auto-fill (see the "check edition" / "may be another book"
        /// notes --fetch prints).
        #[arg(long)]
        apply: Option<usize>,
    },
    /// Import books into WeRead (微信读书).
    Weread {
        #[command(subcommand)]
        command: WereadCommand,
    },
}

#[derive(Subcommand)]
pub enum WereadCommand {
    /// Log in to WeRead by scanning a QR code with WeChat.
    Login,
    /// Delete the saved WeRead login.
    Logout,
    /// Import a local EPUB, PDF, MOBI, AZW3 or TXT file into the WeRead shelf.
    Import {
        /// Path to the local file to import.
        file: PathBuf,
    },
    /// Show the WeRead account that is logged in.
    Whoami,
}

#[derive(Subcommand)]
pub enum MirrorsAction {
    /// List the mirrors you trust.
    List,
    /// Trust a new mirror after checking that it answers like Z-Library.
    ///
    /// Trusting a mirror means your login cookies are sent to it.
    Add {
        url: String,
        /// Skip the confirmation question (for scripts).
        #[arg(long)]
        yes: bool,
    },
    /// Stop trusting a mirror.
    Remove { url: String },
}

#[derive(Subcommand)]
pub enum ConfigAction {
    /// Show the current settings.
    Show,
    /// Show or set the default download directory.
    DownloadDir { path: Option<PathBuf> },
    /// Show or set the Z-Library domain used for login and requests.
    Domain {
        url: Option<String>,
        /// Set the domain even if it does not answer right now.
        #[arg(long)]
        force: bool,
    },
}

/// 下载目录的优先级：命令行 `--dir` > 已保存的默认目录（环境变量或 config.json）> 当前目录。
/// 之前命令行只认 `--dir`，TUI 里设置的默认目录对它无效，两个前端行为不一致。
pub fn pick_download_dir(flag: Option<PathBuf>, saved: Option<PathBuf>) -> PathBuf {
    flag.or(saved).unwrap_or_else(|| PathBuf::from("."))
}

/// 没有任何可用域名时的报错：附上每个域名失败的原因，用户才知道是网络问题还是被拦截。
fn no_domain_error(checks: &[DomainCheck]) -> anyhow::Error {
    let mut message = String::from("no working domain found");
    for check in checks {
        message.push_str(&format!(
            "\n  {}  {}",
            check.domain,
            output::check_reason(check)
        ));
    }
    message.push_str("\nCheck your network, or set ZLIB_PROXY if you need a proxy.");
    anyhow::anyhow!(message)
}

fn print_list_footer(page: u32, total_pages: u32) {
    if total_pages > 1 {
        println!("\nPage {page} of {total_pages}");
    }
}

pub async fn run(ctx: &AppContext, cli: Cli) -> Result<()> {
    run_command(ctx, cli.command).await
}

/// 执行一个命令。启动器 `zlib` 把本 crate 的 [`Command`] 和 `tui` / `mcp` 放进同一棵命令树，
/// 解析在启动器里完成，所以这里直接收解析好的命令，而不是整个 [`Cli`]。
///
/// `ctx` 是启动器构造的应用上下文：配置目录、环境快照、家目录都从它来，
/// 这个 crate 里没有任何全局的"默认上下文"：需要什么，就在签名里写出来。
pub async fn run_command(ctx: &AppContext, command: Command) -> Result<()> {
    match command {
        Command::Login {
            email,
            password,
            domain,
            cookies,
        } => {
            if let Some(file) = cookies {
                // 导入浏览器 Cookie：不联网，只校验文件里有两个认证 Cookie 并保存会话。
                let (domain, count) = ctx.login().import_cookies(&file, domain.as_deref())?;
                println!("✓ Imported {count} cookies for {domain}");
                println!("  Run `zlib profile` to check that the session works.");
                return Ok(());
            }
            // 缺哪个就问哪个；给了参数的不再问（脚本用法不受影响）。
            let email = match email {
                Some(e) => prompt::resolve_email(&e, None)?,
                None => prompt::ask_email(ctx.settings().last_login_email().as_deref())?,
            };
            let password = match password {
                Some(p) => prompt::resolve_password(&p)?,
                None => prompt::ask_password()?,
            };
            with_spinner(
                "Signing in…",
                ctx.login().login(&email, &password, domain.as_deref()),
            )
            .await?;
            // 记住邮箱只是方便下次回车即用：保存失败不应让刚成功的登录显得失败。
            let _ = ctx.settings().remember_login_email(&email);
            println!("✓ Logged in as {email}");
            Ok(())
        }
        Command::Logout => {
            ctx.login().logout().await?;
            println!("✓ Logged out");
            Ok(())
        }
        Command::Search {
            query,
            page,
            count,
            filters,
            full_title,
            json,
        } => {
            let query = query.join(" ");
            // 先校验参数再联网：敲错 `--ext` 不该先等一次登录/网络。
            let opts = filters.to_options()?;
            let session = ctx.login().load_session().await?;
            let result = with_spinner(
                "Searching…",
                session.search(&query, page, count, opts.as_ref()),
            )
            .await?;
            if json {
                println!("{}", output::json_line(&output::search_json(&result)));
                return Ok(());
            }
            if result.books.is_empty() {
                println!("No results found for {query:?}");
                return Ok(());
            }
            println!(
                "Found {} results · Page {} / {}\n",
                result.books.len(),
                result.page,
                result.total_pages
            );
            println!("{}", output::books_table(&result.books, full_title));
            Ok(())
        }
        Command::Recommended { full_title, json } => {
            let session = ctx.login().load_session().await?;
            let books = with_spinner("Loading…", session.recommended_books()).await?;
            if json {
                println!("{}", output::json_line(&output::books_json(&books)));
            } else if books.is_empty() {
                println!("No recommendations right now.");
            } else {
                println!("{}", output::books_table(&books, full_title));
            }
            Ok(())
        }
        Command::Popular { full_title, json } => {
            let session = ctx.login().load_session().await?;
            let books = with_spinner("Loading…", session.most_popular_books()).await?;
            if json {
                println!("{}", output::json_line(&output::books_json(&books)));
            } else if books.is_empty() {
                println!("No popular books right now.");
            } else {
                println!("{}", output::books_table(&books, full_title));
            }
            Ok(())
        }
        Command::Saved {
            page,
            full_title,
            json,
        } => {
            let session = ctx.login().load_session().await?;
            let result = with_spinner("Loading…", session.saved_books(page)).await?;
            if json {
                // 与 Go 版本一致：收藏的 JSON 是书的数组。
                println!("{}", output::json_line(&output::books_json(&result.books)));
            } else if result.books.is_empty() {
                println!("No saved books.");
            } else {
                println!("{}", output::books_table(&result.books, full_title));
                print_list_footer(result.page, result.total_pages);
            }
            Ok(())
        }
        Command::History {
            page,
            full_title,
            json,
        } => {
            let session = ctx.login().load_session().await?;
            let result = with_spinner("Loading…", session.download_history(page)).await?;
            if json {
                println!("{}", output::json_line(&output::history_json(&result)));
            } else if result.items.is_empty() {
                println!("No download history.");
            } else {
                println!("{}", output::history_table(&result.items, full_title));
                print_list_footer(result.page, result.total_pages);
            }
            Ok(())
        }
        Command::Profile { json } => {
            let session = ctx.login().load_session().await?;
            let profile = with_spinner("Loading…", session.profile()).await?;
            if json {
                println!("{}", serde_json::to_string(&profile)?);
            } else {
                println!("{}", output::profile_text(&profile));
            }
            Ok(())
        }
        Command::Doctor { json } => {
            let domains = ctx.domains().known_domains();
            let current = ctx.domains().current_domain();
            let checks =
                with_spinner("Checking domains…", ctx.domains().probe_all(domains, true)).await;
            // 只列出确认可用的（拿到了 Z-Library 自己的应答），与 Go 版本和 TUI 一致。
            let available: Vec<DomainCheck> =
                checks.iter().filter(|c| c.is_usable()).cloned().collect();
            if json {
                println!("{}", serde_json::to_string(&available)?);
            }
            if available.is_empty() {
                return Err(no_domain_error(&checks));
            }
            if !json {
                println!("{}", output::doctor_text(&available, &current));
            }
            Ok(())
        }
        Command::Update { check } => {
            let message = if check {
                "Checking for updates…"
            } else {
                "Updating zlib…"
            };
            let outcome = with_spinner(message, async {
                if check {
                    ctx.update().check().await
                } else {
                    ctx.update().update().await
                }
            })
            .await?;
            match outcome {
                UpdateOutcome::UpToDate { current, .. } => {
                    println!("✓ zlib v{current} is up to date");
                }
                UpdateOutcome::NewerThanLatest { current, latest } => {
                    println!(
                        "This build (v{current}) is newer than the latest release (v{latest})"
                    );
                }
                UpdateOutcome::Available {
                    current,
                    latest,
                    asset,
                } => {
                    println!("Update available: v{latest} (current v{current})");
                    println!("Run `zlib update` to install it ({asset}).");
                }
                UpdateOutcome::Updated {
                    from,
                    to,
                    executable,
                } => {
                    println!("✓ Updated zlib v{from} → v{to} at {}", executable.display());
                    println!("Restart zlib to use the new version.");
                }
            }
            Ok(())
        }
        Command::Mirrors { action } => run_mirrors(ctx, action).await,
        Command::Config { action } => run_config(ctx, action.unwrap_or(ConfigAction::Show)).await,
        Command::DeleteHistory { book_id } => {
            let session = ctx.login().load_session().await?;
            with_spinner("Removing…", session.delete_download_history(&book_id)).await?;
            println!("✓ Removed {book_id} from download history");
            Ok(())
        }
        Command::Download {
            book_id,
            dir,
            send_to_kindle,
            send_to_weread,
        } => {
            let session = ctx.login().load_session().await?;
            let dir = dir.map(|d| ctx.expand_tilde(&d.to_string_lossy()));
            let dest_dir = pick_download_dir(dir, ctx.settings().download_dir());
            let targets = DeliveryTargets {
                kindle: send_to_kindle,
                weread: send_to_weread,
            };

            let outcome = ctx
                .downloads()
                .download_and_deliver(
                    &session,
                    &book_id,
                    &dest_dir,
                    targets,
                    |downloaded, total| {
                        match total {
                            Some(total) => print!(
                                "\rDownloading... {:>3}% ({downloaded}/{total} bytes)",
                                downloaded * 100 / total.max(1)
                            ),
                            None => print!("\rDownloading... {downloaded} bytes"),
                        }
                        use std::io::Write;
                        let _ = std::io::stdout().flush();
                    },
                )
                .await?;

            println!(
                "\n✓ Saved {} to {} ({} bytes)",
                outcome.book_name,
                outcome.file_path.display(),
                outcome.size_bytes
            );
            for delivery in &outcome.deliveries {
                match &delivery.error {
                    Some(err) => println!("  ✗ {}: {err}", delivery.target),
                    None => match &delivery.detail {
                        Some(detail) => println!("  ✓ sent to {} ({detail})", delivery.target),
                        None => println!("  ✓ sent to {}", delivery.target),
                    },
                }
            }
            Ok(())
        }
        Command::Meta {
            file,
            fetch,
            title,
            authors,
            isbn,
            apply,
        } => ebookmeta::run_meta(&file, fetch, title, authors, isbn, apply).await,
        Command::Weread { command } => weread::run_weread(ctx, command).await,
    }
}

async fn run_mirrors(ctx: &AppContext, action: MirrorsAction) -> Result<()> {
    match action {
        MirrorsAction::List => {
            let mirrors = ctx.settings().user_mirrors();
            if mirrors.is_empty() {
                println!("No trusted mirrors. Add one with: zlib mirrors add https://example.org");
            } else {
                for mirror in mirrors {
                    println!("{mirror}");
                }
            }
            Ok(())
        }
        MirrorsAction::Add { url, yes } => {
            let origin = zlib_domain::parse_mirror_origin(&url)?;
            if ctx.settings().user_mirrors().contains(&origin) {
                println!("{origin} is already trusted");
                return Ok(());
            }
            // 先探测再询问：不是 Z-Library 的主机没必要让用户做信任决定。
            let check =
                with_spinner("Checking the mirror…", ctx.domains().probe(&origin, true)).await;
            if !check.is_usable() {
                bail!(
                    "{origin} did not answer like Z-Library ({}); not adding it",
                    output::check_reason(&check)
                );
            }
            if !yes {
                // 信任镜像 = 把登录 Cookie 发给它：没有明确的同意就不做。
                if !std::io::stdin().is_terminal() {
                    bail!("refusing to trust {origin} without confirmation; re-run with --yes");
                }
                if !prompt::confirm(&format!(
                    "Trust {origin}? Your login cookies will be sent to it."
                ))? {
                    println!("Not added.");
                    return Ok(());
                }
            }
            ctx.settings().add_user_mirror(&origin)?;
            println!("✓ Trusted {origin}");
            Ok(())
        }
        MirrorsAction::Remove { url } => {
            let origin = zlib_domain::parse_mirror_origin(&url)?;
            if !ctx.settings().user_mirrors().contains(&origin) {
                bail!("{origin} is not one of your trusted mirrors (see: zlib mirrors list)");
            }
            ctx.settings().remove_user_mirror(&origin)?;
            println!("✓ No longer trusting {origin}");
            Ok(())
        }
    }
}

async fn run_config(ctx: &AppContext, action: ConfigAction) -> Result<()> {
    match action {
        ConfigAction::Show => {
            let download = match (
                ctx.settings().download_dir_env(),
                ctx.settings().saved_download_dir(),
            ) {
                (Some(dir), _) => format!("{} (from ZLIB_DOWNLOAD_DIR)", dir.display()),
                (None, Some(dir)) => dir.display().to_string(),
                (None, None) => "current directory (not set)".to_string(),
            };
            let dir = ctx
                .settings()
                .config_dir()
                .map(|d| d.display().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            println!(
                "{}",
                output::aligned(&[
                    ("Config directory", dir),
                    ("Domain", ctx.domains().current_domain()),
                    ("Download directory", download),
                    (
                        "Logged in",
                        if ctx.login().has_session() {
                            "yes"
                        } else {
                            "no"
                        }
                        .to_string()
                    ),
                ])
            );
            Ok(())
        }
        ConfigAction::DownloadDir { path: None } => {
            match ctx.settings().download_dir() {
                Some(dir) => println!("{}", dir.display()),
                None => println!("(not set; downloads go to the current directory)"),
            }
            Ok(())
        }
        ConfigAction::DownloadDir { path: Some(path) } => {
            let dir = ctx
                .settings()
                .set_download_dir(&ctx.expand_tilde(&path.to_string_lossy()))?;
            println!("✓ Download directory set to {}", dir.display());
            if let Some(env) = ctx.settings().download_dir_env() {
                eprintln!(
                    "note: ZLIB_DOWNLOAD_DIR={} overrides this setting",
                    env.display()
                );
            }
            Ok(())
        }
        ConfigAction::Domain { url: None, .. } => {
            println!("{}", ctx.domains().current_domain());
            Ok(())
        }
        ConfigAction::Domain {
            url: Some(url),
            force,
        } => {
            // 只接受被信任的域名；换成不在列表里的先用 `zlib mirrors add`。
            let domain = ctx.login().resolve_login_domain(Some(&url))?.into_inner();
            if !force {
                let check =
                    with_spinner("Checking the domain…", ctx.domains().probe(&domain, true)).await;
                if !check.is_usable() {
                    bail!(
                        "{domain} is not available ({}); use --force to set it anyway",
                        output::check_reason(&check)
                    );
                }
            }
            let saved = ctx.settings().set_preferred_domain(&domain)?;
            println!("✓ Using {saved}");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> std::result::Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("zlib").chain(args.iter().copied()))
    }

    #[test]
    fn download_dir_priority_is_flag_then_saved_then_current_directory() {
        let flag = Some(PathBuf::from("/flag"));
        let saved = Some(PathBuf::from("/saved"));
        assert_eq!(
            pick_download_dir(flag.clone(), saved.clone()),
            PathBuf::from("/flag")
        );
        assert_eq!(pick_download_dir(None, saved), PathBuf::from("/saved"));
        assert_eq!(pick_download_dir(None, None), PathBuf::from("."));
        assert_eq!(pick_download_dir(flag, None), PathBuf::from("/flag"));
    }

    #[test]
    fn search_joins_several_words_into_one_query() {
        match parse(&["search", "the", "three", "body"]).unwrap().command {
            Command::Search {
                query, page, count, ..
            } => {
                assert_eq!(query.join(" "), "the three body");
                assert_eq!(
                    (page, count),
                    (1, 50),
                    "与 Go 版本一致：默认第 1 页、每页 50 条"
                );
            }
            _ => panic!("expected search"),
        }
    }

    #[test]
    fn search_accepts_go_style_short_flags_and_the_old_limit_name() {
        for args in [
            ["search", "x", "-p", "2", "-n", "5"],
            ["search", "x", "--page", "2", "--count", "5"],
            ["search", "x", "--page", "2", "--limit", "5"],
        ] {
            match parse(&args).unwrap().command {
                Command::Search { page, count, .. } => {
                    assert_eq!((page, count), (2, 5), "{args:?}")
                }
                _ => panic!("expected search"),
            }
        }
    }

    #[test]
    fn search_requires_a_query_and_hints_at_the_tui() {
        let err = parse(&["search"])
            .err()
            .expect("缺少关键词必须报错")
            .to_string();
        assert!(
            err.to_lowercase().contains("required") || err.contains("QUERY"),
            "{err}"
        );
    }

    #[test]
    fn go_command_names_work_as_aliases() {
        assert!(matches!(
            parse(&["favorites"]).unwrap().command,
            Command::Saved { .. }
        ));
        assert!(matches!(
            parse(&["most-popular"]).unwrap().command,
            Command::Popular { .. }
        ));
        assert!(matches!(
            parse(&["saved"]).unwrap().command,
            Command::Saved { .. }
        ));
        assert!(matches!(
            parse(&["popular"]).unwrap().command,
            Command::Popular { .. }
        ));
    }

    #[test]
    fn cookies_cannot_be_combined_with_email_or_password() {
        assert!(parse(&["login", "--cookies", "c.txt"]).is_ok());
        assert!(parse(&["login", "--cookies", "c.txt", "--email", "a@b.c"]).is_err());
        assert!(parse(&["login", "--cookies", "c.txt", "--password", "x"]).is_err());
        assert!(parse(&["login", "--email", "a@b.c", "--password", "x"]).is_ok());
        assert!(parse(&["login"]).is_ok(), "不带参数 = 交互登录");
    }

    #[test]
    fn json_and_full_title_flags_exist_on_every_list_command() {
        for cmd in ["search x", "recommended", "popular", "saved", "history"] {
            let mut args: Vec<&str> = cmd.split(' ').collect();
            args.extend(["--json", "--full-title"]);
            assert!(parse(&args).is_ok(), "{cmd}");
        }
        assert!(parse(&["profile", "--json"]).is_ok());
        assert!(parse(&["doctor", "--json"]).is_ok());
    }

    #[test]
    fn filter_flags_parse_on_search() {
        let cli = parse(&[
            "search",
            "x",
            "--ext",
            "epub",
            "--language",
            "english",
            "--from-year",
            "1990",
            "--to-year",
            "2000",
            "--exact",
            "--order",
            "year",
        ])
        .unwrap();
        match cli.command {
            Command::Search { filters, .. } => {
                let opts = filters.to_options().unwrap().unwrap();
                assert!(opts.exact && opts.from_year == Some(1990) && opts.to_year == Some(2000));
            }
            _ => panic!("expected search"),
        }
    }

    #[test]
    fn config_without_a_subcommand_means_show() {
        match parse(&["config"]).unwrap().command {
            Command::Config { action } => assert!(action.is_none()),
            _ => panic!("expected config"),
        }
        assert!(parse(&["config", "download-dir", "/tmp"]).is_ok());
        assert!(parse(&["config", "domain", "https://z-lib.gd", "--force"]).is_ok());
    }

    #[test]
    fn update_accepts_an_optional_check_flag() {
        assert!(matches!(
            parse(&["update"]).unwrap().command,
            Command::Update { check: false }
        ));
        assert!(matches!(
            parse(&["update", "--check"]).unwrap().command,
            Command::Update { check: true }
        ));
        assert!(parse(&["update", "--no-such-flag"]).is_err());
    }

    #[test]
    fn mirrors_subcommands_parse() {
        assert!(parse(&["mirrors", "list"]).is_ok());
        assert!(parse(&["mirrors", "add", "https://m.example", "--yes"]).is_ok());
        assert!(parse(&["mirrors", "remove", "https://m.example"]).is_ok());
        assert!(parse(&["mirrors"]).is_err(), "mirrors 需要子命令");
    }

    #[test]
    fn meta_and_weread_subcommands_parse() {
        assert!(parse(&["meta", "book.epub"]).is_ok());
        assert!(parse(&["meta", "book.epub", "--fetch", "--title", "Dune"]).is_ok());
        assert!(parse(&["meta", "book.epub", "--apply", "1"]).is_ok());
        assert!(parse(&["weread", "login"]).is_ok());
        assert!(parse(&["weread", "logout"]).is_ok());
        assert!(parse(&["weread", "import", "book.epub"]).is_ok());
        assert!(parse(&["weread", "whoami"]).is_ok());
        assert!(parse(&["weread"]).is_err(), "weread 需要子命令");
    }

    #[test]
    fn no_domain_error_lists_every_reason_and_the_proxy_hint() {
        let check = |d: &str, status, detail: &str| DomainCheck {
            domain: d.into(),
            status,
            http_status: None,
            final_url: String::new(),
            detail: detail.into(),
            zlib_eapi: false,
        };
        let err = no_domain_error(&[
            check(
                "https://a.example",
                zlib_domain::DomainStatus::NetworkError,
                "connection failed",
            ),
            check(
                "https://b.example",
                zlib_domain::DomainStatus::DiamWallBlocked,
                "",
            ),
        ])
        .to_string();
        assert!(
            err.contains("no working domain found")
                && err.contains("a.example")
                && err.contains("connection failed"),
            "{err}"
        );
        assert!(
            err.contains("DiamWallBlocked") && err.contains("ZLIB_PROXY"),
            "{err}"
        );
    }

    // ---- 用显式上下文执行命令 ----------------------------------------------------
    //
    // 命令只能通过传进来的 `&AppContext` 使用配置、环境和家目录：已经没有任何全局入口可以绕过它，
    // 所以这些测试是完全确定的，不会碰到开发机上真实的 ~/.config。

    fn context() -> (tempfile::TempDir, AppContext) {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests(root.path());
        (root, ctx)
    }

    const COOKIES: &str = "# Netscape HTTP Cookie File\n\
        .z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userid\t123\n\
        .z-lib.gd\tTRUE\t/\tTRUE\t0\tremix_userkey\tsecret\n";

    #[tokio::test]
    async fn config_download_dir_saves_into_the_context_it_was_given() {
        let (root, ctx) = context();
        let dir = root.path().join("books");
        std::fs::create_dir(&dir).unwrap();

        run_command(
            &ctx,
            Command::Config {
                action: Some(ConfigAction::DownloadDir {
                    path: Some(dir.clone()),
                }),
            },
        )
        .await
        .unwrap();

        assert_eq!(ctx.settings().saved_download_dir(), Some(dir));
    }

    #[tokio::test]
    async fn config_domain_with_force_saves_a_builtin_domain_without_probing() {
        let (_root, ctx) = context();
        run_command(
            &ctx,
            Command::Config {
                action: Some(ConfigAction::Domain {
                    url: Some("https://z-lib.fm".to_string()),
                    force: true,
                }),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            ctx.settings().preferred_domain().as_deref(),
            Some("https://z-lib.fm")
        );
    }

    #[tokio::test]
    async fn config_domain_refuses_an_untrusted_domain_even_with_force() {
        // `--force` 只跳过"现在能不能连上"的探测，不能绕过信任规则：
        // 否则一句 `--force` 就能让登录凭据发往任意域名。
        let (_root, ctx) = context();
        let err = run_command(
            &ctx,
            Command::Config {
                action: Some(ConfigAction::Domain {
                    url: Some("https://evil.example".to_string()),
                    force: true,
                }),
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("neither a built-in"), "{err}");
        assert_eq!(ctx.settings().preferred_domain(), None);
    }

    #[tokio::test]
    async fn removing_a_mirror_that_was_never_trusted_is_an_error() {
        let (_root, ctx) = context();
        let err = run_command(
            &ctx,
            Command::Mirrors {
                action: MirrorsAction::Remove {
                    url: "mirror.example".to_string(),
                },
            },
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("not one of your trusted mirrors"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn removing_a_trusted_mirror_forgets_it_at_once() {
        let (_root, ctx) = context();
        ctx.settings().add_user_mirror("mirror.example").unwrap();
        assert!(ctx.parse_domain("https://mirror.example").is_ok());

        run_command(
            &ctx,
            Command::Mirrors {
                action: MirrorsAction::Remove {
                    url: "mirror.example".to_string(),
                },
            },
        )
        .await
        .unwrap();

        assert!(ctx.settings().user_mirrors().is_empty());
        assert!(ctx.parse_domain("https://mirror.example").is_err());
    }

    #[tokio::test]
    async fn login_with_a_cookie_file_saves_the_session_in_the_given_context() {
        let (root, ctx) = context();
        let file = root.path().join("cookies.txt");
        std::fs::write(&file, COOKIES).unwrap();
        assert!(!ctx.login().has_session());

        run_command(
            &ctx,
            Command::Login {
                email: None,
                password: None,
                domain: None,
                cookies: Some(file),
            },
        )
        .await
        .unwrap();

        assert!(ctx.login().has_session());
    }

    #[tokio::test]
    async fn logout_clears_the_session_of_the_given_context_and_is_idempotent() {
        let (root, ctx) = context();
        let file = root.path().join("cookies.txt");
        std::fs::write(&file, COOKIES).unwrap();
        ctx.login().import_cookies(&file, None).unwrap();
        assert!(ctx.login().has_session());

        run_command(&ctx, Command::Logout).await.unwrap();
        assert!(!ctx.login().has_session());
        run_command(&ctx, Command::Logout).await.unwrap();
    }

    #[tokio::test]
    async fn show_commands_work_without_any_saved_state() {
        let (_root, ctx) = context();
        run_command(&ctx, Command::Config { action: None })
            .await
            .unwrap();
        run_command(
            &ctx,
            Command::Mirrors {
                action: MirrorsAction::List,
            },
        )
        .await
        .unwrap();
    }
}
