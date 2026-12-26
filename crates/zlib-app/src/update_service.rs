//! 更新用例：从 GitHub Release 查询最新版本、下载当前平台资产、校验 SHA-256 并替换
//! 正在运行的可执行文件。
//!
//! 更新源固定为 GitHub Release（`iKeepLearn/zlib-rs`）：
//!
//! 1. 查询 `releases/latest`，按语义版本比较当前版本；
//! 2. 只下载对应平台的文件（`zlib-<tag>-<target>.tar.gz` 或 `.zip`）；
//! 3. 强制从同一 release 的 `SHA256SUMS.txt` 校验 SHA-256，校验失败绝不安装；
//! 4. 先把新二进制写到当前可执行文件旁边的临时文件，再原子替换（Unix 用 rename；
//!    Windows 先把正在运行的文件改名备份，失败时恢复）。
//!
//! 网络部分在 `zlib-eapi::release`，这里只做版本判断、校验、解压和安装；前端只看到
//! [`UpdateOutcome`]，不需要自己拼接 GitHub API 或处理压缩包。

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use semver::Version;
use sha2::{Digest, Sha256};
use zlib_eapi::{ReleaseClient, ReleaseError};

use crate::context::AppContext;
use crate::errors::{AppError, Result};

/// 最新 release 的 GitHub API 地址。
pub const RELEASE_API_URL: &str = "https://api.github.com/repos/iKeepLearn/zlib-rs/releases/latest";

const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";
const MAX_CHECKSUMS: usize = 1 << 20;
const MAX_ARCHIVE: usize = 100 << 20;
const MAX_BINARY: u64 = 200 << 20;

/// `zlib update` / `zlib update --check` 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// 当前版本已经是最新发布。
    UpToDate { current: String, latest: String },
    /// 当前构建比最新的正式发布还新（例如从源码构建的版本）。
    NewerThanLatest { current: String, latest: String },
    /// 仅检查时：有新版本可用，尚未下载/安装。
    Available {
        current: String,
        latest: String,
        asset: String,
    },
    /// 已下载、校验并替换当前可执行文件。
    Updated {
        from: String,
        to: String,
        executable: PathBuf,
    },
}

/// 绑定到一个 [`AppContext`] 的更新服务。
pub struct UpdateApi<'a> {
    ctx: &'a AppContext,
}

impl<'a> UpdateApi<'a> {
    pub(crate) fn new(ctx: &'a AppContext) -> Self {
        Self { ctx }
    }

    /// 只查询是否有新版本，不下载、不修改可执行文件。
    pub async fn check(&self) -> Result<UpdateOutcome> {
        self.run(true).await
    }

    /// 查询并安装最新版本（已经是最新时什么都不做）。
    pub async fn update(&self) -> Result<UpdateOutcome> {
        self.run(false).await
    }

    async fn run(&self, check_only: bool) -> Result<UpdateOutcome> {
        let proxy = self
            .ctx
            .resolved_settings()
            .proxy
            .explicit()
            .map(str::to_string);
        let client = ReleaseClient::new(proxy.as_deref())
            .map_err(|err| update_error(UpdateError::from(err)))?;
        let executable = if check_only {
            None
        } else {
            Some(resolve_current_exe().map_err(update_error)?)
        };
        let updater = Updater {
            client,
            api_url: RELEASE_API_URL.to_string(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            target: Target::current().map_err(update_error)?,
            executable,
        };
        updater.run(check_only).await.map_err(update_error)
    }
}

fn update_error(err: UpdateError) -> AppError {
    AppError::Update(err.to_string())
}

/// 当前编译目标对应的发布资产命名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    triple: &'static str,
    windows: bool,
}

