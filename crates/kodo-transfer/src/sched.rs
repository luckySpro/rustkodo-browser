//! 通用调度循环：按批从清单领取 → 受 AIMD 许可约束派发 worker → panic 隔离。

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use kodo_manifest::{Item, Outcome};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::limiter::Aimd;
use crate::RunContext;

const CLAIM_BATCH: usize = 256;
/// 暂停后最多等进行中的文件这么久。卡在写盘（移动硬盘掉线、休眠）的文件不再等，
/// 它们在清单里仍是未完成，下次继续时重新下载。
const PAUSE_GRACE: Duration = Duration::from_secs(8);

#[allow(clippy::too_many_arguments)]
pub async fn pool<S, F, Fut>(
    ctx: RunContext,
    out: mpsc::Sender<Outcome>,
    shared: Arc<S>,
    aimd: Arc<Aimd>,
    min_size: u64,
    max_size: u64,
    listing_done: Arc<AtomicBool>,
    large: bool,
    worker: F,
) where
    S: Send + Sync + 'static,
    F: Fn(Arc<S>, Arc<Aimd>, Item, bool) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Outcome> + Send + 'static,
{
    let mut set: JoinSet<()> = JoinSet::new();
    'outer: loop {
        if ctx.cancel.is_cancelled() {
            break;
        }
        let done_before = listing_done.load(Ordering::SeqCst);
        let m = ctx.manifest.clone();
        let batch_size = if large { 8 } else { CLAIM_BATCH };
        let batch = tokio::task::spawn_blocking(move || m.claim(batch_size, min_size, max_size))
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        if batch.is_empty() {
            if done_before {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                _ = ctx.cancel.cancelled() => break,
            }
            continue;
        }
        let mut iter = batch.into_iter();
        while let Some(item) = iter.next() {
            let permit = tokio::select! {
                p = aimd.acquire() => p,
                _ = ctx.cancel.cancelled() => {
                    let _ = out.send(Outcome::Requeue { id: item.id }).await;
                    for rest in iter {
                        let _ = out.send(Outcome::Requeue { id: rest.id }).await;
                    }
                    break 'outer;
                }
            };
            let sh = shared.clone();
            let aimd2 = aimd.clone();
            let out2 = out.clone();
            let progress = ctx.progress.clone();
            let w = worker.clone();
            set.spawn(async move {
                let id = item.id;
                progress.active.fetch_add(1, Ordering::Relaxed);
                let fut = std::panic::AssertUnwindSafe(w(sh, aimd2, item, large));
                let outcome = match fut.catch_unwind().await {
                    Ok(o) => o,
                    Err(_) => Outcome::Failed {
                        id,
                        code: "panic".into(),
                        message: "内部错误（已隔离，不影响其他文件）".into(),
                        retry: false,
                    },
                };
                progress.active.fetch_sub(1, Ordering::Relaxed);
                let _ = out2.send(outcome).await;
                drop(permit);
            });
            // 回收已完成的 worker，JoinSet 不随总量增长
            while set.try_join_next().is_some() {}
        }
    }
    if !ctx.cancel.is_cancelled() {
        while set.join_next().await.is_some() {}
        return;
    }
    let drain = async { while set.join_next().await.is_some() {} };
    if tokio::time::timeout(PAUSE_GRACE, drain).await.is_err() {
        tracing::warn!(left = set.len(), "暂停时仍有文件没收尾，不再等待");
        set.abort_all();
        ctx.progress.active.store(0, Ordering::Relaxed);
    }
}
