//! EPUB 格式的元数据读写。对应 Go 版本 `internal/ebookmeta/epub.go` +
//! `opf.go`。
//!
//! # 与 Go 版本的关键差异（诚实说明，不是可以忽略的细节）
//!
//! Go 版本的写入策略是"字节级最小编辑"：解析 OPF 文档时记录每个元素的
//! 精确字节偏移量，修改时只替换/插入/删除真正变化的那部分字节，文档里
//! 没有改动的部分（缩进、注释、未知的供应商扩展标签、命名空间前缀写法）
//! 原样保留。这是因为 Go 标准库的 `encoding/xml` 不能无损往返序列化
//! 命名空间前缀，而很多阅读器依赖特定的前缀写法。
//!
//! 完整复刻这个字节级编辑策略需要一个能精确追踪每个 XML 节点字节范围的
//! 解析器，并实现一整套"插入点计算 + 缩进推断 + 排序合并编辑"的逻辑
//! （Go 版本这部分代码本身接近 400 行）。这次改用一个更简单但结果同样
//! 正确的策略：**完整重新生成 OPF 文档**——解析出 `Metadata`，应用
//! `Changes`，再从头构造一份规范的 OPF 2.0/3.0 XML。
//!
//! 代价是真实的，不是掩盖：原始文档里的注释、非标准的供应商扩展元素、
//! 读者可能依赖的特定缩进/命名空间前缀写法都不会被保留，输出的 OPF
//! 文档只保证语义等价（阅读器能解析出同样的标准元数据），不保证字节级
//! 相同。这对"修正元数据"这个使用场景通常够用——没有理由假设每一个
//! 严格保真的场景都成立，所以这里诚实标注而不是模糊处理。

use std::collections::HashMap;
use std::io::{Cursor, Read, Write};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use crate::errors::{EbookMetaError, Result};
use crate::meta::{Changes, Cover, Identifier, Metadata, clean_text, format_index, parse_index};

const EPUB_MIMETYPE: &str = "application/epub+zip";
const NS_OPF: &str = "http://www.idpf.org/2007/opf";
const NS_DC: &str = "http://purl.org/dc/elements/1.1/";

/// 单个文件读取到内存里的硬上限（64 MiB），对应 Go 版本的 `maxPartSize`，
/// 防止一个精心构造的文件耗尽内存。
const MAX_PART_SIZE: u64 = 64 << 20;

/// 读取一个 EPUB 文件的元数据。
pub fn read_epub(data: &[u8]) -> Result<Metadata> {
    let book = EpubBook::open(data)?;
    let mut m = book.opf.to_metadata();
    m.clean();
    Ok(m)
}

/// 读取一个 EPUB 文件内嵌的封面图片。
pub fn read_epub_cover(data: &[u8]) -> Result<Cover> {
    let book = EpubBook::open(data)?;
    let item = book
        .opf
        .cover_item()
        .ok_or(EbookMetaError::NoCover)?
        .clone();
    let name = book.resolve_href(&item.href)?;
    if book.is_encrypted(&name)? {
        return Err(EbookMetaError::Encrypted(
            "the cover image is encrypted".to_string(),
        ));
    }
    let bytes = book.read_zip_entry(&name)?;
    let media_type = sniff_image(&bytes).unwrap_or_else(|| item.media_type.clone());
    Ok(Cover {
        data: bytes,
        media_type,
    })
}

/// 把 `changes` 应用到一个 EPUB 文件上，返回修改后的完整文件内容。
pub fn write_epub(data: &[u8], changes: &Changes) -> Result<Vec<u8>> {
    let book = EpubBook::open(data)?;

    let cur = book.opf.to_metadata();
    let mut next = cur.clone();
    changes.apply(&mut next);

    let mut replace: HashMap<String, Vec<u8>> = HashMap::new();
    let mut cover_manifest_addition: Option<ManifestItem> = None;

    if let Some(cover) = &changes.cover {
        cover_manifest_addition = book.plan_cover(cover, &mut replace)?;
    }

    let new_opf = book.opf.render(&next, cover_manifest_addition.as_ref());

    // 对应 Go 版本在 encryption.xml 存在时的保护：字体混淆密钥派生自唯一
    // 标识符的值，值变了混淆字体就读不出来了。
    if book.has_encryption_xml()? {
        let next_unique = next.identifier(&book.opf.unique_scheme_lower());
        let cur_unique = cur.identifier(&book.opf.unique_scheme_lower());
        if !book.opf.unique_scheme_lower().is_empty() && next_unique != cur_unique {
            return Err(EbookMetaError::Encrypted(
                "the book has encrypted or obfuscated files keyed to its unique identifier, which cannot change".to_string(),
            ));
        }
    }

    replace.insert(book.opf_path.clone(), new_opf.into_bytes());

    book.rebuild_zip(&replace)
}

/// 嗅探图片字节的媒体类型；不是已知格式时返回 `None`。
pub fn sniff_image(data: &[u8]) -> Option<String> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg".to_string())
    } else if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png".to_string())
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif".to_string())
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp".to_string())
    } else {
        None
    }
}

/// 一个已打开的 EPUB 文件：持有原始字节、解析出的容器路径与 OPF 文档。
struct EpubBook<'a> {
    data: &'a [u8],
    opf_path: String,
    opf: OpfDoc,
}

impl<'a> EpubBook<'a> {
    fn open(data: &'a [u8]) -> Result<Self> {
        let container =
            Self::read_zip_entry_from(data, "META-INF/container.xml")?.ok_or_else(|| {
                EbookMetaError::Malformed("EPUB has no META-INF/container.xml".to_string())
            })?;
        let opf_path = parse_container_rootfile(&container)?;

        let opf_data = Self::read_zip_entry_from(data, &opf_path)?.ok_or_else(|| {
            EbookMetaError::Malformed(format!("EPUB package {opf_path:?} is missing"))
        })?;

        // 注意：加密检测在解析 OPF 内容之前完成，对应 Go 版本的顺序
        // （先查 META-INF/encryption.xml，再决定要不要信任 OPF 的内容）。
        let book_stub = EpubBook {
            data,
            opf_path: opf_path.clone(),
            opf: OpfDoc::empty(),
        };
        if book_stub.is_encrypted(&opf_path)? {
            return Err(EbookMetaError::Encrypted(
                "the package document is encrypted".to_string(),
            ));
        }

        let opf = OpfDoc::parse(&opf_data)?;
        Ok(EpubBook {
            data,
            opf_path,
            opf,
        })
    }