impl Target {
    /// 映射到 `release.yml` 里产出的五个目标。Linux 发布包是 musl 静态链接，
    /// 在 glibc 系统上也能用，所以不需要区分 Linux 的 libc。
    fn current() -> std::result::Result<Self, UpdateError> {
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let target = match (os, arch) {
            ("linux", "x86_64") => Self {
                triple: "x86_64-unknown-linux-musl",
                windows: false,
            },
            ("linux", "aarch64") => Self {
                triple: "aarch64-unknown-linux-musl",
                windows: false,
            },
            ("macos", "aarch64") => Self {
                triple: "aarch64-apple-darwin",
                windows: false,
            },
            ("macos", "x86_64") => Self {
                triple: "x86_64-apple-darwin",
                windows: false,
            },
            ("windows", "x86_64") => Self {
                triple: "x86_64-pc-windows-msvc",
                windows: true,
            },
            _ => return Err(UpdateError::UnsupportedTarget(format!("{os}/{arch}"))),
        };
        Ok(target)
    }

    fn archive_name(self, tag: &str) -> String {
        let ext = if self.windows { "zip" } else { "tar.gz" };
        format!("zlib-{tag}-{}.{ext}", self.triple)
    }

    fn binary_name(self) -> &'static str {
        if self.windows { "zlib.exe" } else { "zlib" }
    }
}

struct Updater {
    client: ReleaseClient,
    api_url: String,
    current_version: String,
    target: Target,
    executable: Option<PathBuf>,
}

impl Updater {
    async fn run(&self, check_only: bool) -> std::result::Result<UpdateOutcome, UpdateError> {
        let release = self.client.latest(&self.api_url).await?;
        let latest = parse_tag(&release.tag_name)?;
        let current = Version::parse(&self.current_version)
            .map_err(|_| UpdateError::InvalidCurrentVersion(self.current_version.clone()))?;

        if latest == current {
            return Ok(UpdateOutcome::UpToDate {
                current: current.to_string(),
                latest: latest.to_string(),
            });
        }
        if latest < current {
            return Ok(UpdateOutcome::NewerThanLatest {
                current: current.to_string(),
                latest: latest.to_string(),
            });
        }

        let archive_name = self.target.archive_name(&release.tag_name);
        let archive_asset =
            release
                .asset_named(&archive_name)
                .ok_or_else(|| UpdateError::MissingAsset {
                    tag: release.tag_name.clone(),
                    name: archive_name.clone(),
                })?;
        let checksums_asset =
            release
                .asset_named(CHECKSUMS_ASSET)
                .ok_or_else(|| UpdateError::MissingAsset {
                    tag: release.tag_name.clone(),
                    name: CHECKSUMS_ASSET.to_string(),
                })?;

        if check_only {
            return Ok(UpdateOutcome::Available {
                current: current.to_string(),
                latest: latest.to_string(),
                asset: archive_name,
            });
        }

        let checksum_bytes = self
            .client
            .download(&checksums_asset.url, MAX_CHECKSUMS)
            .await?;
        let checksum_text = String::from_utf8(checksum_bytes)
            .map_err(|_| UpdateError::InvalidChecksums("checksum file is not UTF-8".to_string()))?;
        let expected = checksum_for(&checksum_text, &archive_name)?;

        let archive = self
            .client
            .download(&archive_asset.url, MAX_ARCHIVE)
            .await?;
        verify_checksum(&archive, &expected, &archive_name)?;
        let binary = extract_release_binary(&archive, &archive_name, self.target.binary_name())?;

        let executable = self
            .executable
            .as_deref()
            .ok_or(UpdateError::MissingExecutable)?;
        install_binary(&binary, executable)?;

        Ok(UpdateOutcome::Updated {
            from: current.to_string(),
            to: latest.to_string(),
            executable: executable.to_path_buf(),
        })
    }
}

fn parse_tag(tag: &str) -> std::result::Result<Version, UpdateError> {
    let trimmed = tag
        .strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag);
    Version::parse(trimmed).map_err(|_| UpdateError::InvalidTag(tag.to_string()))
}

