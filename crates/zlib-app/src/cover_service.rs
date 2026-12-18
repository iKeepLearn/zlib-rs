//! 封面用例：取回字节 → 受限解码 → 磁盘缓存。对应 Go 版本 `zlib/cover.go` 的解码和缓存部分
//! （网络部分在 `zlib-eapi::cover`）。
//!
//! 封面是**不可信数据**：它来自镜像站返回的 URL，字节由任意 CDN 提供。所以：
//! - 解码前先读尺寸、超限就拒绝，**不能**先解码再看大小——一个几百字节的 PNG
//!   头可以声称自己是 6 万 × 6 万像素，解码时会吃光内存（解压炸弹）；
//! - 只开 jpeg / png / webp / gif 四种解码器（见工作区 `Cargo.toml`），格式越少攻击面越小；
//! - 缓存文件每次读出来都要重新校验，坏文件直接删除，不信任磁盘上的内容。

use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use sha2::{Digest, Sha256};
use zlib_eapi::cover::resolve_cover_url;
use zlib_eapi::{CoverError, MAX_COVER_BYTES};

use crate::session::Session;

/// 单边最大像素。
const MAX_DIMENSION: u32 = 4096;
/// 总像素上限（约 4 百万，RGBA 解码后 16 MB）。
const MAX_PIXELS: u64 = 4_000_000;
/// 解码时允许分配的内存上限，给解码器自己的限制再加一道保险。
const MAX_DECODE_ALLOC: u64 = 64 << 20;

const CACHE_MAX_FILES: usize = 300;
const CACHE_MAX_BYTES: u64 = 96 << 20;
/// 写到一半崩溃遗留的临时文件，超过这个时间就当垃圾清掉。
const STALE_PART_AGE: Duration = Duration::from_secs(600);

/// 受限解码。拒绝：格式不认识、损坏、尺寸或像素数超限。
pub fn decode_cover(bytes: &[u8]) -> Result<DynamicImage, CoverError> {
    if bytes.is_empty() || bytes.len() > MAX_COVER_BYTES {
        return Err(CoverError::BadImage);
    }
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| CoverError::BadImage)?;
    // `into_decoder` 只解析头部，不解码像素：先拿尺寸再决定要不要继续。
    let mut decoder = reader.into_decoder().map_err(|_| CoverError::BadImage)?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || w > MAX_DIMENSION
        || h > MAX_DIMENSION
        || u64::from(w) * u64::from(h) > MAX_PIXELS
    {
        return Err(CoverError::BadImage);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    decoder
        .set_limits(limits)
        .map_err(|_| CoverError::BadImage)?;
    DynamicImage::from_decoder(decoder).map_err(|_| CoverError::BadImage)
}

/// 磁盘上的封面字节缓存。键是**完整解析后的 URL** 的 SHA-256，所以文件名里不会出现 URL
/// 的任何内容（没有路径穿越，也不会泄漏看过什么书）。
#[derive(Debug, Clone)]
pub struct CoverCache {
    dir: PathBuf,
    max_files: usize,
    max_bytes: u64,
}

