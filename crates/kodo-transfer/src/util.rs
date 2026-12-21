use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kodo_client::ClientError;
use parking_lot::Mutex;

/// 已创建目录缓存，避免每个文件都 stat/mkdir。
#[derive(Default)]
pub struct DirCache {
    known: Mutex<HashSet<PathBuf>>,
}

impl DirCache {
    pub async fn ensure(&self, dir: &Path) -> io::Result<()> {
        if self.known.lock().contains(dir) {
            return Ok(());
        }
        tokio::fs::create_dir_all(dir).await?;
        let mut k = self.known.lock();
        if k.len() > 200_000 {
            k.clear();
        }
        k.insert(dir.to_path_buf());
        Ok(())
    }
}

/// 传输错误（网络或本地）。
#[derive(Debug)]
pub enum TransferError {
    Client(ClientError),
    Io(io::Error),
    SizeMismatch { expected: u64, got: u64 },
    HashMismatch,
    Cancelled,
}

impl From<ClientError> for TransferError {
    fn from(e: ClientError) -> Self {
        TransferError::Client(e)
    }
}

impl From<io::Error> for TransferError {
    fn from(e: io::Error) -> Self {
        TransferError::Io(e)
    }
}

impl From<reqwest::Error> for TransferError {
    fn from(e: reqwest::Error) -> Self {
        TransferError::Client(ClientError::from(e))
    }
}

impl TransferError {
    pub fn code(&self) -> String {
        match self {
            TransferError::Client(e) => e.code().as_str().to_string(),
            TransferError::Io(e) if is_disk_full(e) => "disk_full".into(),
            TransferError::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                "permission".into()
            }
            TransferError::Io(_) => "io".into(),
            TransferError::SizeMismatch { .. } => "size_mismatch".into(),
            TransferError::HashMismatch => "hash_mismatch".into(),
            TransferError::Cancelled => "cancelled".into(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            TransferError::Client(e) => e.to_string(),
            TransferError::Io(e) => format!("本地文件错误: {e}"),
            TransferError::SizeMismatch { expected, got } => {
                format!("大小不一致：期望 {expected}，实际 {got}")
            }
            TransferError::HashMismatch => "内容校验失败（hash 不一致）".into(),
            TransferError::Cancelled => "已取消".into(),
        }
    }

    pub fn retryable(&self) -> bool {
        match self {
            TransferError::Client(e) => e.is_retryable(),
            TransferError::Io(e) => !is_disk_full(e) && e.kind() != io::ErrorKind::PermissionDenied,
            TransferError::SizeMismatch { .. } | TransferError::HashMismatch => true,
            TransferError::Cancelled => false,
        }
    }

    pub fn congestion(&self) -> bool {
        matches!(self, TransferError::Client(e) if e.is_congestion())
    }
}

pub fn is_disk_full(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::StorageFull
        || e.raw_os_error() == Some(28)
        || e.raw_os_error() == Some(112)
}

/// 指数退避 + 抖动。
pub fn backoff(attempt: u32) -> Duration {
    let base = 300u64 * (1u64 << attempt.min(6));
    let jitter = rand::random::<u64>() % (base / 2 + 1);
    Duration::from_millis((base + jitter).min(30_000))
}

/// 原子替换：Windows 上目标存在时 rename 失败，先删除。
pub async fn replace_file(tmp: &Path, dst: &Path) -> io::Result<()> {
    match tokio::fs::rename(tmp, dst).await {
        Ok(()) => Ok(()),
        Err(e) if cfg!(windows) && dst.exists() => {
            let _ = e;
            tokio::fs::remove_file(dst).await?;
            tokio::fs::rename(tmp, dst).await
        }
        Err(e) => Err(e),
    }
}