/// 从 `sha256sum` 格式的校验文件里找到 `asset_name` 的十六进制摘要。
/// 同时接受文本模式的两空格分隔和二进制模式的 `*filename` 写法。
fn checksum_for(checksums: &str, asset_name: &str) -> std::result::Result<String, UpdateError> {
    for line in checksums.lines() {
        let mut fields = line.split_whitespace();
        let (Some(hash), Some(name)) = (fields.next(), fields.next()) else {
            continue;
        };
        let name = name.strip_prefix('*').unwrap_or(name);
        if name != asset_name {
            continue;
        }
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(UpdateError::InvalidChecksum(asset_name.to_string()));
        }
        return Ok(hash.to_ascii_lowercase());
    }
    Err(UpdateError::MissingChecksum(asset_name.to_string()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn verify_checksum(
    bytes: &[u8],
    expected: &str,
    asset_name: &str,
) -> std::result::Result<(), UpdateError> {
    let actual = sha256_hex(bytes);
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(UpdateError::ChecksumMismatch {
            asset: asset_name.to_string(),
            expected: expected.to_ascii_lowercase(),
            actual,
        })
    }
}

fn extract_release_binary(
    archive: &[u8],
    archive_name: &str,
    binary_name: &str,
) -> std::result::Result<Vec<u8>, UpdateError> {
    if archive_name.ends_with(".zip") {
        extract_from_zip(archive, archive_name, binary_name)
    } else if archive_name.ends_with(".tar.gz") {
        extract_from_tar_gz(archive, archive_name, binary_name)
    } else {
        Err(UpdateError::UnsupportedArchive(archive_name.to_string()))
    }
}

fn extract_from_tar_gz(
    archive: &[u8],
    archive_name: &str,
    binary_name: &str,
) -> std::result::Result<Vec<u8>, UpdateError> {
    let archive_error = |err: std::io::Error| UpdateError::Archive {
        archive: archive_name.to_string(),
        message: err.to_string(),
    };

    let decoder = flate2::read::GzDecoder::new(Cursor::new(archive));
    let mut tar = tar::Archive::new(decoder);
    let entries = tar.entries().map_err(archive_error)?;
    for entry in entries {
        let mut entry = entry.map_err(archive_error)?;
        let path = entry.path().map_err(archive_error)?.into_owned();
        if path.file_name() != Some(OsStr::new(binary_name)) {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let size = entry.size();
        if size > MAX_BINARY {
            return Err(UpdateError::BinaryTooLarge {
                archive: archive_name.to_string(),
                binary: binary_name.to_string(),
                limit: MAX_BINARY,
            });
        }
        let mut binary = Vec::with_capacity(size as usize);
        (&mut entry)
            .take(MAX_BINARY + 1)
            .read_to_end(&mut binary)
            .map_err(archive_error)?;
        if binary.len() as u64 > MAX_BINARY {
            return Err(UpdateError::BinaryTooLarge {
                archive: archive_name.to_string(),
                binary: binary_name.to_string(),
                limit: MAX_BINARY,
            });
        }
        return Ok(binary);
    }

    Err(UpdateError::MissingBinary {
        archive: archive_name.to_string(),
        binary: binary_name.to_string(),
    })
}

fn extract_from_zip(
    archive: &[u8],
    archive_name: &str,
    binary_name: &str,
) -> std::result::Result<Vec<u8>, UpdateError> {
    let zip_error = |err: zip::result::ZipError| UpdateError::Archive {
        archive: archive_name.to_string(),
        message: err.to_string(),
    };

    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(zip_error)?;
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).map_err(zip_error)?;
        if !file.is_file() {
            continue;
        }
        let name = file.name().map_err(zip_error)?.into_owned();
        if Path::new(&name).file_name() != Some(OsStr::new(binary_name)) {
            continue;
        }
        if file.size() > MAX_BINARY {
            return Err(UpdateError::BinaryTooLarge {
                archive: archive_name.to_string(),
                binary: binary_name.to_string(),
                limit: MAX_BINARY,
            });
        }
        let mut binary = Vec::with_capacity(file.size() as usize);
        (&mut file)
            .take(MAX_BINARY + 1)
            .read_to_end(&mut binary)
            .map_err(|err| UpdateError::Archive {
                archive: archive_name.to_string(),
                message: err.to_string(),
            })?;
        if binary.len() as u64 > MAX_BINARY {
            return Err(UpdateError::BinaryTooLarge {
                archive: archive_name.to_string(),
                binary: binary_name.to_string(),
                limit: MAX_BINARY,
            });
        }
        return Ok(binary);
    }

    Err(UpdateError::MissingBinary {
        archive: archive_name.to_string(),
        binary: binary_name.to_string(),
    })
}