impl CoverCache {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            max_files: CACHE_MAX_FILES,
            max_bytes: CACHE_MAX_BYTES,
        }
    }

    /// 默认位置：系统缓存目录下的 `zlib/covers`。取不到缓存目录（极少见）时不缓存。
    pub fn default_location() -> Option<Self> {
        dirs::cache_dir().map(|d| Self::new(d.join("zlib").join("covers")))
    }

    fn path_for(&self, url: &str) -> PathBuf {
        let digest = Sha256::digest(url.as_bytes());
        let mut name = String::with_capacity(68);
        for byte in digest {
            name.push_str(&format!("{byte:02x}"));
        }
        name.push_str(".img");
        self.dir.join(name)
    }

    /// 读缓存。过大的文件当作不存在；命中时刷新修改时间，让最近用过的不被淘汰。
    pub fn get(&self, url: &str) -> Option<Vec<u8>> {
        let path = self.path_for(url);
        let meta = fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_COVER_BYTES as u64 {
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        // 刷新失败（只读文件系统等）不影响读取本身。
        if let Ok(file) = fs::OpenOptions::new().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(bytes)
    }

    pub fn remove(&self, url: &str) {
        let _ = fs::remove_file(self.path_for(url));
    }

    /// 写缓存：先写临时文件再改名，读的人永远看不到写了一半的文件。
    /// 任何失败都静默放弃——缓存只是优化，不该让取封面这件事因此失败。
    pub fn put(&self, url: &str, bytes: &[u8]) {
        if bytes.len() > MAX_COVER_BYTES || self.write_atomically(url, bytes).is_err() {
            return;
        }
        self.prune();
    }

    fn write_atomically(&self, url: &str, bytes: &[u8]) -> std::io::Result<()> {
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
        dir.create(&self.dir)?;

        // 临时文件名带进程号和纳秒时间：两个进程 / 任务同时写同一个封面也不会互相踩。
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let tmp = self
            .dir
            .join(format!(".cover-{}-{nanos}.part", std::process::id()));
        let result = (|| {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&tmp, self.path_for(url))
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// 超出文件数或总大小上限时，从最久没用过的开始删。
    fn prune(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".part") {
                // 崩溃遗留的临时文件。太新的可能正被别的写入者使用，不动。
                if now
                    .duration_since(modified)
                    .is_ok_and(|age| age > STALE_PART_AGE)
                {
                    let _ = fs::remove_file(&path);
                }
            } else if name.ends_with(".img") {
                files.push((modified, meta.len(), path));
            }
        }
        files.sort_by_key(|(modified, _, _)| *modified);
        let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
        let mut count = files.len();
        for (_, size, path) in files {
            if count <= self.max_files && total <= self.max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                count -= 1;
                total = total.saturating_sub(size);
            }
        }
    }

    #[cfg(test)]
    fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

pub struct CoverService;

impl CoverService {
    /// 加载一张封面：先看磁盘缓存，没有再下载；只有成功解码的字节才会写进缓存。
    ///
    /// 解码和磁盘读写都放到阻塞线程池：一张 4 MP 的图解码要几十毫秒，
    /// 不能占着异步运行时的工作线程。
    pub async fn load(
        session: &Session,
        cache: Option<&CoverCache>,
        raw: &str,
    ) -> Result<DynamicImage, CoverError> {
        // 缓存键用解析后的绝对 URL：同一个相对路径在不同镜像下是不同的图。
        let url = resolve_cover_url(session.domain(), raw)?;
        let key = url.as_str().to_string();

        if let Some(cache) = cache {
            let (cache, key) = (cache.clone(), key.clone());
            let hit = tokio::task::spawn_blocking(move || {
                let bytes = cache.get(&key)?;
                match decode_cover(&bytes) {
                    Ok(image) => Some(image),
                    Err(_) => {
                        // 缓存里的坏文件：删掉，下面重新下载。
                        cache.remove(&key);
                        None
                    }
                }
            })
            .await
            .ok()
            .flatten();
            if let Some(image) = hit {
                return Ok(image);
            }
        }

        let bytes = session.client().fetch_cover(raw).await?;
        let cache = cache.cloned();
        tokio::task::spawn_blocking(move || {
            let image = decode_cover(&bytes)?;
            if let Some(cache) = cache {
                cache.put(&key, &bytes);
            }
            Ok(image)
        })
        .await
        .map_err(|_| CoverError::BadImage)?
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use image::ImageFormat;

    use super::*;

    fn encode(w: u32, h: u32, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(w, h)
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        encode(w, h, ImageFormat::Png)
    }

    // ---- 解码 ----

    #[test]
    fn common_cover_formats_decode_with_their_real_dimensions() {
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Gif] {
            let image =
                decode_cover(&encode(40, 60, format)).unwrap_or_else(|e| panic!("{format:?}: {e}"));
            assert_eq!((image.width(), image.height()), (40, 60), "{format:?}");
        }
    }

    #[test]
    fn garbage_empty_and_truncated_input_is_rejected_not_panicked_on() {
        assert_eq!(decode_cover(b"").unwrap_err(), CoverError::BadImage);
        assert_eq!(
            decode_cover(b"<html>not an image</html>").unwrap_err(),
            CoverError::BadImage
        );
        // 截断的 PNG：头部合法但数据不完整。
        let full = png(64, 64);
        assert!(decode_cover(&full[..full.len() / 2]).is_err());
    }

