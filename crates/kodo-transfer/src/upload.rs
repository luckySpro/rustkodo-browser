//! 上传执行器：并行遍历本地目录写入清单，小文件表单上传，大文件分片 v2 断点续传。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use kodo_client::{ClientError, MultipartPart};
use kodo_core::{OverwritePolicy, RemoteObject, TaskStatus, TransferOptions};
use kodo_manifest::{Item, Outcome};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;

use crate::download::finalize;
use crate::limiter::Aimd;
use crate::listing::ListOutcome;
use crate::recorder::Recorder;
use crate::sched::pool;
use crate::util::{backoff, TransferError};
use crate::{RunContext, RunResult};

struct Shared {
    ctx: RunContext,
    opts: TransferOptions,
    bucket: String,
}

/// 计算上传条目：本地路径 → 远端 key。
pub fn plan_key(remote_prefix: &str, root: &Path, file: &Path) -> String {
    let base = root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rel = file.strip_prefix(root).unwrap_or(Path::new(""));
    let mut p = PathBuf::from(&base);
    if !rel.as_os_str().is_empty() {
        p.push(rel);
    }
    kodo_core::path::relative_to_key(&p, remote_prefix)
}

pub async fn run(ctx: RunContext) -> RunResult {
    let meta = match ctx.manifest.meta() {
        Ok(m) => m,
        Err(e) => {
            return RunResult::Error {
                message: e.to_string(),
            }
        }
    };
    let opts = meta.options.clone();
    let _ = ctx.manifest.update_meta(|m| {
        m.status = TaskStatus::Running;
        m.last_error = None;
    });
    let recorder = Recorder::start(ctx.manifest.clone(), opts.max_attempts);
    let shared = Arc::new(Shared {
        ctx: ctx.clone(),
        opts: opts.clone(),
        bucket: meta.bucket.clone(),
    });

    let listing_done = Arc::new(AtomicBool::new(meta.list_done && meta.list_generation > 0));
    let walk_handle = {
        let ctx = ctx.clone();
        let flag = listing_done.clone();
        let roots: Vec<PathBuf> = meta.local_paths.iter().map(PathBuf::from).collect();
        let prefix = meta.remote_prefixes.first().cloned().unwrap_or_default();
        let already = flag.load(Ordering::SeqCst);
        let skip_empty = opts.skip_empty_dirs;
        tokio::spawn(async move {
            let r = if already {
                ListOutcome::Done { generation: 0 }
            } else {
                walk_local(&ctx, roots, prefix, skip_empty).await
            };
            flag.store(true, Ordering::SeqCst);
            r
        })
    };

    let small_aimd = Aimd::new(
        opts.concurrency.max(1),
        1,
        opts.max_concurrency.max(opts.concurrency).max(1),
    );
    let large_aimd = Aimd::new(
        opts.large_file_slots.max(1),
        1,
        opts.large_file_slots.max(1),
    );
    let threshold = opts.multipart_threshold.max(4 * 1024 * 1024);
    let out = recorder.sender();
    let worker = |sh: Arc<Shared>, aimd: Arc<Aimd>, item: Item, large: bool| async move {
        upload_item(&sh, &aimd, item, large).await
    };
    let small = pool(
        ctx.clone(),
        out.clone(),
        shared.clone(),
        small_aimd,
        0,
        threshold,
        listing_done.clone(),
        false,
        worker,
    );
    let large = pool(
        ctx.clone(),
        out.clone(),
        shared.clone(),
        large_aimd,
        threshold,
        u64::MAX,
        listing_done.clone(),
        true,
        worker,
    );
    tokio::join!(small, large);
    drop(out);
    let r = walk_handle
        .await
        .unwrap_or(ListOutcome::Failed("遍历本地目录异常退出".into()));
    drop(shared);
    recorder.finish().await;
    let _ = ctx.manifest.recover_running();
    let _ = ctx.manifest.checkpoint();
    finalize(&ctx, r)
}