fn resolve_current_exe() -> std::result::Result<PathBuf, UpdateError> {
    let path = std::env::current_exe().map_err(UpdateError::CurrentExe)?;
    path.canonicalize().map_err(UpdateError::CurrentExe)
}

fn install_binary(binary: &[u8], target: &Path) -> std::result::Result<(), UpdateError> {
    let metadata = fs::metadata(target).map_err(|source| UpdateError::Install {
        path: target.to_path_buf(),
        source,
    })?;
    if !metadata.file_type().is_file() {
        return Err(UpdateError::NotRegularFile(target.to_path_buf()));
    }
    let parent = target
        .parent()
        .ok_or_else(|| UpdateError::MissingParent(target.to_path_buf()))?;

    // 临时文件必须和可执行文件在同一目录：rename 才是原子的，也不会跨文件系统失败。
    let mut staged = tempfile::Builder::new()
        .prefix(".zlib-update-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|source| UpdateError::Install {
            path: target.to_path_buf(),
            source,
        })?;
    staged
        .write_all(binary)
        .map_err(|source| UpdateError::Install {
            path: target.to_path_buf(),
            source,
        })?;
    staged
        .as_file_mut()
        .sync_all()
        .map_err(|source| UpdateError::Install {
            path: target.to_path_buf(),
            source,
        })?;
    staged
        .as_file()
        .set_permissions(metadata.permissions())
        .map_err(|source| UpdateError::Install {
            path: target.to_path_buf(),
            source,
        })?;

    let staged = staged.into_temp_path();
    replace_executable(staged, target)
}

fn replace_executable(
    staged: tempfile::TempPath,
    target: &Path,
) -> std::result::Result<(), UpdateError> {
    #[cfg(unix)]
    {
        staged.persist(target).map_err(|err| UpdateError::Install {
            path: target.to_path_buf(),
            source: err.error,
        })
    }
    #[cfg(windows)]
    {
        replace_executable_windows(&staged, target)
    }
}

