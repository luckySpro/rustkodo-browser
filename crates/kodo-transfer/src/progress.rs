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
    /// 小文件：网络阶段累计耗时与文件数（从发请求到数据收完）。
    pub net_ns: AtomicU64,
    pub net_files: AtomicU64,
    /// 小文件：写盘阶段累计耗时与文件数。
    pub disk_ns: AtomicU64,
    pub disk_files: AtomicU64,
    /// 已下载完、正在排队等写盘的文件数。持续偏高说明磁盘跟不上网络。
    pub disk_waiting: AtomicU64,
    /// 先存本地再转存：暂存区里等待搬运的文件数、已搬运数、失败数、累计搬运耗时、最近一次失败原因。
    pub move_pending: AtomicU64,
    pub moved_files: AtomicU64,
    pub move_failed: AtomicU64,
    pub move_ns: AtomicU64,
    pub move_error: Mutex<Option<String>>,
    /// 正在写盘的文件数，以及最近一次写盘完成的时间。用来发现目标盘卡住（拔出、休眠、被占用）。
    pub disk_busy: AtomicU64,
    pub disk_last_done: Mutex<Option<Instant>>,
    /// 用户已点暂停，正在等进行中的文件收尾。
    pub pausing: AtomicBool,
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
    /// 单个小文件平均网络耗时（毫秒）。
    pub avg_net_ms: f64,
    /// 单个小文件平均写盘耗时（毫秒）。
    pub avg_disk_ms: f64,
    /// 等待写盘的文件数。
    pub disk_waiting: u64,
    /// 先存本地再转存：待转存、已转存、转存失败的文件数，单个文件平均转存耗时（毫秒）。
    pub move_pending: u64,
    pub moved_files: u64,
    pub move_failed: u64,
    pub avg_move_ms: f64,
    pub move_error: Option<String>,
    /// 有文件在写盘或等写盘、但已经这么多秒没有完成任何一次写盘。0 表示正常。
    pub disk_stall_secs: u64,
    #[serde(default)]
    pub pausing: bool,
    pub current: Vec<(String, u64, u64)>,
}

fn avg_ms(ns: &AtomicU64, n: &AtomicU64) -> f64 {
    let n = n.load(Ordering::Relaxed);
    if n == 0 {
        return 0.0;
    }
    let ms = ns.load(Ordering::Relaxed) as f64 / n as f64 / 1e6;
    (ms * 10.0).round() / 10.0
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
            avg_net_ms: avg_ms(&self.net_ns, &self.net_files),
            avg_disk_ms: avg_ms(&self.disk_ns, &self.disk_files),
            disk_waiting: self.disk_waiting.load(Ordering::Relaxed),
            move_pending: self.move_pending.load(Ordering::Relaxed),
            moved_files: self.moved_files.load(Ordering::Relaxed),
            move_failed: self.move_failed.load(Ordering::Relaxed),
            avg_move_ms: avg_ms(&self.move_ns, &self.moved_files),
            move_error: self.move_error.lock().clone(),
            disk_stall_secs: self.disk_stall_secs(),
            pausing: self.pausing.load(Ordering::Relaxed),
            current: self.current.lock().clone(),
        }
    }

    /// 开始一次写盘。
    pub fn disk_begin(&self) {
        let mut last = self.disk_last_done.lock();
        if self.disk_busy.fetch_add(1, Ordering::Relaxed) == 0 && last.is_none() {
            *last = Some(Instant::now());
        }
    }

    /// 一次写盘结束（成功或失败）。
    pub fn disk_end(&self) {
        self.disk_busy.fetch_sub(1, Ordering::Relaxed);
        *self.disk_last_done.lock() = Some(Instant::now());
    }

    fn disk_stall_secs(&self) -> u64 {
        if self.disk_busy.load(Ordering::Relaxed) == 0 {
            return 0;
        }
        let s = self
            .disk_last_done
            .lock()
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        if s >= 10 {
            s
        } else {
            0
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn disk_stall_reported_only_while_writes_hang() {
        let p = Progress::default();
        assert_eq!(p.snapshot().disk_stall_secs, 0);
        p.disk_begin();
        assert_eq!(p.snapshot().disk_stall_secs, 0);
        *p.disk_last_done.lock() = Some(Instant::now() - Duration::from_secs(15));
        assert!(p.snapshot().disk_stall_secs >= 15);
        p.disk_end();
        assert_eq!(p.snapshot().disk_stall_secs, 0);
    }
}
