//! 原子文件写入。
//!
//! 对应 Go 版本 `internal/config/atomic.go`：写临时文件 + fsync + rename，
//! 确保并发读者（例如每次调用都重新加载 session 的 MCP 进程）只会看到旧文件
//! 或新文件，不会看到半截内容。
//!
//! 与 Go 版本的差异：这里直接用 `tempfile` crate 的 `NamedTempFile`，把"在同
//! 目录创建临时文件 -> 写入 -> sync -> rename -> 清理"这套久经考验的逻辑交给
//! 社区维护的库，而不是手写（Go 版本因为标准库没有等价物，必须手写并自行用
//! guard 测试/人工审查保证正确性）。Windows 下的瞬时文件锁重试逻辑仍需保留，
//! 因为那是 Windows 文件系统语义问题，与写入方式无关。
//!
//! 实现说明：`NamedTempFile::persist` 按值消费 `self`（一次性操作，成功后
//! 临时文件已不存在，不能重试同一个 `tmp`）。因此重试循环不能包裹
//! “调用 persist”这一步本身，而是外层整个“建临时文件 -> 写入 -> persist”
//! 流程按需要重来一遍——每次重试都是一次全新的临时文件。

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use thiserror::Error;

#[derive(Error, Debug)]
pub enum AtomicWriteError {
    #[error("failed to create parent directory: {0}")]
    CreateDir(#[source] std::io::Error),
    #[error("failed to write temp file: {0}")]
    WriteTemp(#[source] std::io::Error),
    #[error("failed to persist temp file: {0}")]
    Persist(#[source] std::io::Error),
}

impl AtomicWriteError {
    /// 提取底层 `io::Error`，用于判断是否是 Windows 下的瞬时文件锁。
    fn io_error(&self) -> &std::io::Error {
        match self {
            AtomicWriteError::CreateDir(e)
            | AtomicWriteError::WriteTemp(e)
            | AtomicWriteError::Persist(e) => e,
        }
    }
}

/// Windows 上重命名目标文件被另一进程短暂持有时的重试次数与等待间隔。
/// 对应 Go 版本的 `fileLockAttempts` / `fileLockWait`：约 0.2 秒总等待时间，
/// 远超一次 rename 持有锁的时长。
const FILE_LOCK_ATTEMPTS: u32 = 20;
const FILE_LOCK_WAIT: Duration = Duration::from_millis(10);

/// 对应 Go 版本的 `isTransientFileLock`：只有这三个 Windows 错误码（访问被拒、
/// 共享冲突、锁冲突）被视为“另一个进程此刻正打开/替换同一文件”的瞬时状况，
/// 值得重试；其它错误原样返回,不掩盖真实故障。
fn is_transient_file_lock(err: &std::io::Error) -> bool {
    if !cfg!(windows) {
        return false;
    }
    matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33))
}

/// 原子地把 `data` 写入 `path`：同目录建临时文件、写入、fsync、rename。
/// 文件以仅当前用户可读写的权限创建（Unix 下 0600，通过显式 chmod 保证；
/// Windows 无等价概念，依赖目录 ACL）。
pub fn write_file_atomic(path: &Path, data: &[u8]) -> Result<(), AtomicWriteError> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(AtomicWriteError::CreateDir)?;

    let mut last_err = None;
    for attempt in 0..FILE_LOCK_ATTEMPTS {
        match write_once(path, dir, data) {
            Ok(()) => return Ok(()),
            Err(e) if is_transient_file_lock(e.io_error()) && attempt + 1 < FILE_LOCK_ATTEMPTS => {
                std::thread::sleep(FILE_LOCK_WAIT);
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.expect("loop runs at least once"))
}

/// 一次完整的“建临时文件 -> 写入 -> fsync -> persist”尝试。每次重试都会
/// 创建一个全新的临时文件，因为 `NamedTempFile::persist` 消费掉了上一个。
fn write_once(path: &Path, dir: &Path, data: &[u8]) -> Result<(), AtomicWriteError> {
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(
            ".{}-",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp")
        ))
        .tempfile_in(dir)
        .map_err(AtomicWriteError::WriteTemp)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tmp
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600));
    }

    tmp.write_all(data).map_err(AtomicWriteError::WriteTemp)?;
    tmp.as_file()
        .sync_all()
        .map_err(AtomicWriteError::WriteTemp)?;

    tmp.persist(path)
        .map(|_file| ())
        .map_err(|e| AtomicWriteError::Persist(e.error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_overwrites_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");

        write_file_atomic(&path, b"{\"a\":1}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\":1}");

        write_file_atomic(&path, b"{\"a\":2}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\":2}");
    }

    #[test]
    fn creates_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("deep").join("config.json");
        write_file_atomic(&path, b"{}").unwrap();
        assert!(path.exists());
    }

    #[test]
    fn non_windows_lock_error_is_never_transient() {
        let err = std::io::Error::from_raw_os_error(5);
        if cfg!(windows) {
            assert!(is_transient_file_lock(&err));
        } else {
            assert!(!is_transient_file_lock(&err));
        }
    }
}