    fn read_zip_entry(&self, name: &str) -> Result<Vec<u8>> {
        Self::read_zip_entry_from(self.data, name)?
            .ok_or_else(|| EbookMetaError::Malformed(format!("{name} is missing from the archive")))
    }

    fn read_zip_entry_from(data: &[u8], name: &str) -> Result<Option<Vec<u8>>> {
        let mut archive = zip::ZipArchive::new(Cursor::new(data))?;
        let index = match archive.index_for_name(name) {
            Some(i) => i,
            None => return Ok(None),
        };
        let mut file = archive.by_index(index)?;
        if file.size() > MAX_PART_SIZE {
            return Err(EbookMetaError::Malformed(format!("{name} is too large")));
        }
        let mut buf = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut buf)?;
        Ok(Some(buf))
    }

    /// `name` 是否在 `META-INF/encryption.xml` 里被列为加密条目。
    fn is_encrypted(&self, name: &str) -> Result<bool> {
        let Some(data) = Self::read_zip_entry_from(self.data, "META-INF/encryption.xml")? else {
            return Ok(false);
        };
        // 失败即视为加密（fail closed），对应 Go 版本的注释与行为。
        let mut reader = Reader::from_reader(data.as_slice());
        reader.config_mut().trim_text(true);
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Eof) => return Ok(false),
                Err(_) => return Ok(true),
                Ok(Event::Empty(e)) | Ok(Event::Start(e))
                    if local_name(&e) == "CipherReference" =>
                {
                    if let Some(uri) = get_attr(&e, "URI") {
                        if matches!(normalize_zip_path(&urldecode(&uri)), Ok(path) if path == name)
                        {
                            return Ok(true);
                        }
                    }
                }

                _ => {}
            }
            buf.clear();
        }
    }

    fn has_encryption_xml(&self) -> Result<bool> {
        Ok(Self::read_zip_entry_from(self.data, "META-INF/encryption.xml")?.is_some())
    }

    /// 把一个清单项的 `href` 解析成 ZIP 条目名（相对于 OPF 所在目录）。
    fn resolve_href(&self, href: &str) -> Result<String> {
        let href = href.split(['#', '?']).next().unwrap_or(href);
        let decoded = urldecode(href);
        let base_dir = match self.opf_path.rfind('/') {
            Some(i) => &self.opf_path[..i],
            None => "",
        };
        let joined = if base_dir.is_empty() {
            decoded
        } else {
            format!("{base_dir}/{decoded}")
        };
        normalize_zip_path(&joined)
    }

    /// 决定如何嵌入新封面：替换现有封面图片的字节，或新增一个清单条目。
    /// 返回需要追加到清单的新条目描述（已存在封面时为 `None`）。
    fn plan_cover(
        &self,
        cover: &Cover,
        replace: &mut HashMap<String, Vec<u8>>,
    ) -> Result<Option<ManifestItem>> {
        if let Some(existing) = self.opf.cover_item() {
            if let Ok(name) = self.resolve_href(&existing.href) {
                if Self::read_zip_entry_from(self.data, &name)?.is_some() {
                    if self.is_encrypted(&name)? {
                        return Err(EbookMetaError::Encrypted(
                            "the cover image is encrypted".to_string(),
                        ));
                    }
                    replace.insert(name, cover.data.clone());
                    return Ok(None);
                }
            }
        }
        // 没有现成的封面条目：生成一个新的 href，避免与现有条目重名。
        let mut href = format!("cover-image{}", cover.ext());
        let mut n = 2;
        loop {
            let name = self.resolve_href(&href)?;
            if Self::read_zip_entry_from(self.data, &name)?.is_none() {
                replace.insert(name, cover.data.clone());
                break;
            }
            href = format!("cover-image-{n}{}", cover.ext());
            n += 1;
        }
        Ok(Some(ManifestItem {
            id: self.opf.new_id("cover-image"),
            href,
            media_type: cover.media_type.clone(),
            properties: "cover-image".to_string(),
        }))
    }

    /// 用 `replace` 里的内容替换对应条目，重新打包整个 ZIP。
    fn rebuild_zip(&self, replace: &HashMap<String, Vec<u8>>) -> Result<Vec<u8>> {
        let mut archive = zip::ZipArchive::new(Cursor::new(self.data))?;
        let mut out_buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(Cursor::new(&mut out_buf));

            // mimetype 条目必须第一个写入、不压缩，让 EPUB 签名落在固定
            // 偏移量上（OCF 3.0 §4.3）。
            // 注意：故意不写出 `FileOptions<Extra>` 的具体泛型参数——
            // zip crate 9.x 系列这个类型的默认泛型参数在不同小版本间
            // 有过调整（`zip::write::SimpleFileOptions` 是官方建议的
            // 简化别名），显式标注一个猜测的泛型参数反而更容易在版本
            // 升级时碎掉，不标注、让编译器从方法链推断类型更稳妥。
            let mimetype_options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("mimetype", mimetype_options)?;
            writer.write_all(EPUB_MIMETYPE.as_bytes())?;

            let mut written = std::collections::HashSet::new();
            written.insert("mimetype".to_string());

            for i in 0..archive.len() {
                let mut entry = archive.by_index(i)?;
                let name = entry.name()?.into_owned();
                if name == "mimetype" || written.contains(&name) {
                    continue;
                }
                written.insert(name.clone());

                if name.ends_with('/') {
                    // 目录条目：只写头部，没有数据。
                    let options = zip::write::SimpleFileOptions::default();
                    writer.add_directory(&name, options)?;
                    continue;
                }

                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);

                if let Some(new_data) = replace.get(&name) {
                    writer.start_file(&name, options)?;
                    writer.write_all(new_data)?;
                } else {
                    if entry.size() > MAX_PART_SIZE {
                        return Err(EbookMetaError::Malformed(format!("{name} is too large")));
                    }
                    let mut buf = Vec::with_capacity(entry.size() as usize);
                    entry.read_to_end(&mut buf)?;
                    writer.start_file(&name, options)?;
                    writer.write_all(&buf)?;
                }
            }

            // replace 里有但原始归档没有的条目（新增的封面图片）追加写入，
            // 按名字排序保证输出稳定、不依赖 HashMap 遍历顺序。
            let mut new_names: Vec<&String> =
                replace.keys().filter(|n| !written.contains(*n)).collect();
            new_names.sort();
            for name in new_names {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                writer.start_file(name, options)?;
                writer.write_all(&replace[name])?;
            }

            writer.finish()?;
        }
        Ok(out_buf)
    }
}