async fn walk_local(
    ctx: &RunContext,
    roots: Vec<PathBuf>,
    prefix: String,
    skip_empty: bool,
) -> ListOutcome {
    let generation = match ctx.manifest.begin_generation(&[]) {
        Ok(g) => g,
        Err(e) => return ListOutcome::Failed(e.to_string()),
    };
    ctx.progress.listing.store(true, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::channel::<Vec<(RemoteObject, String)>>(8);
    let cancel = ctx.cancel.clone();
    let walker = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut batch = Vec::with_capacity(1000);
        for root in roots {
            let md = std::fs::metadata(&root).map_err(|e| format!("{}: {e}", root.display()))?;
            if md.is_file() {
                let key = kodo_core::path::relative_to_key(
                    Path::new(root.file_name().unwrap_or_default()),
                    &prefix,
                );
                batch.push((obj(key, &md), root.to_string_lossy().into_owned()));
                continue;
            }
            for entry in walkdir::WalkDir::new(&root).follow_links(false) {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        tracing::warn!("跳过无法读取的路径: {e}");
                        continue;
                    }
                };
                let ft = entry.file_type();
                if ft.is_dir() {
                    if !skip_empty && entry.path() != root {
                        let empty = std::fs::read_dir(entry.path())
                            .map(|mut d| d.next().is_none())
                            .unwrap_or(false);
                        if empty {
                            let key = format!("{}/", plan_key(&prefix, &root, entry.path()));
                            batch.push((
                                RemoteObject {
                                    key,
                                    size: 0,
                                    etag: String::new(),
                                    mtime_ms: 0,
                                    mime: None,
                                    storage_class: 0,
                                },
                                entry.path().to_string_lossy().into_owned(),
                            ));
                        }
                    }
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                let Ok(md) = entry.metadata() else { continue };
                let key = plan_key(&prefix, &root, entry.path());
                batch.push((obj(key, &md), entry.path().to_string_lossy().into_owned()));
                if batch.len() >= 1000 && tx.blocking_send(std::mem::take(&mut batch)).is_err() {
                    return Ok(());
                }
            }
        }
        if !batch.is_empty() {
            let _ = tx.blocking_send(batch);
        }
        Ok(())
    });
    while let Some(batch) = rx.recv().await {
        let n = batch.len() as u64;
        let m = ctx.manifest.clone();
        match tokio::task::spawn_blocking(move || m.upsert_local(generation, &batch)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return ListOutcome::Failed(e.to_string()),
            Err(e) => return ListOutcome::Failed(e.to_string()),
        }
        ctx.progress.listed_objects.fetch_add(n, Ordering::Relaxed);
    }
    ctx.progress.listing.store(false, Ordering::Relaxed);
    match walker.await {
        Ok(Ok(())) if ctx.cancel.is_cancelled() => ListOutcome::Cancelled,
        Ok(Ok(())) => match ctx.manifest.finish_generation(generation) {
            Ok(_) => ListOutcome::Done { generation },
            Err(e) => ListOutcome::Failed(e.to_string()),
        },
        Ok(Err(e)) => ListOutcome::Failed(e),
        Err(e) => ListOutcome::Failed(e.to_string()),
    }
}

fn obj(key: String, md: &std::fs::Metadata) -> RemoteObject {
    let mtime_ms = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    RemoteObject {
        key,
        size: md.len(),
        etag: String::new(),
        mtime_ms,
        mime: None,
        storage_class: 0,
    }
}

async fn upload_item(sh: &Shared, aimd: &Aimd, item: Item, large: bool) -> Outcome {
    let id = item.id;
    let Some(local) = item.local_rel_path.clone().map(PathBuf::from) else {
        return Outcome::Failed {
            id,
            code: "invalid".into(),
            message: "缺少本地路径".into(),
            retry: false,
        };
    };
    // 远端已存在的处理
    if !item.key.ends_with('/') && sh.opts.overwrite != OverwritePolicy::Always {
        match sh.ctx.client.stat(&sh.bucket, &item.key).await {
            Ok(remote) => {
                if sh.opts.overwrite == OverwritePolicy::Never || remote.size == item.size {
                    return Outcome::Skipped {
                        id,
                        reason: "exists",
                    };
                }
            }
            Err(ClientError::NotFound) => {}
            Err(e) if !e.is_retryable() => {
                return Outcome::Failed {
                    id,
                    code: e.code().as_str().into(),
                    message: e.to_string(),
                    retry: false,
                }
            }
            Err(_) => {}
        }
    }
    sh.ctx.progress.track_start(&item.key, item.size);
    let mut attempt = 0;
    let r = loop {
        let r = if item.key.ends_with('/') {
            sh.ctx
                .client
                .put_object(&sh.bucket, &item.key, Bytes::new(), sh.opts.storage_class)
                .await
                .map(|_| 0)
                .map_err(TransferError::from)
        } else if large {
            upload_large(sh, &item, &local).await
        } else {
            upload_small(sh, &item, &local).await
        };
        match r {
            Ok(n) => {
                aimd.on_success();
                break Ok(n);
            }
            Err(e) => {
                if e.congestion() {
                    aimd.on_congestion();
                }
                if sh.ctx.cancel.is_cancelled() {
                    break Err(TransferError::Cancelled);
                }
                attempt += 1;
                if e.retryable() && attempt < sh.opts.max_attempts.max(1) {
                    tokio::time::sleep(backoff(attempt)).await;
                    continue;
                }
                break Err(e);
            }
        }
    };
    sh.ctx.progress.track_end(&item.key);
    match r {
        Ok(n) => {
            sh.ctx.progress.files_done.fetch_add(1, Ordering::Relaxed);
            Outcome::Done {
                id,
                bytes: n,
                local_rel_path: None,
            }
        }
        Err(TransferError::Cancelled) => Outcome::Requeue { id },
        Err(e) => {
            sh.ctx.progress.files_failed.fetch_add(1, Ordering::Relaxed);
            Outcome::Failed {
                id,
                code: e.code(),
                message: e.message(),
                retry: false,
            }
        }
    }
}

