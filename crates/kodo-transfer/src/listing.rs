//! 远端并行列举：按 `/` 发现子目录并行拉取，每页结果与游标原子入库，可断点续列。

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Duration;

use kodo_client::ClientError;
use kodo_core::RemoteObject;
use tokio::task::JoinSet;

use crate::util::backoff;
use crate::RunContext;

const PAGE_LIMIT: u32 = 1000;
const MAX_LIST_ATTEMPTS: u32 = 8;

/// 列举结果。
#[derive(Debug)]
pub enum ListOutcome {
    Done { generation: i64 },
    Cancelled,
    Failed(String),
}

/// 确保本代列举完成。`roots` 中以 `/` 结尾（或为空）的视为目录，其余视为单个对象。
pub async fn run_remote_listing(
    ctx: &RunContext,
    roots: &[String],
    list_concurrency: usize,
) -> ListOutcome {
    let meta = match ctx.manifest.meta() {
        Ok(m) => m,
        Err(e) => return ListOutcome::Failed(e.to_string()),
    };
    if meta.list_done && meta.list_generation > 0 {
        return ListOutcome::Done {
            generation: meta.list_generation,
        };
    }
    let bucket = meta.bucket.clone();
    let (dirs, files): (Vec<String>, Vec<String>) = roots
        .iter()
        .cloned()
        .partition(|r| r.is_empty() || r.ends_with('/'));

    let generation = if meta.list_generation == 0 || meta.list_done {
        match ctx.manifest.begin_generation(&dirs) {
            Ok(g) => g,
            Err(e) => return ListOutcome::Failed(e.to_string()),
        }
    } else {
        meta.list_generation
    };
    ctx.progress.listing.store(true, Ordering::Relaxed);
    let _guard = ListingFlag(ctx);

    // 单个对象：stat 后写入
    if !files.is_empty() {
        let mut objs = Vec::new();
        for key in &files {
            if ctx.cancel.is_cancelled() {
                return ListOutcome::Cancelled;
            }
            match with_retry(ctx, || ctx.client.stat(&bucket, key)).await {
                Ok(o) => objs.push(o),
                Err(ClientError::NotFound) => {}
                Err(e) => return ListOutcome::Failed(format!("获取 {key} 信息失败: {e}")),
            }
        }
        if let Err(e) = ctx.manifest.upsert(generation, &objs, false) {
            return ListOutcome::Failed(e.to_string());
        }
        ctx.progress
            .listed_objects
            .fetch_add(objs.len() as u64, Ordering::Relaxed);
    }

    let concurrency = list_concurrency.clamp(1, 64);
    let mut in_flight: HashSet<String> = HashSet::new();
    let mut set: JoinSet<(String, Result<(), String>)> = JoinSet::new();
    loop {
        if ctx.cancel.is_cancelled() {
            set.abort_all();
            return ListOutcome::Cancelled;
        }
        if in_flight.len() < concurrency {
            let cursors = match ctx.manifest.open_cursors() {
                Ok(c) => c,
                Err(e) => return ListOutcome::Failed(e.to_string()),
            };
            for (prefix, marker) in cursors {
                if in_flight.len() >= concurrency {
                    break;
                }
                if in_flight.contains(&prefix) {
                    continue;
                }
                in_flight.insert(prefix.clone());
                let ctx2 = ctx.clone();
                let bucket = bucket.clone();
                set.spawn(async move {
                    let r = list_one_page(&ctx2, &bucket, &prefix, marker, generation).await;
                    (prefix, r)
                });
            }
        }
        if set.is_empty() {
            break;
        }
        tokio::select! {
            _ = ctx.cancel.cancelled() => {
                set.abort_all();
                return ListOutcome::Cancelled;
            }
            r = set.join_next() => {
                match r {
                    Some(Ok((prefix, Ok(())))) => { in_flight.remove(&prefix); }
                    Some(Ok((_, Err(e)))) => {
                        set.abort_all();
                        return ListOutcome::Failed(e);
                    }
                    Some(Err(e)) if e.is_cancelled() => {}
                    Some(Err(e)) => {
                        set.abort_all();
                        return ListOutcome::Failed(format!("列举任务异常: {e}"));
                    }
                    None => {}
                }
            }
        }
    }
    match ctx.manifest.finish_generation(generation) {
        Ok(n) => {
            if n > 0 {
                tracing::info!(count = n, "标记远端已删除");
            }
            ListOutcome::Done { generation }
        }
        Err(e) => ListOutcome::Failed(e.to_string()),
    }
}

struct ListingFlag<'a>(&'a RunContext);
impl Drop for ListingFlag<'_> {
    fn drop(&mut self) {
        self.0.progress.listing.store(false, Ordering::Relaxed);
    }
}

async fn list_one_page(
    ctx: &RunContext,
    bucket: &str,
    prefix: &str,
    marker: Option<String>,
    generation: i64,
) -> Result<(), String> {
    let page = with_retry(ctx, || {
        ctx.client
            .list(bucket, prefix, true, marker.as_deref(), PAGE_LIMIT)
    })
    .await
    .map_err(|e| format!("列举 {prefix:?} 失败: {e}"))?;
    let n = page.objects.len() as u64;
    let objects: Vec<RemoteObject> = page.objects;
    let subs = page.common_prefixes;
    let next = page.next_marker;
    let m = ctx.manifest.clone();
    let p = prefix.to_string();
    tokio::task::spawn_blocking(move || {
        m.apply_list_page(generation, &p, &objects, &subs, next.as_deref(), false)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    ctx.progress.list_pages.fetch_add(1, Ordering::Relaxed);
    ctx.progress.listed_objects.fetch_add(n, Ordering::Relaxed);
    Ok(())
}

async fn with_retry<T, F, Fut>(ctx: &RunContext, mut f: F) -> Result<T, ClientError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ClientError>>,
{
    let mut attempt = 0;
    loop {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) if e.is_retryable() && attempt + 1 < MAX_LIST_ATTEMPTS => {
                attempt += 1;
                tokio::select! {
                    _ = tokio::time::sleep(backoff(attempt)) => {}
                    _ = ctx.cancel.cancelled() => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }
}

#[allow(dead_code)]
const _: Duration = Duration::from_secs(0);