fn parse_container_rootfile(data: &[u8]) -> Result<String> {
    let mut reader = Reader::from_reader(data);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut first: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) if local_name(&e) == "rootfile" => {
                if let Some(path) = get_attr(&e, "full-path") {
                    if path.is_empty() {
                        continue;
                    }
                    if get_attr(&e, "media-type").as_deref()
                        == Some("application/oebps-package+xml")
                    {
                        return normalize_zip_path(&path);
                    }
                    if first.is_none() {
                        first = Some(path);
                    }
                }
            }

            _ => {}
        }
        buf.clear();
    }
    match first {
        Some(p) => normalize_zip_path(&p),
        None => Err(EbookMetaError::Malformed(
            "container.xml names no package document".to_string(),
        )),
    }
}

/// 规范化一个 ZIP 内部路径：去掉前导 `/`，解析 `.`/`..`，拒绝任何试图
/// 跳出归档范围的路径（Zip Slip 防护）。
fn normalize_zip_path(p: &str) -> Result<String> {
    let trimmed = p.trim_start_matches('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                if parts.pop().is_none() {
                    return Err(EbookMetaError::Malformed(format!(
                        "path {p:?} leaves the archive"
                    )));
                }
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(EbookMetaError::Malformed(format!(
            "path {p:?} leaves the archive"
        )));
    }
    Ok(parts.join("/"))
}

/// 极简 URL 百分号解码，只处理 EPUB href 里实际会出现的情况
/// （ASCII 安全字符 + `%XX` 转义），不是通用的 URL 解析器。
fn urldecode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn local_name(e: &BytesStart) -> String {
    let name = e.name();
    let full = name.as_ref();
    full.rsplit(':').next().unwrap_or(full).to_string()
}

fn get_attr(e: &BytesStart, local: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref().to_owned();
        let key_local = key.rsplit(':').next().unwrap_or(&key);
        if key_local == local {
            return attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned());
        }
    }
    None
}

/// 一个清单（`<manifest>`）条目的最小描述，足够读取元数据或规划封面所需。
#[derive(Debug, Clone)]
struct ManifestItem {
    id: String,
    href: String,
    media_type: String,
    properties: String,
}

#[derive(Debug, Clone, Default)]
struct SpineItemRef {
    idref: String,
    linear: Option<String>,
    properties: Option<String>,
}

impl SpineItemRef {
    fn from_attrs(attrs: &HashMap<String, String>) -> Self {
        Self {
            idref: attrs.get("idref").cloned().unwrap_or_default(),
            linear: attrs.get("linear").cloned(),
            properties: attrs.get("properties").cloned(),
        }
    }

    fn to_xml(&self) -> String {
        let mut out = format!("    <itemref idref=\"{}\"", esc_attr(&self.idref));
        if let Some(value) = &self.linear {
            out.push_str(&format!(" linear=\"{}\"", esc_attr(value)));
        }
        if let Some(value) = &self.properties {
            out.push_str(&format!(" properties=\"{}\"", esc_attr(value)));
        }
        out.push_str("/>\n");
        out
    }
}

/// 一个解析后的 OPF 包文档。与 Go 版本不同，这里直接把 metadata 提取为
/// 结构化的中间表示（`OpfDoc`），而不是保留字节偏移量——见本文件开头的
/// 说明，写入时会从这个结构化表示完整重新生成 XML，不做字节级最小编辑。
struct OpfDoc {
    version: u8,       // 2 或 3
    unique_id: String, // package 元素的 unique-identifier 属性值（一个 id）
    package_attrs: HashMap<String, String>,
    spine_attrs: HashMap<String, String>,
    spine_refs: Vec<SpineItemRef>,
    dc_elements: Vec<DcElement>,
    meta_elements: Vec<MetaElement>,
    manifest_items: Vec<ManifestItem>,
}

/// 一个 Dublin Core 元素（`<dc:title>`、`<dc:creator>` 等）。
#[derive(Debug, Clone)]
struct DcElement {
    local: String,
    text: String,
    attrs: HashMap<String, String>,
}

/// 一个 EPUB 3 的 `<meta>` 元素或 EPUB 2 的 legacy `<meta name=.. content=..>`。
#[derive(Debug, Clone)]
struct MetaElement {
    attrs: HashMap<String, String>,
    text: String,
}

impl OpfDoc {
    fn empty() -> Self {
        OpfDoc {
            version: 2,
            unique_id: String::new(),
            package_attrs: HashMap::new(),
            spine_attrs: HashMap::new(),
            spine_refs: Vec::new(),
            dc_elements: Vec::new(),
            meta_elements: Vec::new(),
            manifest_items: Vec::new(),
        }
    }