/// Windows 不能覆盖正在运行的可执行文件：先把旧文件改名成 `.old` 备份，再把新文件移到
/// 目标位置；第二步失败时把备份改回去。`.old` 在旧进程退出前可能删不掉，下次更新会先清理它。
#[cfg(windows)]
fn replace_executable_windows(
    staged: &tempfile::TempPath,
    target: &Path,
) -> std::result::Result<(), UpdateError> {
    let mut backup_name = target
        .file_name()
        .unwrap_or_else(|| OsStr::new("zlib.exe"))
        .to_os_string();
    backup_name.push(".old");
    let backup = target.with_file_name(backup_name);
    let _ = fs::remove_file(&backup);

    fs::rename(target, &backup).map_err(|source| UpdateError::Install {
        path: target.to_path_buf(),
        source,
    })?;
    match fs::rename(staged, target) {
        Ok(()) => {
            let _ = fs::remove_file(&backup);
            Ok(())
        }
        Err(source) => {
            let _ = fs::rename(&backup, target);
            Err(UpdateError::Install {
                path: target.to_path_buf(),
                source,
            })
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum UpdateError {
    #[error(transparent)]
    Release(#[from] ReleaseError),

    #[error("current version {0:?} is not a semantic version")]
    InvalidCurrentVersion(String),

    #[error("latest release tag {0:?} is not a semantic version")]
    InvalidTag(String),

    #[error("no zlib release is available for {0}")]
    UnsupportedTarget(String),

    #[error("release {tag} is missing {name}")]
    MissingAsset { tag: String, name: String },

    #[error("checksum file has no entry for {0}")]
    MissingChecksum(String),

    #[error("checksum file has an invalid entry for {0}")]
    InvalidChecksum(String),

    #[error("checksum file is invalid: {0}")]
    InvalidChecksums(String),

    #[error("checksum mismatch for {asset}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        asset: String,
        expected: String,
        actual: String,
    },

    #[error("unsupported release archive {0}")]
    UnsupportedArchive(String),

    #[error("could not read archive {archive}: {message}")]
    Archive { archive: String, message: String },

    #[error("archive {archive} does not contain {binary}")]
    MissingBinary { archive: String, binary: String },

    #[error("the {binary} binary in {archive} is larger than the {limit}-byte limit")]
    BinaryTooLarge {
        archive: String,
        binary: String,
        limit: u64,
    },

    #[error("could not find the running executable: {0}")]
    CurrentExe(std::io::Error),

    #[error("running executable is not a regular file: {0}")]
    NotRegularFile(PathBuf),

    #[error("running executable has no parent directory: {0}")]
    MissingParent(PathBuf),

    #[error("could not install update at {path}: {source}")]
    Install {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("internal error: update is not in check mode but has no executable path")]
    MissingExecutable,
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn linux_target() -> Target {
        Target {
            triple: "x86_64-unknown-linux-musl",
            windows: false,
        }
    }

    fn tar_gz_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, *name, *data)
                .expect("append tar entry");
        }
        let encoder = builder.into_inner().expect("finish tar");
        encoder.finish().expect("finish gzip")
    }

    fn zip_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file(*name, options).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip").into_inner()
    }

    #[test]
    fn release_asset_names_match_the_workflow_for_every_supported_target() {
        let cases = [
            ("x86_64-unknown-linux-musl", false, "tar.gz", "zlib"),
            ("aarch64-unknown-linux-musl", false, "tar.gz", "zlib"),
            ("aarch64-apple-darwin", false, "tar.gz", "zlib"),
            ("x86_64-apple-darwin", false, "tar.gz", "zlib"),
            ("x86_64-pc-windows-msvc", true, "zip", "zlib.exe"),
        ];
        for (triple, windows, ext, binary) in cases {
            let target = Target { triple, windows };
            assert_eq!(
                target.archive_name("v0.4.2"),
                format!("zlib-v0.4.2-{triple}.{ext}")
            );
            assert_eq!(target.binary_name(), binary);
        }
    }

    #[test]
    fn compare_versions_treats_prereleases_and_prefixes_correctly() {
        assert!(parse_tag("v0.4.2").unwrap() > parse_tag("v0.4.1-rc.1").unwrap());
        assert!(parse_tag("0.4.2").unwrap() > parse_tag("v0.4.1").unwrap());
        assert!(parse_tag("not-a-version").is_err());
    }

    #[test]
    fn checksum_lookup_accepts_sha256sum_text_and_binary_lines() {
        let hash = "ab".repeat(32);
        let checksums = format!(
            "{hash}  zlib-v0.4.2-a.tar.gz\n{} *zlib-v0.4.2-b.zip\n",
            "CD".repeat(32)
        );
        assert_eq!(
            checksum_for(&checksums, "zlib-v0.4.2-a.tar.gz").unwrap(),
            hash
        );
        assert_eq!(
            checksum_for(&checksums, "zlib-v0.4.2-b.zip").unwrap(),
            "cd".repeat(32)
        );
        assert!(checksum_for(&checksums, "missing.tar.gz").is_err());
        assert!(checksum_for("not-a-hash  file.tar.gz", "file.tar.gz").is_err());
    }

    #[test]
    fn checksum_verification_rejects_a_mismatch() {
        let archive = b"payload";
        let good = sha256_hex(archive);
        verify_checksum(archive, &good, "asset.tar.gz").unwrap();
        let err = verify_checksum(archive, &"0".repeat(64), "asset.tar.gz").unwrap_err();
        assert!(err.to_string().contains("checksum mismatch"), "{err}");
    }

    #[test]
    fn extracts_the_binary_from_both_tar_gz_and_zip_releases() {
        let archive_name = "zlib-v0.4.2-x86_64-unknown-linux-musl.tar.gz";
        let tar_gz = tar_gz_with(&[
            ("release/README.md", b"readme"),
            ("release/zlib", b"binary-from-tar"),
        ]);
        assert_eq!(
            extract_release_binary(&tar_gz, archive_name, "zlib").unwrap(),
            b"binary-from-tar"
        );

        let zip = zip_with(&[
            ("release/README.md", b"readme"),
            ("release/zlib.exe", b"binary-from-zip"),
        ]);
        assert_eq!(
            extract_release_binary(&zip, "zlib-v0.4.2-x86_64-pc-windows-msvc.zip", "zlib.exe")
                .unwrap(),
            b"binary-from-zip"
        );

        let err = extract_release_binary(&tar_gz, archive_name, "missing").unwrap_err();
        assert!(err.to_string().contains("does not contain"), "{err}");
    }

    #[test]
    fn install_replaces_the_target_and_preserves_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("zlib");
        fs::write(&target, b"old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        }

        install_binary(b"new-binary", &target).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new-binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        // 安装完成后目录里不应留下临时文件。
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|name| name != "zlib")
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    fn serve_one(listener: &TcpListener, (path, body): (String, Vec<u8>)) {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            request.extend_from_slice(&buf[..n]);
        }
        let request_line = String::from_utf8_lossy(&request);
        let requested = request_line
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/");
        assert_eq!(requested, path);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(&body).unwrap();
    }

    #[tokio::test]
    async fn update_downloads_verifies_and_replaces_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("zlib");
        fs::write(&executable, b"old-binary").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let target = linux_target();
        let archive_name = target.archive_name("v0.4.2");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let archive = tar_gz_with(&[("release/zlib", b"new-binary")]);
        let checksums = format!("{}  {archive_name}\n", sha256_hex(&archive)).into_bytes();
        let api_json = serde_json::json!({
            "tag_name": "v0.4.2",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": format!("{base}/SHA256SUMS.txt")
                },
                {
                    "name": archive_name,
                    "browser_download_url": format!("{base}/{archive_name}")
                }
            ]
        })
        .to_string()
        .into_bytes();
        let server = thread::spawn(move || {
            for route in [
                ("/latest".to_string(), api_json),
                ("/SHA256SUMS.txt".to_string(), checksums),
                (format!("/{archive_name}"), archive),
            ] {
                serve_one(&listener, route);
            }
        });

        let updater = Updater {
            client: ReleaseClient::new(None).unwrap(),
            api_url: format!("{base}/latest"),
            current_version: "0.4.1".to_string(),
            target,
            executable: Some(executable.clone()),
        };
        let outcome = updater.run(false).await.unwrap();
        assert_eq!(
            outcome,
            UpdateOutcome::Updated {
                from: "0.4.1".to_string(),
                to: "0.4.2".to_string(),
                executable: executable.clone(),
            }
        );
        assert_eq!(fs::read(&executable).unwrap(), b"new-binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&executable).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        server.join().unwrap();
    }

    #[tokio::test]
    async fn update_refuses_a_checksum_mismatch_without_touching_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("zlib");
        fs::write(&executable, b"old-binary").unwrap();

        let target = linux_target();
        let archive_name = target.archive_name("v0.4.2");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let archive = tar_gz_with(&[("release/zlib", b"new-binary")]);
        // 校验文件故意写一个错误的摘要。
        let checksums = format!("{}  {archive_name}\n", "0".repeat(64)).into_bytes();
        let api_json = serde_json::json!({
            "tag_name": "v0.4.2",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": format!("{base}/SHA256SUMS.txt")
                },
                {
                    "name": archive_name,
                    "browser_download_url": format!("{base}/{archive_name}")
                }
            ]
        })
        .to_string()
        .into_bytes();
        let server = thread::spawn(move || {
            for route in [
                ("/latest".to_string(), api_json),
                ("/SHA256SUMS.txt".to_string(), checksums),
                (format!("/{archive_name}"), archive),
            ] {
                serve_one(&listener, route);
            }
        });

        let updater = Updater {
            client: ReleaseClient::new(None).unwrap(),
            api_url: format!("{base}/latest"),
            current_version: "0.4.1".to_string(),
            target,
            executable: Some(executable.clone()),
        };
        let err = updater.run(false).await.unwrap_err();
        assert!(err.to_string().contains("checksum mismatch"), "{err}");
        assert_eq!(fs::read(&executable).unwrap(), b"old-binary");
        server.join().unwrap();
    }
}
