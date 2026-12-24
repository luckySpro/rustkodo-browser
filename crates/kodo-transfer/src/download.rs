//! 下载执行器：边列边下，小文件高并发直写，大文件 Range 分片并行并逐片落库续传。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kodo_client::ClientError;
use kodo_core::path::{join_under, key_to_relative, temp_path};
use kodo_core::qetag::{self, Qetag};
use kodo_core::{OverwritePolicy, SaveMode, TaskStatus, TransferOptions};
use kodo_manifest::{Item, Outcome};
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;

use crate::limiter::Aimd;
use crate::listing::{run_remote_listing, ListOutcome};
use crate::recorder::Recorder;
use crate::sched::pool;
use crate::sink::{archive_prefix, staging_root, ArchiveWriter, Stager};
use crate::util::{backoff, replace_file, DirCache, TransferError};
use crate::{RunContext, RunResult};

const URL_EXPIRES: u64 = 3600 * 6;
/// 不超过该大小的文件先完整收进内存，校验后一次写盘（不与其他文件交错写，也不经过临时文件）。
const BUFFERED_MAX: u64 = 8 * 1024 * 1024;
/// 内存中等待写盘的数据上限（KB）。
const BUFFER_BUDGET_KB: u32 = 512 * 1024;
/// 同时写盘的文件数。网络并发可以很高，磁盘（尤其是移动硬盘、U 盘）并发写太多反而更慢。
const DISK_WRITERS: usize = 32;

struct Shared {
    ctx: RunContext,
    opts: TransferOptions,
    /// 下载写入的目录：直接保存时就是目标目录，先存本地再转存时是暂存目录。
    dest: PathBuf,
    /// 用户选择的目标目录。
    final_dest: PathBuf,
    stage: Option<Arc<Stager>>,
    archive: Option<Arc<ArchiveWriter>>,
    base: String,
    bucket: String,
    dirs: DirCache,
    out: mpsc::Sender<Outcome>,
    disk: Arc<Semaphore>,
    buffer: Arc<Semaphore>,
}

/// 运行一个下载任务直到完成、暂停或出错。
pub async fn run(ctx: RunContext) -> RunResult {
    let manifest = ctx.manifest.clone();
    let result = run_inner(ctx).await;
    if let RunResult::Error { message } = &result {
        let _ = manifest.update_meta(|m| {
            m.status = TaskStatus::Error;
            m.last_error = Some(message.clone());
        });
    }
    result
}