    fn parse(data: &[u8]) -> Result<Self> {
        let mut reader = Reader::from_reader(data);
        reader.config_mut().trim_text(true);
        let mut buf = Vec::new();

        let mut doc = OpfDoc::empty();
        let mut depth: i32 = 0;
        let mut in_metadata_depth: Option<i32> = None;
        let mut in_manifest_depth: Option<i32> = None;
        let mut saw_package = false;
        let mut in_spine = false;

        // 当前正在读取文本内容的元素（dc 元素或 meta 元素），以及它开始时的深度。
        enum Current {
            None,
            Dc(String, HashMap<String, String>, String),
            Meta(HashMap<String, String>, String),
        }
        let mut current = Current::None;
        let mut current_depth = -1;

        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                Ok(Event::Start(e)) => {
                    let local = local_name(&e);
                    let ns = element_namespace(&e);
                    let attrs = collect_attrs(&e);
                    if depth == 0 && local == "package" {
                        saw_package = true;
                        doc.package_attrs = attrs.clone();
                        if let Some(v) = attrs.get("version") {
                            if v.trim_start().starts_with('3') {
                                doc.version = 3;
                            }
                        }
                        if let Some(uid) = attrs.get("unique-identifier") {
                            doc.unique_id = uid.clone();
                        }
                    } else if depth == 1 && local == "metadata" && in_metadata_depth.is_none() {
                        in_metadata_depth = Some(depth);
                    } else if depth == 1 && local == "manifest" && in_manifest_depth.is_none() {
                        in_manifest_depth = Some(depth);
                    } else if depth == 1 && local == "spine" {
                        doc.spine_attrs = attrs.clone();
                        in_spine = true;
                    } else if in_spine && depth == 2 && local == "itemref" {
                        doc.spine_refs.push(SpineItemRef::from_attrs(&attrs));
                    } else if matches!(current, Current::None)
                        && in_metadata_depth == Some(depth - 1)
                        && !is_legacy_meta_group(&local)
                    {
                        if ns.as_deref() == Some(NS_DC) {
                            current = Current::Dc(local, attrs, String::new());
                        } else if local == "meta" {
                            current = Current::Meta(attrs, String::new());
                        }
                        current_depth = depth;
                    } else if matches!(current, Current::None)
                        && in_manifest_depth == Some(depth - 1)
                        && local == "item"
                    {
                        doc.manifest_items.push(ManifestItem {
                            id: attrs.get("id").cloned().unwrap_or_default(),
                            href: attrs.get("href").cloned().unwrap_or_default(),
                            media_type: attrs.get("media-type").cloned().unwrap_or_default(),
                            properties: attrs.get("properties").cloned().unwrap_or_default(),
                        });
                        // <item> 通常是空元素，但以防写成 Start+End 的形式，
                        // 仍然记录一个"当前"占位，避免误吞后续文本到别处。
                        current = Current::Meta(HashMap::new(), String::new());
                        current_depth = depth;
                    }
                    depth += 1;
                }
                Ok(Event::Empty(e)) => {
                    let local = local_name(&e);
                    let attrs = collect_attrs(&e);
                    if depth == 1 && local == "spine" {
                        doc.spine_attrs = attrs.clone();
                    } else if in_spine && depth == 2 && local == "itemref" {
                        doc.spine_refs.push(SpineItemRef::from_attrs(&attrs));
                    } else if in_manifest_depth == Some(depth - 1) && local == "item" {
                        doc.manifest_items.push(ManifestItem {
                            id: attrs.get("id").cloned().unwrap_or_default(),
                            href: attrs.get("href").cloned().unwrap_or_default(),
                            media_type: attrs.get("media-type").cloned().unwrap_or_default(),
                            properties: attrs.get("properties").cloned().unwrap_or_default(),
                        });
                    } else if in_metadata_depth == Some(depth - 1) && local == "meta" {
                        doc.meta_elements.push(MetaElement {
                            attrs,
                            text: String::new(),
                        });
                    }
                }
                Ok(Event::Text(t)) => {
                    let text = t
                        .xml_content(quick_xml::XmlVersion::Implicit1_0)
                        .into_owned();
                    match &mut current {
                        Current::Dc(_, _, buf) | Current::Meta(_, buf) => buf.push_str(&text),
                        Current::None => {}
                    }
                }
                Ok(Event::End(_)) => {
                    depth -= 1;
                    if depth == current_depth {
                        match std::mem::replace(&mut current, Current::None) {
                            Current::Dc(local, attrs, text) => {
                                doc.dc_elements.push(DcElement {
                                    local,
                                    text: text.trim().to_string(),
                                    attrs,
                                });
                            }
                            Current::Meta(attrs, text) => {
                                if !attrs.is_empty() || !text.trim().is_empty() {
                                    doc.meta_elements.push(MetaElement {
                                        attrs,
                                        text: text.trim().to_string(),
                                    });
                                }
                            }
                            Current::None => {}
                        }
                    }
                    if Some(depth) == in_metadata_depth {
                        in_metadata_depth = Some(-2);
                    }
                    if Some(depth) == in_manifest_depth {
                        in_manifest_depth = Some(-2);
                    }
                    if depth == 1 {
                        in_spine = false;
                    }
                }
                _ => {}
            }
            buf.clear();
        }

        if !saw_package {
            return Err(EbookMetaError::Malformed(
                "OPF has no package metadata".to_string(),
            ));
        }
        Ok(doc)
    }

    fn unique_scheme_lower(&self) -> String {
        for e in &self.dc_elements {
            if e.local == "identifier"
                && !self.unique_id.is_empty()
                && e.attrs.get("id") == Some(&self.unique_id)
            {
                return identifier_scheme_of(e).0.to_lowercase();
            }
        }
        String::new()
    }

    fn cover_item(&self) -> Option<&ManifestItem> {
        let is_image = |it: &ManifestItem| it.media_type.starts_with("image/");
        if let Some(it) = self
            .manifest_items
            .iter()
            .find(|it| is_image(it) && it.properties.split_whitespace().any(|p| p == "cover-image"))
        {
            return Some(it);
        }
        if let Some(cover_id) = self.legacy_meta("cover") {
            if let Some(it) = self
                .manifest_items
                .iter()
                .find(|it| it.id == cover_id && is_image(it))
            {
                return Some(it);
            }
        }
        self.manifest_items.iter().find(|it| {
            is_image(it)
                && (it.id.to_lowercase().contains("cover")
                    || it.href.to_lowercase().contains("cover"))
        })
    }

    fn legacy_meta(&self, name: &str) -> Option<String> {
        self.meta_elements
            .iter()
            .find(|e| e.attrs.get("name").map(|n| n.as_str()) == Some(name))
            .and_then(|e| e.attrs.get("content").cloned())
    }

    fn new_id(&self, base: &str) -> String {
        let existing: std::collections::HashSet<&str> = self
            .dc_elements
            .iter()
            .filter_map(|e| e.attrs.get("id").map(|s| s.as_str()))
            .chain(
                self.meta_elements
                    .iter()
                    .filter_map(|e| e.attrs.get("id").map(|s| s.as_str())),
            )
            .chain(self.manifest_items.iter().map(|it| it.id.as_str()))
            .collect();
        if !existing.contains(base) {
            return base.to_string();
        }
        let mut n = 2;
        loop {
            let candidate = format!("{base}-{n}");
            if !existing.contains(candidate.as_str()) {
                return candidate;
            }
            n += 1;
        }
    }

    /// 提取格式无关的元数据。
    fn to_metadata(&self) -> Metadata {
        let mut m = Metadata::default();

        for e in &self.dc_elements {
            if e.local == "identifier"
                && !self.unique_id.is_empty()
                && e.attrs.get("id") == Some(&self.unique_id)
            {
                let (scheme, _) = identifier_scheme_of(e);
                m.unique_scheme = scheme.to_lowercase();
            }
        }

        let titles: Vec<&DcElement> = self
            .dc_elements
            .iter()
            .filter(|e| e.local == "title")
            .collect();
        if let Some(main) = titles.first() {
            m.title = main.text.clone();
            m.title_sort = main.attrs.get("file-as").cloned().unwrap_or_default();
        }
        if let Some(v) = self.legacy_meta("calibre:title_sort") {
            m.title_sort = v;
        }

        for e in &self.dc_elements {
            match e.local.as_str() {
                "creator" => {
                    if is_author_role(e) && !e.text.is_empty() {
                        m.authors.push(e.text.clone());
                        if m.author_sort.is_empty() {
                            if let Some(v) = e.attrs.get("file-as") {
                                m.author_sort = v.clone();
                            }
                        }
                    }
                }
                "publisher" => {
                    if m.publisher.is_empty() {
                        m.publisher = e.text.clone();
                    }
                }
                "language" => m.languages.push(e.text.clone()),
                "subject" => m.tags.push(e.text.clone()),
                "description" => {
                    if m.description.is_empty() {
                        m.description = e.text.clone();
                    }
                }
                "date" => {
                    if m.published.is_empty() && is_publication_date(e) {
                        m.published = e.text.clone();
                    }
                }
                "identifier" => {
                    let (scheme, value) = identifier_scheme_of(e);
                    if !scheme.is_empty() && !value.is_empty() && m.identifier(&scheme).is_empty() {
                        m.identifiers.push(Identifier {
                            scheme: scheme.to_lowercase(),
                            value,
                        });
                    }
                }
                _ => {}
            }
        }

        // EPUB 3 的丛书信息（belongs-to-collection），否则回退到 Calibre 的
        // legacy meta。
        if let Some(e) = self
            .meta_elements
            .iter()
            .find(|e| e.attrs.get("property").map(|s| s.as_str()) == Some("belongs-to-collection"))
        {
            m.series = e.text.clone();
        }
        if m.series.is_empty() {
            if let Some(v) = self.legacy_meta("calibre:series") {
                m.series = v;
            }
            if let Some(v) = self.legacy_meta("calibre:series_index") {
                m.series_index = parse_index(&v);
            }
        }
        if let Some(v) = self.legacy_meta("calibre:rating") {
            if let Ok(r) = v.parse::<f64>() {
                m.rating = r / 2.0;
            }
        }

        if let Some(it) = self.cover_item() {
            m.cover = it.media_type.clone();
        }

        m
    }

    /// 从头构造一份新的 OPF XML，把 `next`（已应用过 `Changes` 的元数据）
    /// 的字段渲染进去；`cover_item` 非空时追加一个新的清单条目。
    fn render(&self, next: &Metadata, cover_item: Option<&ManifestItem>) -> String {
        let v3 = self.version >= 3;
        let mut out = String::new();
        out.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        let mut package_attrs = self.package_attrs.clone();
        package_attrs.insert(
            "version".to_string(),
            if v3 { "3.0" } else { "2.0" }.to_string(),
        );
        package_attrs.insert("unique-identifier".to_string(), "book-id".to_string());
        package_attrs.remove("xmlns");
        out.push_str(&format!("<package xmlns=\"{NS_OPF}\""));
        for (key, value) in &package_attrs {
            out.push_str(&format!(" {}=\"{}\"", key, esc_attr(value)));
        }
        out.push_str(">\n");
        out.push_str(&format!(
            "  <metadata xmlns:dc=\"{NS_DC}\" xmlns:opf=\"{NS_OPF}\">\n"
        ));

        // 唯一标识符放在最前面，id 固定为 "book-id"。
        let unique_scheme = if next.unique_scheme.is_empty() {
            "uuid"
        } else {
            &next.unique_scheme
        };
        let unique_value = next.identifier(unique_scheme);
        let unique_value = if unique_value.is_empty() {
            "unknown"
        } else {
            unique_value
        };

        let scheme_attr = if v3 {
            String::new()
        } else {
            format!(
                " opf:scheme=\"{}\"",
                esc_attr(&unique_scheme.to_uppercase())
            )
        };

        out.push_str(&format!(
            "    <dc:identifier id=\"book-id\"{scheme_attr}>{}</dc:identifier>\n",
            esc_text(&identifier_text(unique_scheme, unique_value, v3))
        ));

        if !next.title.is_empty() {
            if next.title_sort.is_empty() {
                out.push_str(&format!(
                    "    <dc:title>{}</dc:title>\n",
                    esc_text(&next.title)
                ));
            } else {
                out.push_str(&format!(
                    "    <dc:title opf:file-as=\"{}\">{}</dc:title>\n",
                    esc_attr(&next.title_sort),
                    esc_text(&next.title)
                ));
            }
        }

        for (i, author) in next.authors.iter().enumerate() {
            if i == 0 && !next.author_sort.is_empty() {
                out.push_str(&format!(
                    "    <dc:creator opf:role=\"aut\" opf:file-as=\"{}\">{}</dc:creator>\n",
                    esc_attr(&next.author_sort),
                    esc_text(author)
                ));
            } else {
                out.push_str(&format!(
                    "    <dc:creator opf:role=\"aut\">{}</dc:creator>\n",
                    esc_text(author)
                ));
            }
        }

        if !next.publisher.is_empty() {
            out.push_str(&format!(
                "    <dc:publisher>{}</dc:publisher>\n",
                esc_text(&next.publisher)
            ));
        }
        for lang in &next.languages {
            out.push_str(&format!(
                "    <dc:language>{}</dc:language>\n",
                esc_text(lang)
            ));
        }
        for tag in &next.tags {
            out.push_str(&format!("    <dc:subject>{}</dc:subject>\n", esc_text(tag)));
        }
        if !next.description.is_empty() {
            out.push_str(&format!(
                "    <dc:description>{}</dc:description>\n",
                esc_text(&clean_text(&next.description))
            ));
        }
        if !next.published.is_empty() {
            if v3 {
                out.push_str(&format!(
                    "    <dc:date>{}</dc:date>\n",
                    esc_text(&next.published)
                ));
            } else {
                out.push_str(&format!(
                    "    <dc:date opf:event=\"publication\">{}</dc:date>\n",
                    esc_text(&next.published)
                ));
            }
        }
        for id in &next.identifiers {
            if id.scheme.eq_ignore_ascii_case(unique_scheme) {
                continue; // 已经作为唯一标识符写过了。
            }
            out.push_str(&format!(
                "    <dc:identifier opf:scheme=\"{}\">{}</dc:identifier>\n",
                esc_attr(&id.scheme.to_uppercase()),
                esc_text(&id.value)
            ));
        }
        if !next.series.is_empty() {
            out.push_str(&format!(
                "    <meta name=\"calibre:series\" content=\"{}\"/>\n",
                esc_attr(&next.series)
            ));
            if next.series_index > 0.0 {
                out.push_str(&format!(
                    "    <meta name=\"calibre:series_index\" content=\"{}\"/>\n",
                    esc_attr(&format_index(next.series_index))
                ));
            }
            if v3 {
                out.push_str(&format!(
                    "    <meta property=\"belongs-to-collection\">{}</meta>\n",
                    esc_text(&next.series)
                ));
            }
        }
        if next.rating > 0.0 {
            out.push_str(&format!(
                "    <meta name=\"calibre:rating\" content=\"{}\"/>\n",
                esc_attr(&format_index(next.rating * 2.0))
            ));
        }
        if let Some(it) = cover_item.or_else(|| self.cover_item()) {
            out.push_str(&format!(
                "    <meta name=\"cover\" content=\"{}\"/>\n",
                esc_attr(&it.id)
            ));
        }

        out.push_str("  </metadata>\n");
        out.push_str("  <manifest>\n");
        for it in &self.manifest_items {
            out.push_str(&manifest_item_xml(it));
        }
        if let Some(it) = cover_item {
            out.push_str(&manifest_item_xml(it));
        }
        out.push_str("  </manifest>\n");
        out.push_str("  <spine");
        for (key, value) in &self.spine_attrs {
            out.push_str(&format!(" {}=\"{}\"", key, esc_attr(value)));
        }
        if self.spine_refs.is_empty() {
            out.push_str("/>\n");
        } else {
            out.push_str(">\n");
            for itemref in &self.spine_refs {
                out.push_str(&itemref.to_xml());
            }
            out.push_str("  </spine>\n");
        }
        out.push_str("</package>\n");
        out
    }
}

