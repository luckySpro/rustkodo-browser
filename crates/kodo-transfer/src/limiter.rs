//! AIMD 自适应并发与令牌桶限速。

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::Notify;

/// 自适应并发：持续成功时加性增，拥塞时乘性减。
pub struct Aimd {
    limit: AtomicUsize,
    inflight: AtomicUsize,
    min: usize,
    max: AtomicUsize,
    successes: AtomicUsize,
    /// 慢启动：尚未遇到拥塞时每次成功 +1（一轮翻倍），首次拥塞后转为加性增。
    slow_start: std::sync::atomic::AtomicBool,
    last_cut: Mutex<Instant>,
    notify: Notify,
}

pub struct AimdPermit {
    aimd: Arc<Aimd>,
}

impl Drop for AimdPermit {
    fn drop(&mut self) {
        self.aimd.inflight.fetch_sub(1, Ordering::SeqCst);
        self.aimd.notify.notify_one();
    }
}

impl Aimd {
    pub fn new(initial: usize, min: usize, max: usize) -> Arc<Self> {
        let max = max.max(1);
        let min = min.clamp(1, max);
        Arc::new(Self {
            limit: AtomicUsize::new(initial.clamp(min, max)),
            inflight: AtomicUsize::new(0),
            min,
            max: AtomicUsize::new(max),
            successes: AtomicUsize::new(0),
            slow_start: std::sync::atomic::AtomicBool::new(true),
            last_cut: Mutex::new(Instant::now() - Duration::from_secs(10)),
            notify: Notify::new(),
        })
    }

    pub fn limit(&self) -> usize {
        self.limit.load(Ordering::Relaxed)
    }

    pub fn inflight(&self) -> usize {
        self.inflight.load(Ordering::Relaxed)
    }

    pub fn set_max(&self, max: usize) {
        let max = max.max(self.min);
        self.max.store(max, Ordering::Relaxed);
        if self.limit() > max {
            self.limit.store(max, Ordering::Relaxed);
        }
        self.notify.notify_waiters();
    }

    pub async fn acquire(self: &Arc<Self>) -> AimdPermit {
        loop {
            let notified = self.notify.notified();
            let cur = self.inflight.load(Ordering::SeqCst);
            if cur < self.limit()
                && self
                    .inflight
                    .compare_exchange(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                return AimdPermit { aimd: self.clone() };
            }
            notified.await;
        }
    }

    pub fn on_success(&self) {
        if self.slow_start.load(Ordering::Relaxed) {
            if self.limit() < self.max.load(Ordering::Relaxed) {
                self.limit.fetch_add(1, Ordering::Relaxed);
                self.notify.notify_one();
            }
            return;
        }
        let s = self.successes.fetch_add(1, Ordering::Relaxed) + 1;
        let limit = self.limit();
        if s >= limit && limit < self.max.load(Ordering::Relaxed) {
            self.successes.store(0, Ordering::Relaxed);
            self.limit.fetch_add(1, Ordering::Relaxed);
            self.notify.notify_one();
        }
    }

    pub fn on_congestion(&self) {
        let mut last = self.last_cut.lock();
        // 1 秒内只减一次，避免一波失败把并发打到最低
        if last.elapsed() < Duration::from_secs(1) {
            return;
        }
        *last = Instant::now();
        self.slow_start.store(false, Ordering::Relaxed);
        let limit = self.limit();
        let new = (limit / 2).max(self.min);
        self.limit.store(new, Ordering::Relaxed);
        self.successes.store(0, Ordering::Relaxed);
        tracing::debug!(from = limit, to = new, "AIMD 降并发");
    }
}

/// 令牌桶限速（字节/秒），0 不限。多个任务可共享。
pub struct RateLimiter {
    rate: AtomicU64,
    state: Mutex<(f64, Instant)>,
}

impl RateLimiter {
    pub fn new(bytes_per_sec: u64) -> Arc<Self> {
        Arc::new(Self {
            rate: AtomicU64::new(bytes_per_sec),
            state: Mutex::new((0.0, Instant::now())),
        })
    }

    pub fn set_rate(&self, bytes_per_sec: u64) {
        self.rate.store(bytes_per_sec, Ordering::Relaxed);
    }

    pub async fn take(&self, n: usize) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let wait = {
            let mut st = self.state.lock();
            let now = Instant::now();
            let elapsed = now.duration_since(st.1).as_secs_f64();
            // 桶容量 = 1 秒的量
            st.0 = (st.0 + elapsed * rate as f64).min(rate as f64);
            st.1 = now;
            st.0 -= n as f64;
            if st.0 < 0.0 {
                Duration::from_secs_f64(-st.0 / rate as f64)
            } else {
                Duration::ZERO
            }
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn aimd_grows_and_shrinks() {
        let a = Aimd::new(4, 1, 16);
        // 慢启动：每次成功 +1，直到上限
        for _ in 0..4 {
            a.on_success();
        }
        assert_eq!(a.limit(), 8);
        a.on_congestion();
        assert_eq!(a.limit(), 4);
        a.on_congestion(); // 冷却期内不再减
        assert_eq!(a.limit(), 4);
        // 拥塞后转为加性增：一轮（limit 次成功）+1
        for _ in 0..4 {
            a.on_success();
        }
        assert_eq!(a.limit(), 5);
        for _ in 0..100 {
            a.on_success();
        }
        assert!(a.limit() <= 16);
    }

    #[tokio::test]
    async fn aimd_blocks_at_limit() {
        let a = Aimd::new(2, 1, 2);
        let p1 = a.acquire().await;
        let _p2 = a.acquire().await;
        let a2 = a.clone();
        let h = tokio::spawn(async move {
            let _p = a2.acquire().await;
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!h.is_finished());
        drop(p1);
        tokio::time::timeout(Duration::from_secs(1), h)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limit_waits() {
        let r = RateLimiter::new(1000);
        let t = tokio::time::Instant::now();
        r.take(1000).await;
        r.take(1000).await;
        assert!(t.elapsed() >= Duration::from_millis(900));
    }
}
