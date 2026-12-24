//! 远端并行列举：按 `/` 发现子目录并行拉取，每页结果与游标原子入库，可断点续列。

use std::collections::HashSet;
use std::sync::atomic::Ordering;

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

/// 平铺大目录拆分的边界字符（按字节序）。
const SPLIT_ALPHABET: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// 游标 id 中前缀与上界的分隔符（key 中几乎不会出现的控制字符）。
const RANGE_SEP: char = '\u{1}';

/// 游标 id → (前缀, 区间上界)。普通游标没有上界；区间游标上界为空表示到末尾。
fn parse_cursor(id: &str) -> (&str, Option<&str>) {
    match id.split_once(RANGE_SEP) {
        Some((p, hi)) => (p, Some(hi)),
        None => (id, None),
    }
}

/// 第一页之后把剩余部分按首字符切成多个区间并行列举。
///
/// `last_key` 是第一页最后一个 key（下一页从它之后开始）。返回 (游标 id, 起始 marker)。
fn split_ranges(
    prefix: &str,
    last_key: &str,
    next_marker: &str,
    marker_before: impl Fn(&str) -> String,
) -> Vec<(String, String)> {
    let Some(ch) = last_key.strip_prefix(prefix).and_then(|r| r.chars().next()) else {
        return Vec::new();
    };
    let bounds: Vec<char> = SPLIT_ALPHABET.chars().filter(|b| *b > ch).collect();
    if bounds.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(bounds.len() + 1);
    out.push((
        format!("{prefix}{RANGE_SEP}{}", bounds[0]),
        next_marker.to_string(),
    ));
    for (i, lo) in bounds.iter().enumerate() {
        let hi = bounds.get(i + 1).map(|c| c.to_string()).unwrap_or_default();
        // 从 lo 之前的最大可能 key 之后开始，确保恰好等于 prefix+lo 的 key 也被列到
        let pred = char::from_u32(*lo as u32 - 1).unwrap_or(*lo);
        out.push((
            format!("{prefix}{RANGE_SEP}{hi}"),
            marker_before(&format!("{prefix}{pred}")),
        ));
    }
    out
}

async fn list_one_page(
    ctx: &RunContext,
    bucket: &str,
    cursor: &str,
    marker: Option<String>,
    generation: i64,
) -> Result<(), String> {
    let (prefix, range_hi) = parse_cursor(cursor);
    let page = with_retry(ctx, || {
        ctx.client
            .list(bucket, prefix, true, marker.as_deref(), PAGE_LIMIT)
    })
    .await
    .map_err(|e| format!("列举 {prefix:?} 失败: {e}"))?;
    let mut objects: Vec<RemoteObject> = page.objects;
    let mut subs = page.common_prefixes;
    let mut next = page.next_marker;

    // 区间游标：只保留上界之前的部分，越界即本区间完成
    if let Some(hi) = range_hi.filter(|h| !h.is_empty()) {
        let hi_key = format!("{prefix}{hi}");
        let before = objects.len() + subs.len();
        objects.retain(|o| o.key < hi_key);
        subs.retain(|p| *p < hi_key);
        if objects.len() + subs.len() < before {
            next = None;
        }
    }

    // 普通目录的第一页就满了：按首字符拆成多个区间并行列举
    let mut split = Vec::new();
    if range_hi.is_none() && marker.is_none() && ctx.client.can_split_listing() {
        if let Some(nm) = next.as_deref() {
            let last = if ctx.client.mode() == kodo_client::Mode::Kodo {
                // 七牛 marker 格式不是公开约定，解不开就退回顺序列举
                kodo_client::marker::marker_key(nm)
            } else {
                let o = objects.last().map(|o| o.key.as_str());
                o.max(subs.last().map(String::as_str)).map(String::from)
            };
            if let Some(last) = last {
                split = split_ranges(prefix, &last, nm, |k| ctx.client.marker_before(k));
            }
        }
    }

    let n = objects.len() as u64;
    let m = ctx.manifest.clone();
    let id = cursor.to_string();
    tokio::task::spawn_blocking(move || {
        if split.is_empty() {
            m.apply_list_page(generation, &id, &objects, &subs, next.as_deref(), false)
        } else {
            m.apply_list_page_split(generation, &id, &objects, &subs, &split)
        }
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    ctx.progress.list_pages.fetch_add(1, Ordering::Relaxed);
    ctx.progress.listed_objects.fetch_add(n, Ordering::Relaxed);
    Ok(())
}

pub(crate) async fn with_retry<T, F, Fut>(ctx: &RunContext, mut f: F) -> Result<T, ClientError>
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

#[cfg(test)]
mod split_tests {
    use super::*;

    #[test]
    fn ranges_cover_rest_without_gaps() {
        let after = |k: &str| kodo_client::marker::marker_after(&format!("{k}\u{10FFFF}"));
        let r = split_ranges("d/", "d/c123", "M", after);
        // 第一段从原 marker 继续，上界是 'd'
        assert_eq!(r[0], (format!("d/{RANGE_SEP}d"), "M".to_string()));
        // 每段上界依次递增，最后一段无上界
        let his: Vec<&str> = r
            .iter()
            .map(|(id, _)| parse_cursor(id).1.unwrap())
            .collect();
        assert_eq!(his.last(), Some(&""));
        assert_eq!(his.len(), "defghijklmnopqrstuvwxyz".len() + 1);
        // 区间 [d, e) 的起点在 "d/c\u{10FFFF}" 之后，"d/d" 本身会被列到
        let k = kodo_client::marker::marker_key(&r[1].1).unwrap();
        assert!(k.as_str() < "d/d" && k.as_str() > "d/czzzz");
        assert!(split_ranges("d/", "d/~x", "M", after).is_empty());
    }
}
