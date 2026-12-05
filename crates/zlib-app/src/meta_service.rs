//! 元数据编辑用例：读取本地电子书的现有元数据，向公开书目数据库查找
//! 候选结果，把候选转成可审阅的变更计划，应用用户选中的变更并写回文件。
//! 对应 Go 版本 `internal/cli/meta.go` + `meta_fetch.go` 的非交互式路径
//! （`zlib meta <file> --fetch`），但不包含 Go 版本里完整的交互式 TUI
//! picker、文件名猜测、文件内 ISBN 扫描——这些留给以后按需迁移。

use std::path::Path;

use zlib_ebookmeta::{Changes, Metadata};
use zlib_metasource::{
    Candidate, CurrentMetadata, LookupResult, Options, Query, SourceConfig, lookup::lookup,
};

use crate::errors::{AppError, Result};

pub struct MetaService;

/// 从本地文件读出的元数据，连同探测到的格式，一起返回给调用方展示。
pub struct FileMetadata {
    pub metadata: Metadata,
    pub format: zlib_ebookmeta::Format,
}

/// 一次查找的结果，附带原始文件路径方便后续写回。
pub struct FetchOutcome {
    pub file_metadata: FileMetadata,
    pub result: LookupResult,
}

/// 应用一个候选后的结果。
pub struct ApplyOutcome {
    /// 实际写入文件的字段变更（供调用方展示"刚才改了什么"）。
    pub applied_fields: Vec<String>,
    /// 写入后重新读出的完整元数据。
    pub metadata: Metadata,
}

impl MetaService {
    /// 读取本地文件的当前元数据。
    pub fn read(path: &Path) -> Result<FileMetadata> {
        let data = std::fs::read(path).map_err(zlib_ebookmeta::EbookMetaError::from)?;
        let format = zlib_ebookmeta::detect(&data)?;
        let metadata = match format {
            zlib_ebookmeta::Format::Epub => zlib_ebookmeta::read_epub(&data)?,
            _ => {
                return Err(AppError::Ebookmeta(
                    zlib_ebookmeta::EbookMetaError::UnsupportedFormat,
                ));
            }
        };
        Ok(FileMetadata { metadata, format })
    }

    /// 用文件现有的元数据构造查询，向配置的数据源查找候选结果。
    ///
    /// 对应 Go 版本 `metaFetchQuery` 的简化版：这里直接使用文件已有的
    /// 标题/作者/ISBN，不做文件名猜测或正文内 ISBN 扫描（那是
    /// `metasource.Extract` 的职责，这次没有移植）。`title`/`authors`
    /// 非空时会覆盖文件里的值，对应 `-t`/`-a` 命令行选项的语义。
    pub async fn fetch(
        path: &Path,
        title_override: Option<&str>,
        authors_override: Option<&[String]>,
        isbn_override: Option<&str>,
        sources: &SourceConfig,
    ) -> Result<FetchOutcome> {
        let file_metadata = Self::read(path)?;
        let m = &file_metadata.metadata;

        let mut query = Query {
            title: title_override
                .map(str::to_string)
                .unwrap_or_else(|| m.title.clone()),
            authors: authors_override
                .map(|a| a.to_vec())
                .unwrap_or_else(|| m.authors.clone()),
            ..Default::default()
        };
        if let Some(isbn) = isbn_override {
            let normalized = zlib_metasource::normalize_isbn(isbn)
                .ok_or_else(|| AppError::InvalidIsbn(isbn.to_string()))?;
            query.isbns.push(normalized);
        } else {
            let isbn = m.identifier("isbn");
            if !isbn.is_empty() {
                if let Some(normalized) = zlib_metasource::normalize_isbn(isbn) {
                    query.isbns.push(normalized);
                }
            }
        }

        if query.is_empty_query() {
            return Err(AppError::NoMetadataQuery);
        }

        let chinese = zlib_metasource::chinese_book(&m.languages, &query.title, &query.authors);
        // 两个分支原先计算的结果完全一样（都是按 chinese + 是否有
        // Google Key 选默认来源列表），之前写成 if/else 是多余的——
        // `default_source_names_for` 本身已经处理了"有没有 key"这个
        // 区分，这里直接调用一次即可。
        let source_names: Vec<String> =
            zlib_metasource::default_source_names_for(chinese, sources.google_key.is_some())
                .into_iter()
                .map(|s| s.to_string())
                .collect();
        let built_sources = zlib_metasource::new_sources(&source_names, sources);

        let result = lookup(&built_sources, &query, Options::default())
            .await
            .map_err(AppError::from)?;

        Ok(FetchOutcome {
            file_metadata,
            result,
        })
    }