    #[test]
    fn oversized_dimensions_are_rejected_before_any_pixel_is_decoded() {
        // 5000 x 1 的 PNG 只有几十字节，但单边超过 4096。
        assert_eq!(
            decode_cover(&png(5000, 1)).unwrap_err(),
            CoverError::BadImage
        );
        assert_eq!(
            decode_cover(&png(1, 5000)).unwrap_err(),
            CoverError::BadImage
        );
        // 恰好等于上限的单边允许。
        assert!(decode_cover(&png(4096, 1)).is_ok());
    }

    /// PNG 用的 CRC-32（多项式 0xEDB88320）。测试里手写一个，免得为此加依赖。
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn a_tiny_file_claiming_a_huge_image_is_rejected_before_any_pixel_is_allocated() {
        // 解压炸弹：改写一个合法 PNG 的 IHDR，让它声称是 60000 x 60000。文件只有几十字节，
        // 如果先解码再检查，就会先去分配几十 GB。
        //
        // 注意：这里有两层防护——我们自己读头部尺寸做的检查，和解码器的 `Limits`（单边与内存上限）。
        // 它们对这种输入是重叠的，所以这个测试验证的是"结果"（被拒绝、没有去分配内存），
        // 不单独证明哪一层生效；总像素数的上限只有第一层在管，由下面的
        // `total_pixel_count_is_capped...` 单独钉住。
        let mut bomb = png(2, 2);
        bomb[16..20].copy_from_slice(&60_000u32.to_be_bytes()); // IHDR 宽
        bomb[20..24].copy_from_slice(&60_000u32.to_be_bytes()); // IHDR 高
        // 重算 IHDR 的 CRC（覆盖块类型 + 数据，共 17 字节）。不重算的话解码器会因为 CRC 错误
        // 而拒绝，测试就验证不到"只靠头部尺寸拒绝"这件事。
        let crc = crc32(&bomb[12..29]);
        bomb[29..33].copy_from_slice(&crc.to_be_bytes());
        assert!(bomb.len() < 200);

        // 前提：解码器确实认为这是一个合法的、6 万 x 6 万的 PNG 头。
        let decoder = ImageReader::new(Cursor::new(&bomb[..]))
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .expect("the forged header must parse, otherwise this test proves nothing");
        assert_eq!(decoder.dimensions(), (60_000, 60_000));

        assert_eq!(decode_cover(&bomb).unwrap_err(), CoverError::BadImage);
    }

    #[test]
    fn total_pixel_count_is_capped_even_when_each_side_is_allowed() {
        // 3000 x 2000 = 6 MP：单边都不超 4096，但总像素超过 4 MP。
        assert_eq!(
            decode_cover(&png(3000, 2000)).unwrap_err(),
            CoverError::BadImage
        );
        assert!(decode_cover(&png(2000, 2000)).is_ok()); // 恰好 4 MP
    }

    #[test]
    fn input_larger_than_the_byte_cap_is_rejected_without_parsing() {
        let mut huge = png(8, 8);
        huge.resize(MAX_COVER_BYTES + 1, 0);
        assert_eq!(decode_cover(&huge).unwrap_err(), CoverError::BadImage);
    }

    // ---- 缓存 ----

    fn cache(max_files: usize, max_bytes: u64) -> (tempfile::TempDir, CoverCache) {
        let tmp = tempfile::tempdir().unwrap();
        let cache = CoverCache {
            dir: tmp.path().join("covers"),
            max_files,
            max_bytes,
        };
        (tmp, cache)
    }

    fn set_age(cache: &CoverCache, url: &str, age_secs: u64) {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(cache.path_for(url))
            .unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
    }

    #[test]
    fn cache_roundtrips_bytes_and_misses_for_unknown_urls() {
        let (_tmp, cache) = cache(10, u64::MAX);
        assert_eq!(cache.get("https://cdn.example/a.jpg"), None);
        cache.put("https://cdn.example/a.jpg", b"AAA");
        assert_eq!(
            cache.get("https://cdn.example/a.jpg").as_deref(),
            Some(&b"AAA"[..])
        );
        assert_eq!(cache.get("https://cdn.example/b.jpg"), None);
    }

