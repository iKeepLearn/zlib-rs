use crate::cli::WereadCommand;
use indicatif::{HumanBytes, ProgressBar, ProgressStyle};
use zlib_app::AppContext;

pub async fn run_weread(ctx: &AppContext, command: WereadCommand) -> anyhow::Result<()> {
    match command {
        WereadCommand::Login => run_weread_login(ctx).await,
        WereadCommand::Logout => run_weread_logout(ctx),
        WereadCommand::Import { file } => run_weread_import(ctx, &file).await,
        WereadCommand::Whoami => run_weread_whoami(ctx).await,
    }
}

async fn run_weread_login(ctx: &AppContext) -> anyhow::Result<()> {
    let client = ctx.weread().new_login_client();
    let qr = ctx.weread().request_qr_code(&client).await?;
    let url = qr.url.clone();
    println!("Open this link in WeChat's QR scanner, or turn it into a QR code yourself:");
    println!("  {}", url);
    if let Err(err) = qr2term::print_qr(url) {
        eprintln!("QR error {err}");
        return Err(err.into());
    };
    println!("Waiting for confirmation…");

    let mut announced_scanned = false;
    let creds = ctx
        .weread()
        .finish_login(&client, &qr, || {
            if !announced_scanned {
                println!("Scanned. Confirm the login in WeChat…");
                announced_scanned = true;
            }
        })
        .await?;

    println!();
    print_weread_account("✓ Logged in to WeRead", &creds);
    Ok(())
}

fn run_weread_logout(ctx: &AppContext) -> anyhow::Result<()> {
    if ctx.weread().logout()? {
        println!("✓ Logged out of WeRead.");
    } else {
        println!("Not logged in to WeRead.");
    }
    Ok(())
}

async fn run_weread_import(ctx: &AppContext, path: &std::path::Path) -> anyhow::Result<()> {
    println!("Importing to WeRead: {}", path.display());

    let mut stage = None;

    let spinner = ProgressBar::new_spinner();
    spinner.set_style(
        ProgressStyle::with_template("  {spinner:.cyan} {msg}")?.tick_chars("⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ "),
    );

    let bar = ProgressBar::new(100);
    bar.set_style(
        ProgressStyle::with_template("  {msg}\n  [{bar:40.cyan/blue}] {percent:>3}%")?
            .progress_chars("━╸─"),
    );

    let active_bar = &spinner;
    let result = ctx
        .weread()
        .import_book(path, |p: zlib_weread::ImportProgress| {
            let changed = stage != Some(p.stage);

            if changed {
                stage = Some(p.stage);
            }

            match p.stage {
                zlib_weread::ImportStage::Prepare => {
                    if changed {
                        spinner.set_message("Preparing the upload…");
                    }
                }

                zlib_weread::ImportStage::Upload => {
                    if changed {
                        spinner.finish_and_clear();
                        bar.set_length(p.total);
                    }

                    bar.set_message(format!(
                        "Uploading {} / {}",
                        HumanBytes(p.sent),
                        HumanBytes(p.total),
                    ));
                    bar.set_position(p.sent);
                }

                zlib_weread::ImportStage::Process => {
                    if changed {
                        bar.set_length(p.attempts as u64);
                        bar.set_position(0);
                    }

                    bar.set_message(format!(
                        "Waiting for WeRead to add the book… ({}/{})",
                        p.attempt, p.attempts,
                    ));
                    bar.set_position(p.attempt as u64);
                }
            }
        })
        .await;

    match result {
        Ok(result) => {
            spinner.finish_and_clear();
            bar.finish_and_clear();

            println!();

            if result.already_existed {
                println!(
                    "✓ Already in WeRead: {} (book ID {})",
                    result.name, result.book_id
                );
                println!("  WeRead already had this file and kept the existing copy.");
            } else {
                println!(
                    "✓ Imported to WeRead: {} (book ID {})",
                    result.name, result.book_id
                );
                println!("  Open WeRead on your phone to find it on the shelf.");
            }
        }
        Err(err) => {
            active_bar.abandon_with_message("Import failed");
            return Err(err.into());
        }
    }

    Ok(())
}

async fn run_weread_whoami(ctx: &AppContext) -> anyhow::Result<()> {
    let creds = ctx.weread().whoami().await?;
    print_weread_account("WeRead account", &creds);
    if creds.name.is_empty() {
        println!("(WeRead returned no nickname.)");
    }
    Ok(())
}

fn print_weread_account(heading: &str, creds: &zlib_weread::Credentials) {
    println!("{heading}");
    let name = if creds.name.is_empty() {
        "Not available yet"
    } else {
        &creds.name
    };
    println!("  Nickname  {name}");
    println!("  User ID   {}", creds.vid);
}
