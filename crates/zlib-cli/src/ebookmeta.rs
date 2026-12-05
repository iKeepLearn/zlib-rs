use zlib_app::MetaService;
use zlib_metasource::SourceConfig;

/// 对应 Go 版本 `zlib meta` 的非交互式路径：不带 `--fetch` 只打印当前
/// 元数据；带 `--fetch` 查找候选并打印；带 `--apply N` 重新查找一次
/// （候选列表不跨进程保留状态，这是相对 Go 版本交互式 TUI 的简化）、
/// 取第 N 个候选、生成变更计划、写回文件。
pub async fn run_meta(
    file: &std::path::Path,
    fetch: bool,
    title: Option<String>,
    authors: Option<String>,
    isbn: Option<String>,
    apply: Option<usize>,
) -> anyhow::Result<()> {
    let authors_list: Option<Vec<String>> = authors.as_deref().map(|s| {
        s.split('&')
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect()
    });

    if let Some(index) = apply {
        let source_config = SourceConfig::default();
        let outcome = MetaService::fetch(
            file,
            title.as_deref(),
            authors_list.as_deref(),
            isbn.as_deref(),
            &source_config,
        )
        .await?;
        let candidate = outcome
            .result
            .candidates
            .get(
                index
                    .checked_sub(1)
                    .ok_or_else(|| anyhow::anyhow!("--apply expects a 1-based index"))?,
            )
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--apply {index}: only {} candidates were found",
                    outcome.result.candidates.len()
                )
            })?;

        let plan = MetaService::plan(&outcome.file_metadata.metadata, candidate);
        if plan.is_empty() {
            println!("Nothing to change: the file already matches this candidate.");
            return Ok(());
        }
        let applied = MetaService::apply(file, &plan, |c| c.preselect)?;
        if applied.applied_fields.is_empty() {
            println!(
                "No fields were applied automatically (every proposed change needs manual \
                 confirmation — see the notes `--fetch` printed). Nothing was written."
            );
        } else {
            println!("✓ Applied: {}", applied.applied_fields.join(", "));
            print_metadata(&applied.metadata);
        }
        return Ok(());
    }

    if !fetch {
        let read = MetaService::read(file)?;
        print_metadata(&read.metadata);
        return Ok(());
    }

    let source_config = SourceConfig::default();
    let outcome = MetaService::fetch(
        file,
        title.as_deref(),
        authors_list.as_deref(),
        isbn.as_deref(),
        &source_config,
    )
    .await?;

    for err in &outcome.result.errors {
        eprintln!("! {err}");
    }
    if outcome.result.candidates.is_empty() {
        println!("No matching metadata found.");
        return Ok(());
    }
    for (i, c) in outcome.result.candidates.iter().enumerate() {
        let match_label = match c.r#match {
            zlib_metasource::Match::Isbn if c.score >= 1.0 => "ISBN match".to_string(),
            zlib_metasource::Match::Isbn => "ISBN match, not confirmed".to_string(),
            _ => format!("title match {}%", (c.score * 100.0 + 0.5) as i32),
        };
        println!(
            "{}. {}  [{} · {}]",
            i + 1,
            c.title,
            match_label,
            c.sources.join(", ")
        );
        if !c.authors.is_empty() {
            println!("   Authors: {}", c.authors.join(" & "));
        }
        if !c.publisher.is_empty() {
            println!("   Publisher: {}", c.publisher);
        }
    }
    println!("\nRun again with --apply N to write the Nth candidate's fields.");
    Ok(())
}

fn print_metadata(m: &zlib_ebookmeta::Metadata) {
    if !m.title.is_empty() {
        println!("Title: {}", m.title);
    }
    if !m.authors.is_empty() {
        println!("Authors: {}", m.authors.join(" & "));
    }
    if !m.publisher.is_empty() {
        println!("Publisher: {}", m.publisher);
    }
    if !m.languages.is_empty() {
        println!("Languages: {}", m.languages.join(", "));
    }
    if !m.series.is_empty() {
        // `zlib_ebookmeta::Metadata` 没有现成的 "Name #2" 格式化方法
        // （那个在 zlib-metasource::source::series_text 里，服务于不同
        // 的领域类型），这里直接按同样的格式拼一次，不新增跨 crate 依赖。
        if m.series_index > 0.0 {
            println!("Series: {} #{}", m.series, m.series_index);
        } else {
            println!("Series: {}", m.series);
        }
    }
    if !m.published.is_empty() {
        println!("Published: {}", m.published);
    }
    let isbn = m.identifier("isbn");
    if !isbn.is_empty() {
        println!("ISBN: {isbn}");
    }
}