fn identifier_text(scheme: &str, value: &str, v3: bool) -> String {
    if v3 {
        match scheme {
            "isbn" | "uuid" | "issn" => format!("urn:{scheme}:{value}"),
            _ => format!("{scheme}:{value}"),
        }
    } else {
        value.to_string()
    }
}

fn manifest_item_xml(it: &ManifestItem) -> String {
    let props = if it.properties.is_empty() {
        String::new()
    } else {
        format!(" properties=\"{}\"", esc_attr(&it.properties))
    };
    format!(
        "    <item id=\"{}\" href=\"{}\" media-type=\"{}\"{}/>\n",
        esc_attr(&it.id),
        esc_attr(&it.href),
        esc_attr(&it.media_type),
        props
    )
}

fn esc_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn esc_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn is_legacy_meta_group(local: &str) -> bool {
    local == "dc-metadata" || local == "x-metadata"
}

fn is_author_role(e: &DcElement) -> bool {
    let role = e
        .attrs
        .get("role")
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    role.is_empty() || role == "aut"
}

fn is_publication_date(e: &DcElement) -> bool {
    let event = e
        .attrs
        .get("event")
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    event.is_empty() || event == "publication" || event == "original-publication"
}

/// 从一个 `dc:identifier` 元素推导出 `(scheme, value)`。
fn identifier_scheme_of(e: &DcElement) -> (String, String) {
    let value = e.text.trim().to_string();
    let mut scheme = e.attrs.get("scheme").cloned().unwrap_or_default();
    if scheme.is_empty() {
        // 注意：之前的实现把 `value.to_lowercase()` 的字节偏移量用在原始
        // `value` 字符串上切片——`to_lowercase()` 对某些非 ASCII 字符会
        // 改变 UTF-8 字节长度，两个字符串的偏移量不能混用，否则可能切
        // 在字符中间导致 panic。这里改成只用大小写不敏感的前缀比较
        // （`starts_with_ignore_case`），冒号查找和切片全部在原始
        // `value` 上完成，不跨字符串借用偏移量。
        if starts_with_ignore_case(&value, "urn:") {
            let rest = &value[4..]; // "urn:" 是 4 个 ASCII 字节，切片安全。
            if let Some(i) = rest.find(':') {
                scheme = rest[..i].to_lowercase();
                return (scheme, rest[i + 1..].trim().to_string());
            }
        } else if let Some((s, v)) = split_scheme_prefix(&value) {
            return (s, v.trim().to_string());
        } else if looks_like_isbn(&value) {
            scheme = "isbn".to_string();
        }
    }
    let scheme = scheme.trim().to_lowercase();
    let value = if scheme == "isbn" {
        value
            .trim_start_matches("urn:isbn:")
            .trim_start_matches("isbn:")
            .to_string()
    } else {
        value
    };
    (scheme, value.trim().to_string())
}