    #[test]
    fn cache_file_names_reveal_nothing_about_the_url_and_cannot_escape_the_directory() {
        let (_tmp, cache) = cache(10, u64::MAX);
        let nasty = "https://cdn.example/../../etc/passwd?x=../../y";
        cache.put(nasty, b"x");
        let names: Vec<String> = fs::read_dir(cache.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        let name = &names[0];
        // 64 位十六进制 + ".img"：没有 URL 内容，也没有路径分隔符。
        assert!(name.ends_with(".img") && name.len() == 64 + 4, "{name}");
        assert!(name[..64].chars().all(|c| c.is_ascii_hexdigit()), "{name}");
    }

    #[test]
    fn cache_ignores_entries_over_the_size_cap_and_refuses_to_store_them() {
        let (_tmp, cache) = cache(10, u64::MAX);
        cache.put("https://cdn.example/big", &vec![0u8; MAX_COVER_BYTES + 1]);
        assert_eq!(cache.get("https://cdn.example/big"), None);
        // 磁盘上被别人塞进了一个超大文件：读取时同样当作不存在，不会把它读进内存。
        fs::create_dir_all(cache.dir()).unwrap();
        fs::write(
            cache.path_for("https://cdn.example/planted"),
            vec![0u8; MAX_COVER_BYTES + 1],
        )
        .unwrap();
        assert_eq!(cache.get("https://cdn.example/planted"), None);
    }

    #[test]
    fn pruning_by_file_count_removes_the_least_recently_used_first() {
        let (_tmp, cache) = cache(3, u64::MAX);
        for (i, url) in ["u1", "u2", "u3"].into_iter().enumerate() {
            cache.put(url, b"x");
            set_age(&cache, url, 1000 - 100 * i as u64); // u1 最旧，u3 最新
        }
        // 读一次 u1：它应该被刷新为"刚用过"，不再是最旧的。
        assert!(cache.get("u1").is_some());
        cache.put("u4", b"x"); // 超出上限，触发淘汰

        assert!(
            cache.get("u1").is_some(),
            "recently read entry must survive"
        );
        assert!(
            cache.get("u2").is_none(),
            "least recently used entry must go"
        );
        assert!(cache.get("u3").is_some());
        assert!(cache.get("u4").is_some());
    }

    #[test]
    fn pruning_by_total_size_removes_old_entries_until_under_the_cap() {
        let (_tmp, cache) = cache(100, 25);
        for (i, url) in ["a", "b", "c"].into_iter().enumerate() {
            cache.put(url, &[0u8; 10]);
            set_age(&cache, url, 1000 - 100 * i as u64);
        }
        cache.put("d", &[0u8; 10]); // 总共 40 字节 > 25：要删到 ≤ 25
        let left: Vec<&str> = ["a", "b", "c", "d"]
            .into_iter()
            .filter(|u| cache.get(u).is_some())
            .collect();
        assert_eq!(left, ["c", "d"], "oldest entries are evicted first");
    }

    #[test]
    fn stale_temp_files_are_cleaned_up_but_fresh_ones_are_left_alone() {
        let (_tmp, cache) = cache(10, u64::MAX);
        fs::create_dir_all(cache.dir()).unwrap();
        let stale = cache.dir().join(".cover-1-1.part");
        let fresh = cache.dir().join(".cover-2-2.part");
        fs::write(&stale, b"x").unwrap();
        fs::write(&fresh, b"x").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(SystemTime::now() - STALE_PART_AGE - Duration::from_secs(60))
            .unwrap();

        cache.put("https://cdn.example/a", b"x"); // 触发 prune
        assert!(!stale.exists(), "crash leftovers must be removed");
        assert!(
            fresh.exists(),
            "a possibly in-use temp file must not be touched"
        );
    }

    #[test]
    fn a_successful_put_leaves_no_temp_file_behind() {
        let (_tmp, cache) = cache(10, u64::MAX);
        cache.put("https://cdn.example/a", b"x");
        let leftovers = fs::read_dir(cache.dir())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".part")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[cfg(unix)]
    #[test]
    fn the_cache_directory_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, cache) = cache(10, u64::MAX);
        cache.put("https://cdn.example/a", b"x");
        let mode = fs::metadata(cache.dir()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "cached covers reveal reading habits");
    }

    // ---- load：只测不需要网络的路径 ----

    fn client() -> Session {
        Session::for_tests()
    }

    #[tokio::test]
    async fn a_cache_hit_is_served_without_touching_the_network() {
        let (_tmp, cache) = cache(10, u64::MAX);
        // 键是解析后的绝对 URL。主机用 `.invalid`：就算代码错走了网络，也只会得到解析失败，
        // 而不是悄悄取到真图，测试能暴露问题。
        let url = "https://cover.invalid/covers/1.png";
        cache.put(url, &png(30, 45));

        let image = CoverService::load(&client(), Some(&cache), url)
            .await
            .unwrap();
        assert_eq!((image.width(), image.height()), (30, 45));
    }

    #[tokio::test]
    async fn a_corrupt_cache_entry_is_deleted_and_the_cover_is_refetched() {
        let (_tmp, cache) = cache(10, u64::MAX);
        let url = "https://cover.invalid/covers/2.png";
        cache.put(url, b"this is not an image");

        // 重新下载会失败（`.invalid` 域名解析不出来），但坏文件必须已经被清掉，
        // 否则它会一直占着这个键、每次都先失败一遍。
        let err = CoverService::load(&client(), Some(&cache), url)
            .await
            .unwrap_err();
        assert_eq!(err, CoverError::Unavailable);
        assert_eq!(cache.get(url), None, "the corrupt entry must be removed");
    }

    #[tokio::test]
    async fn invalid_references_fail_before_the_cache_or_network_is_consulted() {
        let (_tmp, cache) = cache(10, u64::MAX);
        for bad in ["", "http://cdn.example/c.png", "https://127.0.0.1/c.png"] {
            let err = CoverService::load(&client(), Some(&cache), bad)
                .await
                .unwrap_err();
            assert_eq!(err, CoverError::InvalidUrl, "{bad:?}");
        }
    }

    // ---- 真实网络（默认不跑）----
    //
    // 运行：`cargo test -p zlib-app -- --ignored real_network`
    // 封面 URL 必须是 https 且不能指向本机，没法用本地服务器测，所以拿 GitHub 上的公开图片
    // 走一遍真实链路：DNS 守卫（没配代理时）、重定向校验、字节上限、受限解码、缓存落盘。

    const PUBLIC_PNG: &str =
        "https://raw.githubusercontent.com/github/explore/main/topics/rust/rust.png";
    /// 这个地址会 302 到 raw.githubusercontent.com。
    const REDIRECTING_PNG: &str =
        "https://github.com/ratatui/ratatui-image/raw/master/assets/Ada.png";

    #[tokio::test]
    #[ignore = "needs network"]
    async fn real_network_fetch_decode_and_cache_a_public_image() {
        let (_tmp, cache) = cache(10, u64::MAX);
        let image = CoverService::load(&client(), Some(&cache), PUBLIC_PNG)
            .await
            .expect("download + decode");
        assert!(image.width() > 0 && image.height() > 0);

        // 成功解码之后才落盘，而且落盘的是原始字节：之后能再解出同样大小的图。
        let cached = cache
            .get(PUBLIC_PNG)
            .expect("the bytes must be cached after a successful load");
        let again = decode_cover(&cached).unwrap();
        assert_eq!(
            (again.width(), again.height()),
            (image.width(), image.height())
        );
    }

    #[tokio::test]
    #[ignore = "needs network"]
    async fn real_network_follows_a_redirect_to_another_https_host() {
        let bytes = client()
            .client()
            .fetch_cover(REDIRECTING_PNG)
            .await
            .expect("302 to raw.githubusercontent.com");
        assert!(decode_cover(&bytes).is_ok());
    }

    #[tokio::test]
    #[ignore = "needs network"]
    async fn real_network_missing_files_are_unavailable_not_errors_with_details() {
        let err = client()
            .client()
            .fetch_cover(
                "https://raw.githubusercontent.com/github/explore/main/definitely/not/here.png",
            )
            .await
            .unwrap_err();
        assert_eq!(err, CoverError::Unavailable);
    }
}