async fn run_inner(ctx: RunContext) -> RunResult {
    let meta = match ctx.manifest.meta() {
        Ok(m) => m,
        Err(e) => {
            return RunResult::Error {
                message: e.to_string(),
            }
        }
    };
    let mut opts = meta.options.clone();
    if opts.upgrade_legacy_defaults() {
        let o = opts.clone();
        let _ = ctx.manifest.update_meta(|m| m.options = o);
    }
    // 先标成进行中：预检会重试，期间界面要能暂停
    let _ = ctx.manifest.update_meta(|m| {
        m.status = TaskStatus::Running;
        m.last_error = None;
    });
    // 预检下载地址：没有指定域名且该区域没有 S3 端点时，改用空间绑定的第一个域名；
    // 仍不可用则整个任务报错，而不是让每个文件各自失败。
    if opts.domain.as_deref().unwrap_or("").is_empty() {
        let probe = || ctx.client.download_url(&meta.bucket, "probe", None, 60);
        if let Err(e) = crate::listing::with_retry(&ctx, probe).await {
            if ctx.cancel.is_cancelled() {
                let _ = ctx.manifest.update_meta(|m| m.status = TaskStatus::Paused);
                return RunResult::Paused;
            }
            if e.is_retryable() {
                return RunResult::Error {
                    message: format!("无法获取下载地址: {e}"),
                };
            }
            match ctx.client.bucket_domains(&meta.bucket).await {
                Ok(d) if !d.is_empty() => opts.domain = Some(d[0].clone()),
                _ => {
                    return RunResult::Error {
                        message: format!("{e}（该空间也没有绑定可用的下载域名）"),
                    }
                }
            }
        }
    }
    let Some(dest) = meta.local_paths.first().map(PathBuf::from) else {
        return RunResult::Error {
            message: "未设置本地保存目录".into(),
        };
    };
    if let Err(e) = tokio::fs::create_dir_all(&dest).await {
        return RunResult::Error {
            message: format!("无法创建保存目录 {}: {e}", dest.display()),
        };
    }
    let (write_dest, stage, archive) = match opts.save_mode {
        SaveMode::Direct => (dest.clone(), None, None),
        SaveMode::Staging => {
            let root = staging_root(opts.staging_dir.as_deref(), &meta.id);
            match Stager::start(
                root.clone(),
                dest.clone(),
                opts.staging_limit_mb,
                ctx.progress.clone(),
                ctx.cancel.clone(),
            ) {
                Ok(st) => (root, Some(st), None),
                Err(e) => {
                    let message = format!("无法创建暂存目录 {}: {e}", root.display());
                    let _ = ctx.manifest.update_meta(|m| {
                        m.status = TaskStatus::Error;
                        m.last_error = Some(message.clone());
                    });
                    return RunResult::Error { message };
                }
            }
        }
        SaveMode::Archive => {
            let w = ArchiveWriter::start(
                dest.clone(),
                archive_prefix(&meta.bucket, &meta.id),
                opts.archive_volume_mb,
                ctx.progress.clone(),
            );
            (dest.clone(), None, Some(w))
        }
    };

    let recorder = Recorder::start(ctx.manifest.clone(), opts.max_attempts);
    let shared = Arc::new(Shared {
        ctx: ctx.clone(),
        opts: opts.clone(),
        dest: write_dest,
        final_dest: dest,
        stage: stage.clone(),
        archive: archive.clone(),
        base: meta.remote_base.clone(),
        bucket: meta.bucket.clone(),
        dirs: DirCache::default(),
        out: recorder.sender(),
        disk: Arc::new(Semaphore::new(DISK_WRITERS)),
        buffer: Arc::new(Semaphore::new(BUFFER_BUDGET_KB as usize)),
    });

    // 列举与下载并行
    let listing_done = Arc::new(AtomicBool::new(meta.list_done && meta.list_generation > 0));
    let list_handle = {
        let ctx = ctx.clone();
        let roots = meta.remote_prefixes.clone();
        let flag = listing_done.clone();
        let conc = opts.list_concurrency;
        tokio::spawn(async move {
            let r = run_remote_listing(&ctx, &roots, conc).await;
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
    let threshold = opts.multipart_threshold.max(1024 * 1024);
    let progress_conc = {
        let p = ctx.progress.clone();
        let a = small_aimd.clone();
        let cancel = ctx.cancel.clone();
        tokio::spawn(async move {
            loop {
                p.concurrency.store(a.limit() as u64, Ordering::Relaxed);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                    _ = cancel.cancelled() => break,
                }
            }
        })
    };

    let worker = |sh: Arc<Shared>, aimd: Arc<Aimd>, item: Item, large: bool| async move {
        download_item(&sh, &aimd, item, large).await
    };
    let small = pool(
        ctx.clone(),
        shared.out.clone(),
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
        shared.out.clone(),
        shared.clone(),
        large_aimd,
        threshold,
        u64::MAX,
        listing_done.clone(),
        true,
        worker,
    );
    tokio::join!(small, large);
    progress_conc.abort();
    // 先存本地再转存：等暂存区搬空（暂停时立即返回，剩下的下次接着搬）
    // 暂停时目标盘可能已经卡住：收尾各步最多等一会儿，不让"暂停"一直没反应
    let paused = ctx.cancel.is_cancelled();
    let grace = |secs: u64| {
        if paused {
            Duration::from_secs(secs)
        } else {
            Duration::MAX
        }
    };
    if let Some(st) = &stage {
        if tokio::time::timeout(grace(10), st.finish()).await.is_err() {
            tracing::warn!("暂停时转存没在 10 秒内停下，剩下的下次继续");
        }
    }
    let mut archive_error = None;
    if let Some(w) = &archive {
        match tokio::time::timeout(grace(10), w.finish()).await {
            Ok(Err(e)) => archive_error = Some(format!("关闭打包文件失败: {e}")),
            Ok(Ok(())) => {}
            // 打包文件末尾可能不完整，下次开始时会修整
            Err(_) => tracing::warn!("暂停时打包文件没在 10 秒内关闭"),
        }
    }

    let list_result = match tokio::time::timeout(grace(10), list_handle).await {
        Ok(r) => r.unwrap_or(ListOutcome::Failed("列举任务异常退出".into())),
        Err(_) => ListOutcome::Cancelled,
    };
    drop(shared);
    recorder.finish().await;
    let _ = ctx.manifest.recover_running();
    let _ = ctx.manifest.checkpoint();

    let result = finalize(&ctx, list_result);
    if !matches!(result, RunResult::Completed { .. }) {
        return result;
    }
    let p = &ctx.progress;
    let move_failed = p.move_failed.load(Ordering::Relaxed);
    let message = if move_failed > 0 {
        let why = p.move_error.lock().clone().unwrap_or_default();
        Some(format!(
            "{move_failed} 个文件转存到目标目录失败（{why}），仍在暂存目录里，继续任务会重新转存"
        ))
    } else {
        archive_error
    };
    if let Some(message) = message {
        let _ = ctx.manifest.update_meta(|m| {
            m.status = TaskStatus::Error;
            m.last_error = Some(message.clone());
        });
        return RunResult::Error { message };
    }
    result
}

pub(crate) fn finalize(ctx: &RunContext, list_result: ListOutcome) -> RunResult {
    if ctx.cancel.is_cancelled() {
        let _ = ctx.manifest.update_meta(|m| m.status = TaskStatus::Paused);
        return RunResult::Paused;
    }
    if let ListOutcome::Failed(msg) = list_result {
        let _ = ctx.manifest.update_meta(|m| {
            m.status = TaskStatus::Error;
            m.last_error = Some(msg.clone());
        });
        return RunResult::Error { message: msg };
    }
    let counts = ctx.manifest.counts().unwrap_or_default();
    if counts.pending > 0 {
        // 理论上不会发生；保持可继续状态
        let _ = ctx.manifest.update_meta(|m| m.status = TaskStatus::Paused);
        return RunResult::Paused;
    }
    let failed = counts.failed + counts.need_restore;
    let _ = ctx.manifest.update_meta(|m| {
        m.status = TaskStatus::Completed;
        m.last_error = if failed > 0 {
            Some(format!("{failed} 个文件失败"))
        } else {
            None
        };
    });
    RunResult::Completed { failed }
}

async fn download_item(sh: &Shared, aimd: &Aimd, item: Item, large: bool) -> Outcome {
    let id = item.id;
    let Some(rel) = key_to_relative(&item.key, &sh.base) else {
        return Outcome::Skipped {
            id,
            reason: "directory",
        };
    };
    let (Some(final_path), Some(real_path)) =
        (join_under(&sh.dest, &rel), join_under(&sh.final_dest, &rel))
    else {
        return Outcome::Failed {
            id,
            code: "invalid".into(),
            message: "非法路径".into(),
            retry: false,
        };
    };
    let rel_str = rel.to_string_lossy().into_owned();
    // 打包保存：小文件进 tar，不在目标盘上建目录和文件
    let to_archive = sh.archive.is_some() && !large && item.size <= BUFFERED_MAX;

    // 已存在文件处理（看用户的目标目录）
    let existing = if to_archive {
        None
    } else {
        tokio::fs::metadata(&real_path).await.ok()
    };
    if let Some(md) = existing {
        if md.is_file() {
            match sh.opts.overwrite {
                OverwritePolicy::Never => {
                    return Outcome::Skipped {
                        id,
                        reason: "exists",
                    }
                }
                OverwritePolicy::SkipSame if item.size > 0 && md.len() == item.size => {
                    let same = if sh.opts.verify_hash && qetag::looks_like_qetag(&item.etag) {
                        let p = real_path.clone();
                        tokio::task::spawn_blocking(move || qetag::of_file(&p))
                            .await
                            .ok()
                            .and_then(|r| r.ok())
                            .map(|h| h == item.etag)
                            .unwrap_or(false)
                    } else {
                        true
                    };
                    if same {
                        return Outcome::Skipped { id, reason: "same" };
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(parent) = final_path.parent().filter(|_| !to_archive) {
        if let Err(e) = sh.dirs.ensure(parent).await {
            let te = TransferError::Io(e);
            return Outcome::Failed {
                id,
                code: te.code(),
                message: te.message(),
                retry: false,
            };
        }
    }

    // 先存本地再转存：暂存区积压太多时在这里等转存腾出空间
    let staged_kb = match &sh.stage {
        Some(st) => st.reserve(item.size).await,
        None => 0,
    };
    if sh.ctx.cancel.is_cancelled() {
        if let Some(st) = &sh.stage {
            st.release(staged_kb);
        }
        return Outcome::Requeue { id };
    }

    sh.ctx.progress.track_start(&item.key, item.size);
    let mut attempt = 0u32;
    let result = loop {
        let r = if to_archive {
            download_to_archive(sh, &item, &rel_str).await
        } else if large {
            download_large(sh, &item, &final_path)
                .await
                .map(|n| (n, None))
        } else {
            download_small(sh, &item, &final_path)
                .await
                .map(|n| (n, None))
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
                if matches!(e, TransferError::Cancelled) || sh.ctx.cancel.is_cancelled() {
                    break Err(TransferError::Cancelled);
                }
                attempt += 1;
                if e.retryable() && attempt < sh.opts.max_attempts.max(1) {
                    tracing::debug!(key = %item.key, attempt, err = %e.message(), "重试");
                    tokio::select! {
                        _ = tokio::time::sleep(backoff(attempt)) => {}
                        _ = sh.ctx.cancel.cancelled() => break Err(TransferError::Cancelled),
                    }
                    continue;
                }
                break Err(e);
            }
        }
    };
    sh.ctx.progress.track_end(&item.key);

    if result.is_err() {
        if let Some(st) = &sh.stage {
            st.release(staged_kb);
        }
    }
    match result {
        Ok((bytes, volume)) => {
            // 内存缓冲的小文件在写盘时已设置修改时间
            if volume.is_none() && item.mtime_ms > 0 && (large || item.size > BUFFERED_MAX) {
                // 保留远端修改时间，便于用户按时间整理（失败不影响下载结果）
                let p = final_path.clone();
                let ms = item.mtime_ms;
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(f) = std::fs::File::options().write(true).open(&p) {
                        let _ = f.set_times(std::fs::FileTimes::new().set_modified(mtime(ms)));
                    }
                })
                .await;
            }
            sh.ctx.progress.files_done.fetch_add(1, Ordering::Relaxed);
            if let Some(st) = &sh.stage {
                st.push(rel.clone(), staged_kb);
            }
            let local_rel_path = match volume {
                // 打包保存：记成“分卷名/包内路径”，便于找到文件在哪个 tar 里
                Some(v) => format!("{v}/{}", rel_str.replace('\\', "/")),
                None => rel_str,
            };
            Outcome::Done {
                id,
                bytes,
                local_rel_path: Some(local_rel_path),
            }
        }
        Err(TransferError::Cancelled) => Outcome::Requeue { id },
        Err(TransferError::Client(ClientError::NeedRestore)) => Outcome::NeedRestore { id },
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

async fn url_for(sh: &Shared, key: &str) -> Result<String, TransferError> {
    Ok(sh
        .ctx
        .client
        .download_url(&sh.bucket, key, sh.opts.domain.as_deref(), URL_EXPIRES)
        .await?)
}

fn mtime(ms: i64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

/// 小文件：先完整下载到内存并校验，再占一个写盘名额一次写完。
///
/// 网络并发和磁盘并发分开：几百个请求同时在途时，只有少量文件在写盘，
/// 移动硬盘不会被几百个交错的小写入拖垮。默认直接写目标文件（省掉临时文件和改名，
/// 对 exFAT/NTFS 这类目录操作慢的文件系统很明显）；中途崩溃留下的是更短的残缺文件，
/// 续传时按大小不符重新下载。“从不覆盖”策略下仍用临时文件，避免残缺文件被当成已存在。
async fn download_buffered(
    sh: &Shared,
    item: &Item,
    final_path: &Path,
) -> Result<u64, TransferError> {
    let _mem = reserve_memory(sh, item).await?;
    let buf = fetch_to_memory(sh, item).await?;
    let n = buf.len() as u64;
    let p = &sh.ctx.progress;
    p.disk_waiting.fetch_add(1, Ordering::Relaxed);
    let permit = sh.disk.clone().acquire_owned().await;
    p.disk_waiting.fetch_sub(1, Ordering::Relaxed);
    let _disk = permit.map_err(|_| TransferError::Cancelled)?;
    let t1 = Instant::now();
    let path = final_path.to_path_buf();
    // 暂存区里必须只有完整文件（转存线程会搬走它看到的每个文件），所以暂存时总是先写临时文件再改名
    let direct = sh.opts.overwrite != OverwritePolicy::Never && sh.stage.is_none();
    let ms = item.mtime_ms;
    p.disk_begin();
    let r = tokio::task::spawn_blocking(move || write_whole(&path, &buf, direct, ms)).await;
    p.disk_end();
    r.map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))??;
    p.disk_ns
        .fetch_add(t1.elapsed().as_nanos() as u64, Ordering::Relaxed);
    p.disk_files.fetch_add(1, Ordering::Relaxed);
    Ok(n)
}

/// 打包保存：下载到内存并校验，交给 tar 写入线程顺序写进当前分卷。返回字节数和分卷名。
async fn download_to_archive(
    sh: &Shared,
    item: &Item,
    rel: &str,
) -> Result<(u64, Option<String>), TransferError> {
    let Some(w) = &sh.archive else {
        return Err(TransferError::Io(std::io::Error::other("打包写入未启动")));
    };
    let _mem = reserve_memory(sh, item).await?;
    let buf = fetch_to_memory(sh, item).await?;
    let n = buf.len() as u64;
    let p = &sh.ctx.progress;
    p.disk_waiting.fetch_add(1, Ordering::Relaxed);
    p.disk_begin();
    let r = w.append(rel.replace('\\', "/"), buf, item.mtime_ms).await;
    p.disk_end();
    p.disk_waiting.fetch_sub(1, Ordering::Relaxed);
    let volume = r.map_err(TransferError::Io)?;
    Ok((n, Some(volume)))
}

async fn reserve_memory(
    sh: &Shared,
    item: &Item,
) -> Result<tokio::sync::OwnedSemaphorePermit, TransferError> {
    let kb = (item.size.div_ceil(1024).max(1)).min(BUFFER_BUDGET_KB as u64) as u32;
    sh.buffer
        .clone()
        .acquire_many_owned(kb)
        .await
        .map_err(|_| TransferError::Cancelled)
}

/// 把一个小文件完整下载到内存，校验大小（和可选的 hash）。
async fn fetch_to_memory(sh: &Shared, item: &Item) -> Result<Vec<u8>, TransferError> {
    let p = &sh.ctx.progress;
    let t0 = Instant::now();
    let url = url_for(sh, &item.key).await?;
    let mut resp = sh.ctx.client.get(&url, None).await?;
    let mut buf: Vec<u8> = Vec::with_capacity(item.size as usize);
    let verify = sh.opts.verify_hash && qetag::looks_like_qetag(&item.etag);
    let mut hasher = verify.then(Qetag::new);
    while let Some(chunk) = resp.chunk().await? {
        if sh.ctx.cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        sh.ctx.rate.take(chunk.len()).await;
        if let Some(h) = hasher.as_mut() {
            h.update(&chunk);
        }
        buf.extend_from_slice(&chunk);
        p.add_bytes(chunk.len() as u64);
    }
    p.net_ns
        .fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
    p.net_files.fetch_add(1, Ordering::Relaxed);
    let n = buf.len() as u64;
    if item.size > 0 && n != item.size {
        return Err(TransferError::SizeMismatch {
            expected: item.size,
            got: n,
        });
    }
    if let Some(h) = hasher {
        if h.finish() != item.etag {
            return Err(TransferError::HashMismatch);
        }
    }
    Ok(buf)
}

fn write_whole(path: &Path, data: &[u8], direct: bool, mtime_ms: i64) -> std::io::Result<()> {
    use std::io::Write;
    let target = if direct {
        path.to_path_buf()
    } else {
        temp_path(path)
    };
    let res = (|| {
        let mut f = std::fs::File::create(&target)?;
        f.write_all(data)?;
        if mtime_ms > 0 {
            let _ = f.set_times(std::fs::FileTimes::new().set_modified(mtime(mtime_ms)));
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&target);
        return res;
    }
    if !direct {
        if let Err(e) = std::fs::rename(&target, path) {
            if cfg!(windows) && path.exists() {
                std::fs::remove_file(path)?;
                std::fs::rename(&target, path)?;
            } else {
                let _ = std::fs::remove_file(&target);
                return Err(e);
            }
        }
    }
    Ok(())
}

async fn download_small(sh: &Shared, item: &Item, final_path: &Path) -> Result<u64, TransferError> {
    if item.size <= BUFFERED_MAX {
        return download_buffered(sh, item, final_path).await;
    }
    let url = url_for(sh, &item.key).await?;
    let mut resp = sh.ctx.client.get(&url, None).await?;
    let tmp = temp_path(final_path);
    let file = tokio::fs::File::create(&tmp).await?;
    let mut w = BufWriter::with_capacity(256 * 1024, file);
    let verify = sh.opts.verify_hash && qetag::looks_like_qetag(&item.etag);
    let mut hasher = verify.then(Qetag::new);
    let mut n: u64 = 0;
    let res: Result<(), TransferError> = async {
        while let Some(chunk) = resp.chunk().await? {
            if sh.ctx.cancel.is_cancelled() {
                return Err(TransferError::Cancelled);
            }
            sh.ctx.rate.take(chunk.len()).await;
            w.write_all(&chunk).await?;
            if let Some(h) = hasher.as_mut() {
                h.update(&chunk);
            }
            n += chunk.len() as u64;
            sh.ctx.progress.add_bytes(chunk.len() as u64);
        }
        w.flush().await?;
        Ok(())
    }
    .await;
    drop(w);
    if let Err(e) = res {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    if item.size > 0 && n != item.size {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(TransferError::SizeMismatch {
            expected: item.size,
            got: n,
        });
    }
    if let Some(h) = hasher {
        if h.finish() != item.etag {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(TransferError::HashMismatch);
        }
    }
    replace_file(&tmp, final_path).await?;
    Ok(n)
}

async fn download_large(sh: &Shared, item: &Item, final_path: &Path) -> Result<u64, TransferError> {
    let size = item.size;
    let part_size = sh.opts.part_size.max(1024 * 1024);
    let parts = size.div_ceil(part_size) as u32;
    let tmp = temp_path(final_path);
    let m = sh.ctx.manifest.clone();
    let id = item.id;

    // 分片大小变化或内容变化（bytes_done 归零）时丢弃旧分片
    let session = m.upload_session(id).ok().flatten();
    let stale = item.bytes_done == 0
        || session
            .as_ref()
            .map(|(_, ps)| *ps != part_size)
            .unwrap_or(true)
        || !tmp.exists();
    if stale {
        let _ = m.clear_parts(id);
        let _ = tokio::fs::remove_file(&tmp).await;
        let _ = m.save_upload_session(id, "download", part_size);
    }
    let done: HashSet<u32> = m
        .done_parts(id)
        .unwrap_or_default()
        .into_iter()
        .map(|(i, _)| i)
        .collect();
    {
        let f = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&tmp)
            .await?;
        if f.metadata().await?.len() != size {
            f.set_len(size).await?;
        }
    }
    let url = Arc::new(url_for(sh, &item.key).await?);
    let done_bytes = Arc::new(std::sync::atomic::AtomicU64::new(
        done.iter().map(|i| part_len(*i, part_size, size)).sum(),
    ));
    let sem = Arc::new(Semaphore::new(sh.opts.part_concurrency.max(1)));
    let mut set: JoinSet<Result<(), TransferError>> = JoinSet::new();
    for idx in 0..parts {
        if done.contains(&idx) {
            continue;
        }
        let permit = tokio::select! {
            p = sem.clone().acquire_owned() => p.expect("semaphore"),
            _ = sh.ctx.cancel.cancelled() => { set.abort_all(); return Err(TransferError::Cancelled); }
        };
        let start = idx as u64 * part_size;
        let end = (start + part_size).min(size) - 1;
        let client = sh.ctx.client.clone();
        let url = url.clone();
        let tmp = tmp.clone();
        let ctx = sh.ctx.clone();
        let m = m.clone();
        let done_bytes = done_bytes.clone();
        let key = item.key.clone();
        set.spawn(async move {
            let _permit = permit;
            let mut attempt = 0;
            loop {
                match fetch_part(&ctx, &client, &url, &tmp, start, end).await {
                    Ok(()) => break,
                    Err(e) if e.retryable() && attempt < 5 && !ctx.cancel.is_cancelled() => {
                        attempt += 1;
                        tokio::time::sleep(backoff(attempt)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
            let total = done_bytes.fetch_add(end - start + 1, Ordering::Relaxed) + end - start + 1;
            ctx.progress.track_update(&key, total);
            tokio::task::spawn_blocking(move || m.mark_part(id, idx, None, total))
                .await
                .map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))?
                .map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))?;
            Ok(())
        });
        while let Some(r) = set.try_join_next() {
            if let Ok(Err(e)) = r {
                set.abort_all();
                return Err(e);
            }
        }
    }
    while let Some(r) = set.join_next().await {
        match r {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                set.abort_all();
                return Err(e);
            }
            Err(e) if e.is_cancelled() => return Err(TransferError::Cancelled),
            Err(e) => return Err(TransferError::Io(std::io::Error::other(e.to_string()))),
        }
    }
    let len = tokio::fs::metadata(&tmp).await?.len();
    if len != size {
        return Err(TransferError::SizeMismatch {
            expected: size,
            got: len,
        });
    }
    if sh.opts.verify_hash && qetag::looks_like_qetag(&item.etag) {
        let p = tmp.clone();
        let h = tokio::task::spawn_blocking(move || qetag::of_file(&p))
            .await
            .map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))??;
        if h != item.etag {
            let _ = m.clear_parts(id);
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(TransferError::HashMismatch);
        }
    }
    replace_file(&tmp, final_path).await?;
    Ok(size)
}

fn part_len(idx: u32, part_size: u64, size: u64) -> u64 {
    let start = idx as u64 * part_size;
    (start + part_size).min(size).saturating_sub(start)
}

async fn fetch_part(
    ctx: &RunContext,
    client: &kodo_client::Client,
    url: &str,
    tmp: &Path,
    start: u64,
    end: u64,
) -> Result<(), TransferError> {
    let mut resp = client.get(url, Some((start, end))).await?;
    let mut f = tokio::fs::OpenOptions::new().write(true).open(tmp).await?;
    f.seek(std::io::SeekFrom::Start(start)).await?;
    let mut w = BufWriter::with_capacity(256 * 1024, f);
    let mut n = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        if ctx.cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        ctx.rate.take(chunk.len()).await;
        w.write_all(&chunk).await?;
        n += chunk.len() as u64;
        ctx.progress.add_bytes(chunk.len() as u64);
    }
    w.flush().await?;
    let expected = end - start + 1;
    if n != expected {
        return Err(TransferError::SizeMismatch { expected, got: n });
    }
    Ok(())
}