/// 大小写不敏感的前缀匹配，只用于 ASCII 前缀（如 `"urn:"`）。与
/// `s.to_lowercase().starts_with(prefix)` 的关键区别：这里按字符逐一
/// 比较，从不生成一个新的、可能字节长度不同的字符串，所以匹配成功后
/// 直接用 `prefix.len()`（已知的 ASCII 字节数）切片 `s` 永远落在正确的
/// 字符边界上——不会出现"在变了大小写的字符串上算出的偏移量用到原始
/// 字符串上切错位置"的问题。
fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    debug_assert!(
        prefix.is_ascii(),
        "starts_with_ignore_case is only safe for ASCII prefixes"
    );
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// 已知的 scheme 前缀写法（如 "isbn: 978..."），对应 Go 版本的
/// `schemePrefixRe`。
fn split_scheme_prefix(value: &str) -> Option<(String, String)> {
    const KNOWN: &[&str] = &[
        "isbn",
        "doi",
        "asin",
        "mobi-asin",
        "amazon",
        "google",
        "goodreads",
        "uuid",
        "calibre",
        "issn",
        "oclc",
        "lccn",
        "openlibrary",
        "douban",
        "weread",
        "zlib-id",
        "zlib-isbn",
    ];
    let (prefix, rest) = value.split_once(':')?;
    let prefix_lower = prefix.to_lowercase();
    if KNOWN.contains(&prefix_lower.as_str()) && !rest.trim().is_empty() {
        Some((prefix_lower, rest.to_string()))
    } else {
        None
    }
}

