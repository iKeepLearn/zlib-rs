//! zlib-ebookmeta: 电子书格式元数据读写。
//!
//! 对应 Go 版本 `internal/ebookmeta`。这次实现完整覆盖了 **EPUB** 的读取
//! 与写入（真实解析 OPF 包文档，不是占位）；FB2/DOCX/MOBI/PDF 仍然只有
//! 格式探测，没有实现读写——诚实标注，不是接口齐全但内部空转。
//!
//! # 交付范围
//!
//! | 功能 | 状态 |
//! |---|---|
//! | 格式探测（[`detect`]） | ✅ EPUB/PDF/MOBI/FB2 的文件头探测；DOCX 的 ZIP 内容探测 |
//! | EPUB 读取（[`epub::read_epub`]） | ✅ 完整解析 OPF，提取标题/作者/出版社/语言/标签/简介/出版日期/丛书/评分/标识符/封面媒体类型 |
//! | EPUB 写入（[`epub::write_epub`]） | ✅ 应用 `Changes` 并重新生成 OPF；**不是字节级最小编辑**，见 [`epub`] 模块文档的详细说明 |
//! | EPUB 封面读取（[`epub::read_epub_cover`]） | ✅ |
//! | FB2/DOCX/MOBI/PDF | ❌ 未实现，仅在 [`detect`] 里能被识别 |
//!
//! # EPUB 写入的一个关键简化（再次强调，不要漏读）
//!
//! Go 版本用字节级最小编辑保留原始 OPF 文档里未修改的部分（注释、
//! 非标准扩展元素、特定的命名空间前缀写法）。这次实现改为完整重新生成
//! OPF 文档：解析出 [`meta::Metadata`]，应用 [`meta::Changes`]，再从头
//! 构造一份新的、规范的 OPF 2.0/3.0 XML。语义等价（阅读器能解析出同样的
//! 标准元数据），但不保证字节级相同——原始文档里的注释和非标准扩展
//! 元素会在写入时丢失。这对"修正下载到本地的电子书元数据"这个典型使用
//! 场景通常足够，但如果调用方的场景依赖保留这些细节，需要知道这个代价。

pub mod epub;
pub mod errors;
pub mod meta;

pub use epub::{read_epub, read_epub_cover, sniff_image, write_epub};
pub use errors::{EbookMetaError, Result};
pub use meta::{Changes, Cover, Identifier, Metadata, clean_line, clean_text_public as clean_text};

/// 探测到的电子书容器格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Epub,
    Fb2,
    Docx,
    /// 也覆盖 AZW 和 AZW3 (KF8)。
    Mobi,
    Pdf,
}

impl Format {
    pub fn as_str(&self) -> &'static str {
        match self {
            Format::Epub => "epub",
            Format::Fb2 => "fb2",
            Format::Docx => "docx",
            Format::Mobi => "mobi",
            Format::Pdf => "pdf",
        }
    }
}

/// 文件读写接受的扩展名列表。
pub const EXTENSIONS: &[&str] = &[".epub", ".fb2", ".docx", ".mobi", ".azw", ".azw3", ".pdf"];

/// 列出受支持格式的名字，用于错误提示。
pub const SUPPORTED_FORMATS: &str = "EPUB, FB2, DOCX, MOBI, AZW3, PDF";

/// 从文件内容（不是扩展名）探测格式。对应 Go 版本的 `Detect`。
pub fn detect(data: &[u8]) -> Result<Format> {
    let head = &data[..data.len().min(4096)];

    if head.starts_with(b"PK\x03\x04") {
        return detect_zip(data);
    }
    if head[..head.len().min(1024)]
        .windows(5)
        .any(|w| w == b"%PDF-")
    {
        return Ok(Format::Pdf);
    }
    if head.len() >= 68 && &head[60..68] == b"BOOKMOBI" {
        return Ok(Format::Mobi);
    }
    if is_fb2(head) {
        return Ok(Format::Fb2);
    }
    Err(EbookMetaError::UnsupportedFormat)
}

fn detect_zip(data: &[u8]) -> Result<Format> {
    use std::io::{Cursor, Read};

    let mut archive = zip::ZipArchive::new(Cursor::new(data))?;

    let mut has_types = false;
    let mut has_word = false;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let name = file.name()?.into_owned();

        match name.as_str() {
            "mimetype" => {
                let mut buf = Vec::with_capacity(256);
                let mut limited = (&mut file).take(256);
                limited.read_to_end(&mut buf)?;

                if String::from_utf8_lossy(&buf).trim() == "application/epub+zip" {
                    return Ok(Format::Epub);
                }
            }
            "META-INF/container.xml" => return Ok(Format::Epub),
            "[Content_Types].xml" => has_types = true,
            "word/document.xml" => has_word = true,
            _ => {}
        }
    }

    if has_types && has_word {
        return Ok(Format::Docx);
    }

    Err(EbookMetaError::UnsupportedFormat)
}

fn is_fb2(head: &[u8]) -> bool {
    let head = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    let trimmed = trim_ascii_whitespace(head);
    trimmed.starts_with(b"<") && contains_subslice(head, b"<FictionBook")
}

fn trim_ascii_whitespace(b: &[u8]) -> &[u8] {
    let start = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    let end = b
        .iter()
        .rposition(|c| !c.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(0);
    if start >= end { &[] } else { &b[start..end] }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_pdf_by_signature() {
        let data = b"%PDF-1.7\n...";
        assert_eq!(detect(data).unwrap(), Format::Pdf);
    }

    #[test]
    fn detects_fb2_by_root_element() {
        let data = b"<?xml version=\"1.0\"?><FictionBook>...</FictionBook>";
        assert_eq!(detect(data).unwrap(), Format::Fb2);
    }

    #[test]
    fn detects_mobi_by_signature() {
        let mut data = vec![0u8; 68];
        data[60..68].copy_from_slice(b"BOOKMOBI");
        assert_eq!(detect(&data).unwrap(), Format::Mobi);
    }

    #[test]
    fn rejects_unknown_format() {
        assert!(detect(b"just some random text").is_err());
    }
}