async fn upload_small(sh: &Shared, item: &Item, local: &Path) -> Result<u64, TransferError> {
    let data = tokio::fs::read(local).await?;
    if data.len() as u64 != item.size {
        return Err(TransferError::SizeMismatch {
            expected: item.size,
            got: data.len() as u64,
        });
    }
    let n = data.len() as u64;
    sh.ctx.rate.take(data.len()).await;
    sh.ctx
        .client
        .put_object(
            &sh.bucket,
            &item.key,
            Bytes::from(data),
            sh.opts.storage_class,
        )
        .await?;
    sh.ctx.progress.add_bytes(n);
    Ok(n)
}

async fn upload_large(sh: &Shared, item: &Item, local: &Path) -> Result<u64, TransferError> {
    let m = sh.ctx.manifest.clone();
    let id = item.id;
    let size = tokio::fs::metadata(local).await?.len();
    if size != item.size {
        return Err(TransferError::SizeMismatch {
            expected: item.size,
            got: size,
        });
    }
    let (upload_id, part_size) = match m.upload_session(id).ok().flatten() {
        Some(s) if item.bytes_done > 0 => s,
        _ => {
            let _ = m.clear_parts(id);
            let ps = sh.opts.part_size.clamp(1024 * 1024, 1024 * 1024 * 1024);
            let uid = sh
                .ctx
                .client
                .multipart_init(&sh.bucket, &item.key, sh.opts.storage_class)
                .await?;
            let _ = m.save_upload_session(id, &uid, ps);
            (uid, ps)
        }
    };
    let parts = size.div_ceil(part_size) as u32;
    let mut etags: BTreeMap<u32, String> = m
        .done_parts(id)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(i, e)| e.map(|e| (i, e)))
        .collect();
    let done_bytes = Arc::new(std::sync::atomic::AtomicU64::new(
        etags
            .keys()
            .map(|i| ((*i as u64 + 1) * part_size).min(size) - *i as u64 * part_size)
            .sum(),
    ));
    let sem = Arc::new(Semaphore::new(sh.opts.part_concurrency.max(1)));
    let mut set: JoinSet<Result<(u32, String), TransferError>> = JoinSet::new();
    for idx in 0..parts {
        if etags.contains_key(&idx) {
            continue;
        }
        let permit = sem.clone().acquire_owned().await.expect("semaphore");
        let (ctx, uid, key, bucket, local, m, done_bytes) = (
            sh.ctx.clone(),
            upload_id.clone(),
            item.key.clone(),
            sh.bucket.clone(),
            local.to_path_buf(),
            m.clone(),
            done_bytes.clone(),
        );
        set.spawn(async move {
            let _p = permit;
            let start = idx as u64 * part_size;
            let len = (start + part_size).min(size) - start;
            let mut f = tokio::fs::File::open(&local).await?;
            f.seek(std::io::SeekFrom::Start(start)).await?;
            let mut buf = vec![0u8; len as usize];
            f.read_exact(&mut buf).await?;
            let data = Bytes::from(buf);
            let mut attempt = 0;
            let etag = loop {
                if ctx.cancel.is_cancelled() {
                    return Err(TransferError::Cancelled);
                }
                ctx.rate.take(data.len()).await;
                match ctx
                    .client
                    .multipart_upload_part(&bucket, &key, &uid, idx + 1, data.clone())
                    .await
                {
                    Ok(e) => break e,
                    Err(e) if e.is_retryable() && attempt < 5 => {
                        attempt += 1;
                        tokio::time::sleep(backoff(attempt)).await;
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            ctx.progress.add_bytes(len);
            let total = done_bytes.fetch_add(len, Ordering::Relaxed) + len;
            ctx.progress.track_update(&key, total);
            let e2 = etag.clone();
            let _ =
                tokio::task::spawn_blocking(move || m.mark_part(id, idx, Some(&e2), total)).await;
            Ok((idx, etag))
        });
    }
    while let Some(r) = set.join_next().await {
        match r {
            Ok(Ok((i, e))) => {
                etags.insert(i, e);
            }
            Ok(Err(e)) => {
                set.abort_all();
                return Err(e);
            }
            Err(e) => return Err(TransferError::Io(std::io::Error::other(e.to_string()))),
        }
    }
    let list: Vec<MultipartPart> = etags
        .into_iter()
        .map(|(i, etag)| MultipartPart {
            number: i + 1,
            etag,
        })
        .collect();
    match sh
        .ctx
        .client
        .multipart_complete(&sh.bucket, &item.key, &upload_id, &list)
        .await
    {
        Ok(_) => Ok(size),
        Err(e @ ClientError::NotFound) => {
            // 会话已过期：清空后整体重来
            let _ = m.clear_parts(id);
            Err(TransferError::Client(ClientError::Http {
                status: 599,
                message: format!("分片会话失效，将重新上传: {e}"),
            }))
        }
        Err(e) => Err(e.into()),
    }
}

#[allow(dead_code)]
const _D: Duration = Duration::from_secs(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let root = Path::new("/home/u/photos");
        assert_eq!(
            plan_key("up", root, Path::new("/home/u/photos/a/b.jpg")),
            "up/photos/a/b.jpg"
        );
        assert_eq!(
            plan_key("", root, Path::new("/home/u/photos/c.jpg")),
            "photos/c.jpg"
        );
    }
}