    /// 把一个候选对比文件现有元数据，列出要提议的变更。调用方（CLI/TUI）
    /// 决定要勾选哪些，再调用 [`Self::apply`]。
    pub fn plan(current: &Metadata, candidate: &Candidate) -> Vec<zlib_metasource::Change> {
        let cur = to_current_metadata(current);
        zlib_metasource::plan_changes(&cur, candidate)
    }

    /// 把 `selected` 选中的变更应用到文件上并写回（原子写入：失败时原
    /// 文件不受影响，这是 `zlib_ebookmeta::write_epub` 的职责）。
    pub fn apply(
        path: &Path,
        plan: &[zlib_metasource::Change],
        selected: impl Fn(&zlib_metasource::Change) -> bool,
    ) -> Result<ApplyOutcome> {
        let applied_fields: Vec<String> = plan
            .iter()
            .filter(|c| selected(c))
            .map(|c| c.field.clone())
            .collect();

        let built = zlib_metasource::build_changes(plan, selected);
        let Some(built) = built else {
            return Err(AppError::NoChangesSelected);
        };

        let changes = to_ebookmeta_changes(built);

        let data = std::fs::read(path).map_err(zlib_ebookmeta::EbookMetaError::from)?;
        let format = zlib_ebookmeta::detect(&data)?;
        let written = match format {
            zlib_ebookmeta::Format::Epub => zlib_ebookmeta::write_epub(&data, &changes)?,
            _ => {
                return Err(AppError::Ebookmeta(
                    zlib_ebookmeta::EbookMetaError::UnsupportedFormat,
                ));
            }
        };

        // 原子落盘：先写临时文件再 rename，失败时原文件保持不变——和
        // zlib-config 的 write_file_atomic、zlib-core 的下载落盘遵循
        // 同一个模式。
        let tmp_path = path.with_extension("zlib-meta.part");
        std::fs::write(&tmp_path, &written).map_err(zlib_ebookmeta::EbookMetaError::from)?;
        std::fs::rename(&tmp_path, path).map_err(zlib_ebookmeta::EbookMetaError::from)?;

        let metadata = zlib_ebookmeta::read_epub(&written)?;
        Ok(ApplyOutcome {
            applied_fields,
            metadata,
        })
    }
}

/// 把 `zlib_ebookmeta::Metadata` 转成 `zlib_metasource::CurrentMetadata`——
/// 一个只读的最小视图，供 `plan_changes` 做字段比较。这个转换函数是
/// `zlib-app` 存在的理由之一：它知道两个下游 crate 的真实类型，
/// `zlib-metasource` 和 `zlib-ebookmeta` 彼此都不知道对方的存在。
fn to_current_metadata(m: &Metadata) -> CurrentMetadata {
    CurrentMetadata {
        title: m.title.clone(),
        authors: m.authors.clone(),
        series: m.series.clone(),
        series_index: m.series_index,
        publisher: m.publisher.clone(),
        languages: m.languages.clone(),
        tags: m.tags.clone(),
        published: m.published.clone(),
        description: m.description.clone(),
        cover: m.cover.clone(),
        identifiers: m
            .identifiers
            .iter()
            .map(|id| (id.scheme.clone(), id.value.clone()))
            .collect(),
    }
}

/// 反方向转换：把 `zlib-metasource` 规划好的变更，转成
/// `zlib_ebookmeta::Changes`，供 `write_epub` 使用。
fn to_ebookmeta_changes(built: zlib_metasource::BuiltChanges) -> Changes {
    let mut c = Changes {
        title: built.title,
        ..Default::default()
    };
    c.authors = built.authors;
    c.series = built.series;
    c.series_index = built.series_index;
    c.publisher = built.publisher;
    c.languages = built.languages;
    c.tags = built.tags;
    c.published = built.published;
    c.description = built.description;
    for (scheme, value) in built.identifiers {
        c.identifiers.insert(scheme, value);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_current_metadata_copies_all_compared_fields() {
        let m = Metadata {
            title: "Dune".to_string(),
            authors: vec!["Frank Herbert".to_string()],
            publisher: "Ace Books".to_string(),
            ..Default::default()
        };
        let cur = to_current_metadata(&m);
        assert_eq!(cur.title, "Dune");
        assert_eq!(cur.authors, vec!["Frank Herbert".to_string()]);
        assert_eq!(cur.publisher, "Ace Books");
    }

    #[test]
    fn to_ebookmeta_changes_maps_built_fields() {
        let built = zlib_metasource::BuiltChanges {
            title: Some("New Title".to_string()),
            identifiers: vec![("isbn".to_string(), "9780441013593".to_string())],
            ..Default::default()
        };
        let changes = to_ebookmeta_changes(built);
        assert_eq!(changes.title, Some("New Title".to_string()));
        assert_eq!(
            changes.identifiers.get("isbn").map(|s| s.as_str()),
            Some("9780441013593")
        );
    }
}
