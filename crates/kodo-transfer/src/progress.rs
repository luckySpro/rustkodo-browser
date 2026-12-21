//! 运行期进度（内存原子量，只用于界面显示与速度计算）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

#[derive(Default)]
pub struct Progress {
    pub bytes: AtomicU64,
    pub files_done: AtomicU64,
    pub files_failed: AtomicU64,
    pub list_pages: AtomicU64,
    pub listed_objects: AtomicU64,
    pub listing: AtomicBool,
    pub active: AtomicU64,
    pub concurrency: AtomicU64,
    speed: Mutex<SpeedState>,
    /// 正在传输的文件（key, 已传, 总大小），最多保留 20 个用于界面展示。
    pub current: Mutex<Vec<(String, u64, u64)>>,
}

#[derive(Default)]
struct SpeedState {
    last_bytes: u64,
    last_files: u64,
    last_at: Option<Instant>,
    bps: f64,
    fps: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProgressSnapshot {
    pub bytes_per_sec: u64,
    pub files_per_sec: f64,
    pub session_bytes: u64,
    pub session_files: u64,
    pub listing: bool,
    pub listed_objects: u64,
    pub active: u64,
    pub concurrency: u64,
    pub current: Vec<(String, u64, u64)>,
}

impl Progress {
    pub fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        let bytes = self.bytes.load(Ordering::Relaxed);
        let files = self.files_done.load(Ordering::Relaxed);
        let (bps, fps) = {
            let mut s = self.speed.lock();
            let now = Instant::now();
            match s.last_at {
                Some(t) => {
                    let dt = now.duration_since(t).as_secs_f64();
                    if dt >= 0.5 {
                        let ib = (bytes - s.last_bytes) as f64 / dt;
                        let ifs = (files - s.last_files) as f64 / dt;
                        // 指数平滑
                        s.bps = if s.bps == 0.0 {
                            ib
                        } else {
                            s.bps * 0.6 + ib * 0.4
                        };
                        s.fps = if s.fps == 0.0 {
                            ifs
                        } else {
                            s.fps * 0.6 + ifs * 0.4
                        };
                        s.last_bytes = bytes;
                        s.last_files = files;
                        s.last_at = Some(now);
                    }
                }
                None => {
                    s.last_at = Some(now);
                    s.last_bytes = bytes;
                    s.last_files = files;
                }
            }
            (s.bps, s.fps)
        };
        ProgressSnapshot {
            bytes_per_sec: bps as u64,
            files_per_sec: (fps * 10.0).round() / 10.0,
            session_bytes: bytes,
            session_files: files,
            listing: self.listing.load(Ordering::Relaxed),
            listed_objects: self.listed_objects.load(Ordering::Relaxed),
            active: self.active.load(Ordering::Relaxed),
            concurrency: self.concurrency.load(Ordering::Relaxed),
            current: self.current.lock().clone(),
        }
    }

    pub fn track_start(&self, key: &str, total: u64) {
        let mut c = self.current.lock();
        if c.len() < 20 {
            c.push((key.to_string(), 0, total));
        }
    }

    pub fn track_update(&self, key: &str, done: u64) {
        let mut c = self.current.lock();
        if let Some(e) = c.iter_mut().find(|e| e.0 == key) {
            e.1 = done;
        }
    }

    pub fn track_end(&self, key: &str) {
        let mut c = self.current.lock();
        c.retain(|e| e.0 != key);
    }
}