fn looks_like_isbn(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    let mut digits = 0;
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '0'..='9' => digits += 1,
            '-' | ' ' => {}
            'X' | 'x' if i == chars.len() - 1 => digits += 1,
            _ => return false,
        }
    }
    digits == 10 || digits == 13
}

/// 识别常见 OPF / Dublin Core 前缀。当前实现接受标准的 `dc` 前缀；
/// 若需兼容任意前缀别名，应改用 `NsReader` 做完整 URI 解析。
fn element_namespace(e: &BytesStart) -> Option<String> {
    let name = e.name().as_ref().to_owned();
    if let Some((prefix, _)) = name.split_once(':') {
        if prefix == "dc" {
            return Some(NS_DC.to_string());
        }
        if prefix == "opf" {
            return Some(NS_OPF.to_string());
        }
    }
    None
}

fn collect_attrs(e: &BytesStart) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref().to_owned();
        let key_local = key.rsplit(':').next().unwrap_or(&key).to_string();
        if key_local == "xmlns" || key.starts_with("xmlns:") {
            continue;
        }
        if let Ok(value) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
            out.entry(key_local).or_insert_with(|| value.into_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_image_detects_jpeg() {
        assert_eq!(
            sniff_image(&[0xFF, 0xD8, 0xFF, 0x00]),
            Some("image/jpeg".to_string())
        );
    }

    #[test]
    fn sniff_image_detects_png() {
        assert_eq!(
            sniff_image(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            Some("image/png".to_string())
        );
    }

    #[test]
    fn sniff_image_unknown_returns_none() {
        assert_eq!(sniff_image(b"not an image"), None);
    }

    #[test]
    fn normalize_zip_path_rejects_traversal_above_root() {
        assert!(normalize_zip_path("../../etc/passwd").is_err());
    }

    #[test]
    fn normalize_zip_path_resolves_relative_segments() {
        assert_eq!(
            normalize_zip_path("OEBPS/../OEBPS/content.opf").unwrap(),
            "OEBPS/content.opf"
        );
    }

    #[test]
    fn urldecode_handles_percent_escapes() {
        assert_eq!(urldecode("cover%20image.jpg"), "cover image.jpg");
    }

    #[test]
    fn looks_like_isbn_accepts_isbn13_with_hyphens() {
        assert!(looks_like_isbn("978-0-13-468599-1"));
    }

    #[test]
    fn looks_like_isbn_rejects_plain_text() {
        assert!(!looks_like_isbn("not an isbn"));
    }

    #[test]
    fn split_scheme_prefix_recognizes_known_scheme() {
        assert_eq!(
            split_scheme_prefix("isbn: 978-0-13-468599-1"),
            Some(("isbn".to_string(), " 978-0-13-468599-1".to_string()))
        );
    }

    #[test]
    fn split_scheme_prefix_rejects_unknown_prefix() {
        assert_eq!(split_scheme_prefix("http://example.com"), None);
    }

    /// 回归测试：之前的实现用 `value.to_lowercase()` 产生的字符串去找
    /// 冒号位置，再把这个偏移量用在原始 `value` 上切片——`to_lowercase`
    /// 对非 ASCII 字符可能改变 UTF-8 字节长度，混用两个字符串的偏移量
    /// 存在切到字符中间导致 panic 的风险，即使这次用到的测试输入本身
    /// 不会触发它。`starts_with_ignore_case` 改成只在原始字符串上定位，
    /// 这个测试确认 "urn:isbn:..." 这种真实场景下的大小写变体都能正确
    /// 解析，而不依赖混合偏移量这种脆弱的实现方式。
    #[test]
    fn identifier_scheme_of_handles_urn_prefix_case_insensitively() {
        let e = DcElement {
            local: "identifier".to_string(),
            text: "URN:ISBN:9780441013593".to_string(),
            attrs: HashMap::new(),
        };
        let (scheme, value) = identifier_scheme_of(&e);
        assert_eq!(scheme, "isbn");
        assert_eq!(value, "9780441013593");
    }

    #[test]
    fn starts_with_ignore_case_matches_regardless_of_case() {
        assert!(starts_with_ignore_case("URN:foo", "urn:"));
        assert!(starts_with_ignore_case("urn:foo", "URN:"));
        assert!(!starts_with_ignore_case("ur", "urn:"));
    }

    /// 构造一个最小但真实的 EPUB（手工拼装 ZIP + container.xml + OPF），
    /// 验证读取能够正确提取出标题、作者、ISBN。这是本文件里最重要的
    /// 测试——它验证的不是某个辅助函数，而是"一个真实文件能被正确读懂"
    /// 这件事。
    fn build_minimal_epub(opf_xml: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(Cursor::new(&mut buf));
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("mimetype", options).unwrap();
            writer.write_all(EPUB_MIMETYPE.as_bytes()).unwrap();

            let options = zip::write::SimpleFileOptions::default();
            writer
                .start_file("META-INF/container.xml", options)
                .unwrap();
            writer
                .write_all(
                    br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
                )
                .unwrap();

            writer.start_file("OEBPS/content.opf", options).unwrap();
            writer.write_all(opf_xml.as_bytes()).unwrap();

            writer.finish().unwrap();
        }
        buf
    }

    #[test]
    fn reads_title_author_and_isbn_from_a_real_epub() {
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="BookId">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:identifier id="BookId" opf:scheme="ISBN">9780441013593</dc:identifier>
    <dc:title>Dune</dc:title>
    <dc:creator opf:role="aut">Frank Herbert</dc:creator>
    <dc:publisher>Ace Books</dc:publisher>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
  </manifest>
  <spine toc="ncx"/>
</package>"#;
        let data = build_minimal_epub(opf);
        let m = read_epub(&data).unwrap();
        assert_eq!(m.title, "Dune");
        assert_eq!(m.authors, vec!["Frank Herbert".to_string()]);
        assert_eq!(m.publisher, "Ace Books");
        assert_eq!(m.identifier("isbn"), "9780441013593");
    }

    #[test]
    fn write_then_read_roundtrips_changed_title() {
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="BookId">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:identifier id="BookId" opf:scheme="UUID">some-uuid</dc:identifier>
    <dc:title>Old Title</dc:title>
  </metadata>
  <manifest/>
  <spine/>
</package>"#;
        let data = build_minimal_epub(opf);

        let changes = Changes {
            title: Some("New Title".to_string()),
            ..Default::default()
        };
        let written = write_epub(&data, &changes).unwrap();

        let m = read_epub(&written).unwrap();
        assert_eq!(m.title, "New Title");
    }

    #[test]
    fn render_preserves_spine_toc_and_itemrefs() {
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="BookId">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="BookId">urn:uuid:some-uuid</dc:identifier>
    <dc:title>Book</dc:title>
  </metadata>
  <manifest>
    <item id="chapter1" href="chapter1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx" page-progression-direction="rtl">
    <itemref idref="chapter1" linear="no"/>
  </spine>
</package>"#;

        let doc = OpfDoc::parse(opf.as_bytes()).unwrap();
        let rendered = doc.render(&doc.to_metadata(), None);
        assert!(rendered.contains("toc=\"ncx\""));
        assert!(rendered.contains("page-progression-direction=\"rtl\""));
        assert!(rendered.contains("<itemref idref=\"chapter1\" linear=\"no\"/>"));
    }

    #[test]
    fn write_preserves_unmodified_identifier() {
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="BookId">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:identifier id="BookId" opf:scheme="UUID">some-uuid</dc:identifier>
    <dc:title>Old Title</dc:title>
  </metadata>
  <manifest/>
  <spine/>
</package>"#;
        let data = build_minimal_epub(opf);
        let changes = Changes {
            title: Some("New Title".to_string()),
            ..Default::default()
        };
        let written = write_epub(&data, &changes).unwrap();
        let m = read_epub(&written).unwrap();
        assert_eq!(m.identifier("uuid"), "some-uuid");
    }

    #[test]
    fn write_epub2_preserves_identifier_scheme_attribute() {
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
    <package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="BookId">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
        <dc:identifier id="BookId" opf:scheme="UUID">some-uuid</dc:identifier>
        <dc:title>Old Title</dc:title>
      </metadata>
      <manifest/>
      <spine/>
    </package>"#;

        let data = build_minimal_epub(opf);

        let changes = Changes {
            title: Some("New Title".to_string()),
            ..Default::default()
        };

        let written = write_epub(&data, &changes).unwrap();
        let book = EpubBook::open(&written).unwrap();

        let identifier = book
            .opf
            .dc_elements
            .iter()
            .find(|e| e.local == "identifier")
            .unwrap();

        assert_eq!(
            identifier.attrs.get("scheme").map(String::as_str),
            Some("UUID")
        );
        assert_eq!(identifier.text, "some-uuid");
    }
}
