//! 下载落盘的两种替代方式：
//!
//! - **先存本地再转存**（[`Stager`]）：下载先写进本机暂存目录（通常是内置 SSD），后台少量线程
//!   按目标盘能承受的速度把文件搬过去。网络不再被慢盘拖住；暂存区有积压上限，满了下载就等一等。
//!   暂存区里只放完整文件（临时文件写完再改名），所以中断后重新扫描暂存目录即可接着搬。
//! - **打包保存**（[`ArchiveWriter`]）：小文件按顺序写进 tar 分卷，目标盘只做大块顺序写，
//!   不再为每个小文件建目录项。中断后先把最后一个分卷修整成合法 tar，再从新分卷继续。

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::progress::Progress;

/// 暂存目录里临时文件的后缀（与 `kodo_core::path::temp_path` 一致）。
const TMP_SUFFIX: &str = ".kodotmp";
/// 同时搬运的文件数。目标盘慢时并发多了反而更慢。
const MOVERS: usize = 4;

// ---------------------------------------------------------------------------
// 先存本地再转存
// ---------------------------------------------------------------------------

/// 一个待搬运的文件：相对路径，以及下载时从积压额度里占用的 KB（扫描出来的遗留文件为 0）。
type MoveJob = (PathBuf, u32);

pub struct Stager {
    pub root: PathBuf,
    tx: Mutex<Option<mpsc::UnboundedSender<MoveJob>>>,
    /// 积压额度（KB）。
    budget: Arc<Semaphore>,
    limit_kb: u32,
    handle: Mutex<Option<JoinHandle<()>>>,
    progress: Arc<Progress>,
}

/// 默认暂存目录：系统缓存目录下的 RustKodo/staging。
pub fn default_staging_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        })
        .or_else(|| {
            std::env::var_os("HOME").map(|h| {
                let h = PathBuf::from(h);
                if cfg!(target_os = "macos") {
                    h.join("Library").join("Caches")
                } else {
                    h.join(".cache")
                }
            })
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join("RustKodo").join("staging")
}

/// 某个任务的暂存目录。
pub fn staging_root(staging_dir: Option<&str>, task_id: &str) -> PathBuf {
    let base = staging_dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_staging_dir);
    base.join(task_id)
}

impl Stager {
    /// 启动搬运：先扫描暂存目录里上次没搬完的文件，再接收新下载完成的文件。
    pub fn start(
        root: PathBuf,
        dest: PathBuf,
        limit_mb: u64,
        progress: Arc<Progress>,
        cancel: CancellationToken,
    ) -> io::Result<Arc<Self>> {
        fs::create_dir_all(&root)?;
        progress.move_pending.store(0, Ordering::Relaxed);
        progress.move_failed.store(0, Ordering::Relaxed);
        *progress.move_error.lock() = None;
        let limit_kb = (limit_mb.max(64) * 1024).min(u32::MAX as u64 / 2) as u32;
        let (tx, rx) = mpsc::unbounded_channel::<MoveJob>();
        let budget = Arc::new(Semaphore::new(limit_kb as usize));
        // 扫描遗留文件
        {
            let tx = tx.clone();
            let root = root.clone();
            let p = progress.clone();
            std::thread::spawn(move || {
                for e in walkdir::WalkDir::new(&root)
                    .min_depth(1)
                    .into_iter()
                    .filter_map(|e| e.ok())
                {
                    if !e.file_type().is_file() {
                        continue;
                    }
                    let name = e.file_name().to_string_lossy();
                    // 下载中的临时文件不动，结束时统一清理
                    if name.ends_with(TMP_SUFFIX) {
                        continue;
                    }
                    if let Ok(rel) = e.path().strip_prefix(&root) {
                        p.move_pending.fetch_add(1, Ordering::Relaxed);
                        if tx.send((rel.to_path_buf(), 0)).is_err() {
                            break;
                        }
                    }
                }
            });
        }
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        let mut workers = Vec::new();
        for _ in 0..MOVERS {
            let rx = rx.clone();
            let root = root.clone();
            let dest = dest.clone();
            let budget = budget.clone();
            let p = progress.clone();
            let cancel = cancel.clone();
            workers.push(tokio::spawn(async move {
                loop {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let job = {
                        let mut r = rx.lock().await;
                        tokio::select! {
                            j = r.recv() => j,
                            _ = cancel.cancelled() => None,
                        }
                    };
                    let Some((rel, kb)) = job else { break };
                    let src = root.join(&rel);
                    let dst = dest.join(&rel);
                    let t0 = Instant::now();
                    let mut res = Ok(false);
                    for attempt in 0..3u32 {
                        let (s, d) = (src.clone(), dst.clone());
                        res = tokio::task::spawn_blocking(move || move_file(&s, &d))
                            .await
                            .unwrap_or_else(|e| Err(io::Error::other(e.to_string())));
                        if res.is_ok() || cancel.is_cancelled() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(500 * (attempt as u64 + 1))).await;
                    }
                    match res {
                        Ok(true) => {
                            p.moved_files.fetch_add(1, Ordering::Relaxed);
                            p.move_ns
                                .fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                        }
                        Ok(false) => {} // 已被别的线程搬走
                        Err(e) => {
                            tracing::warn!(path = %src.display(), err = %e, "转存失败");
                            p.move_failed.fetch_add(1, Ordering::Relaxed);
                            *p.move_error.lock() = Some(e.to_string());
                        }
                    }
                    p.move_pending.fetch_sub(1, Ordering::Relaxed);
                    if kb > 0 {
                        budget.add_permits(kb as usize);
                    }
                }
            }));
        }
        let handle = tokio::spawn(async move {
            for w in workers {
                let _ = w.await;
            }
        });
        Ok(Arc::new(Self {
            root,
            tx: Mutex::new(Some(tx)),
            budget,
            limit_kb,
            handle: Mutex::new(Some(handle)),
            progress,
        }))
    }

    /// 为即将下载的文件占用积压额度；暂存区满了会在这里等。返回占用的 KB。
    pub async fn reserve(&self, size: u64) -> u32 {
        let kb = (size.div_ceil(1024).max(1)).min(self.limit_kb as u64) as u32;
        match self.budget.clone().acquire_many_owned(kb).await {
            Ok(p) => {
                p.forget();
                kb
            }
            Err(_) => 0,
        }
    }

    /// 下载失败或取消时归还额度。
    pub fn release(&self, kb: u32) {
        if kb > 0 {
            self.budget.add_permits(kb as usize);
        }
    }

    /// 文件已完整写进暂存区，交给搬运线程。
    pub fn push(&self, rel: PathBuf, kb: u32) {
        let tx = self.tx.lock().clone();
        match tx {
            Some(tx) => {
                self.progress.move_pending.fetch_add(1, Ordering::Relaxed);
                if tx.send((rel, kb)).is_err() {
                    self.progress.move_pending.fetch_sub(1, Ordering::Relaxed);
                }
            }
            None => self.release(kb),
        }
    }

    /// 不再有新文件：等搬运线程把队列搬完（被取消时立即返回，剩下的留在暂存区下次接着搬）。
    pub async fn finish(&self) {
        self.tx.lock().take();
        let h = self.handle.lock().take();
        if let Some(h) = h {
            let _ = h.await;
        }
        let root = self.root.clone();
        let _ = tokio::task::spawn_blocking(move || cleanup_staging(&root)).await;
    }
}

/// 把暂存文件搬到目标位置。同一个盘直接改名；跨盘先复制（直接覆盖目标，省掉临时文件和改名），
/// 保留修改时间，再删掉暂存文件。复制到一半中断时暂存文件还在，下次会重新复制。
/// 返回 false 表示源文件已经不在（被另一个线程搬走了）。
fn move_file(src: &Path, dst: &Path) -> io::Result<bool> {
    let md = match fs::metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(src, dst).is_ok() {
        return Ok(true);
    }
    match fs::copy(src, dst) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound && !src.exists() => return Ok(false),
        Err(e) => return Err(e),
    }
    if let Ok(t) = md.modified() {
        if let Ok(f) = File::options().write(true).open(dst) {
            let _ = f.set_times(fs::FileTimes::new().set_modified(t));
        }
    }
    match fs::remove_file(src) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

/// 搬完后清理暂存目录：删掉临时文件和空目录（不删完整文件）。
pub fn cleanup_staging(root: &Path) {
    let mut dirs = Vec::new();
    for e in walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if e.file_type().is_dir() {
            dirs.push(e.path().to_path_buf());
        } else if e.file_name().to_string_lossy().ends_with(TMP_SUFFIX) {
            let _ = fs::remove_file(e.path());
        }
    }
    // 由深到浅删空目录（非空的 remove_dir 会失败，正好保留）
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = fs::remove_dir(&d);
    }
}

/// 暂存目录里还没搬走的文件数（不含临时文件）。
pub fn staged_file_count(root: &Path) -> u64 {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_type().is_file() && !e.file_name().to_string_lossy().ends_with(TMP_SUFFIX)
        })
        .count() as u64
}

// ---------------------------------------------------------------------------
// 打包保存（tar 分卷）
// ---------------------------------------------------------------------------

struct Entry {
    path: String,
    data: Vec<u8>,
    mtime_ms: i64,
    done: oneshot::Sender<io::Result<String>>,
}

pub struct ArchiveWriter {
    tx: Mutex<Option<mpsc::Sender<Entry>>>,
    handle: Mutex<Option<JoinHandle<io::Result<()>>>>,
}

/// 分卷文件名前缀：`<空间名>-<任务号前 8 位>`。
pub fn archive_prefix(bucket: &str, task_id: &str) -> String {
    let short: String = task_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let b: String = bucket
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{b}-{short}")
}

impl ArchiveWriter {
    pub fn start(
        dest: PathBuf,
        prefix: String,
        volume_mb: u64,
        progress: Arc<Progress>,
    ) -> Arc<Self> {
        let (tx, mut rx) = mpsc::channel::<Entry>(64);
        let limit = volume_mb.max(16) * 1024 * 1024;
        let handle = tokio::task::spawn_blocking(move || -> io::Result<()> {
            let mut vol = Volumes::open(dest, prefix, limit)?;
            while let Some(e) = rx.blocking_recv() {
                let t0 = Instant::now();
                let r = vol.append(&e.path, &e.data, e.mtime_ms);
                progress
                    .disk_ns
                    .fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                progress.disk_files.fetch_add(1, Ordering::Relaxed);
                let _ = e.done.send(r);
            }
            vol.close()
        });
        Arc::new(Self {
            tx: Mutex::new(Some(tx)),
            handle: Mutex::new(Some(handle)),
        })
    }

    /// 把一个文件写进当前分卷，写完返回分卷文件名。
    pub async fn append(&self, path: String, data: Vec<u8>, mtime_ms: i64) -> io::Result<String> {
        let tx = self.tx.lock().clone();
        let Some(tx) = tx else {
            return Err(io::Error::other("打包写入已结束"));
        };
        let (done, rx) = oneshot::channel();
        tx.send(Entry {
            path,
            data,
            mtime_ms,
            done,
        })
        .await
        .map_err(|_| io::Error::other("打包写入线程已退出"))?;
        rx.await
            .unwrap_or_else(|_| Err(io::Error::other("打包写入线程已退出")))
    }

    /// 写完结尾标记并关闭当前分卷。
    pub async fn finish(&self) -> io::Result<()> {
        self.tx.lock().take();
        let h = self.handle.lock().take();
        match h {
            Some(h) => h
                .await
                .unwrap_or_else(|e| Err(io::Error::other(e.to_string()))),
            None => Ok(()),
        }
    }
}

struct Volumes {
    dest: PathBuf,
    prefix: String,
    limit: u64,
    next_index: u32,
    cur: Option<(File, String, u64)>,
}

impl Volumes {
    fn open(dest: PathBuf, prefix: String, limit: u64) -> io::Result<Self> {
        fs::create_dir_all(&dest)?;
        // 找到已有分卷，修整最后一个，新数据写进下一个
        let mut max = 0u32;
        for e in fs::read_dir(&dest)?.flatten() {
            if let Some(i) = volume_index(&e.file_name().to_string_lossy(), &prefix) {
                max = max.max(i);
            }
        }
        if max > 0 {
            repair_tar(&dest.join(volume_name(&prefix, max)))?;
        }
        Ok(Self {
            dest,
            prefix,
            limit,
            next_index: max + 1,
            cur: None,
        })
    }

    fn append(&mut self, path: &str, data: &[u8], mtime_ms: i64) -> io::Result<String> {
        if self.cur.as_ref().is_some_and(|c| c.2 >= self.limit) {
            self.close()?;
        }
        if self.cur.is_none() {
            let name = volume_name(&self.prefix, self.next_index);
            self.next_index += 1;
            let f = File::create(self.dest.join(&name))?;
            self.cur = Some((f, name, 0));
        }
        let (f, name, written) = self.cur.as_mut().expect("volume open");
        let start = *written;
        let r = write_entry(f, path, data, mtime_ms);
        match r {
            Ok(n) => {
                *written += n;
                Ok(name.clone())
            }
            Err(e) => {
                // 写到一半失败（如磁盘满）：截掉这个残缺条目，保证分卷始终是合法的 tar
                let _ = f.set_len(start);
                let _ = f.seek(SeekFrom::Start(start));
                Err(e)
            }
        }
    }

    fn close(&mut self) -> io::Result<()> {
        if let Some((mut f, _, _)) = self.cur.take() {
            f.write_all(&[0u8; 1024])?;
            f.sync_all()?;
        }
        Ok(())
    }
}

fn volume_name(prefix: &str, i: u32) -> String {
    format!("{prefix}-{i:04}.tar")
}

fn volume_index(name: &str, prefix: &str) -> Option<u32> {
    let rest = name.strip_prefix(prefix)?.strip_prefix('-')?;
    let num = rest.strip_suffix(".tar")?;
    if num.len() < 4 || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num.parse().ok()
}

fn octal(field: &mut [u8], v: u64) {
    let w = field.len() - 1;
    let s = format!("{v:0w$o}");
    let s = &s.as_bytes()[s.len().saturating_sub(w)..];
    field[..w].copy_from_slice(s);
    field[w] = 0;
}

fn header(name: &[u8], size: u64, mtime: u64, typeflag: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    let n = name.len().min(100);
    h[..n].copy_from_slice(&name[..n]);
    octal(&mut h[100..108], 0o644);
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime);
    h[148..156].fill(b' ');
    h[156] = typeflag;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let sum: u32 = h.iter().map(|&b| b as u32).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    h
}

fn pad(n: u64) -> usize {
    ((512 - (n % 512)) % 512) as usize
}

/// ASCII 且不超过 100 字节的路径直接放进 ustar 头；否则前面加一条 PAX 记录保存完整 UTF-8 路径
/// （Windows 自带 tar、7-Zip、macOS 归档实用工具都认）。返回写入的字节数。
fn write_entry<W: Write>(w: &mut W, path: &str, data: &[u8], mtime_ms: i64) -> io::Result<u64> {
    let mtime = (mtime_ms.max(0) / 1000) as u64;
    let mut out: Vec<u8> = Vec::with_capacity(data.len() + 2048);
    let short = path.is_ascii() && path.len() <= 100;
    if !short {
        let rec = pax_record("path", path);
        out.extend_from_slice(&header(b"././@PaxHeader", rec.len() as u64, mtime, b'x'));
        out.extend_from_slice(&rec);
        out.resize(out.len() + pad(rec.len() as u64), 0);
    }
    let fallback = ascii_fallback(path);
    out.extend_from_slice(&header(fallback.as_bytes(), data.len() as u64, mtime, b'0'));
    w.write_all(&out)?;
    w.write_all(data)?;
    let p = pad(data.len() as u64);
    if p > 0 {
        w.write_all(&[0u8; 512][..p])?;
    }
    Ok((out.len() + data.len() + p) as u64)
}

fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let body = format!(" {key}={value}\n");
    let mut len = body.len() + 1;
    loop {
        let total = len.to_string().len() + body.len();
        if total == len {
            break;
        }
        len = total;
    }
    format!("{len}{body}").into_bytes()
}

/// 不支持 PAX 的旧工具看到的名字：只保留 ASCII，截到 100 字节以内（取末尾，保留扩展名）。
fn ascii_fallback(path: &str) -> String {
    let s: String = path
        .chars()
        .map(|c| if c.is_ascii() && c != '\0' { c } else { '_' })
        .collect();
    if s.len() <= 100 {
        s
    } else {
        s[s.len() - 100..].to_string()
    }
}

/// 修整中断时留下的分卷：截掉最后一个不完整的条目，补上结尾标记。已经完整的分卷不动。
pub fn repair_tar(path: &Path) -> io::Result<()> {
    let mut f = File::options().read(true).write(true).open(path)?;
    let len = f.metadata()?.len();
    let mut off = 0u64;
    let mut good = 0u64;
    let mut pending: Option<u64> = None;
    let mut h = [0u8; 512];
    loop {
        if off + 512 > len {
            break;
        }
        f.seek(SeekFrom::Start(off))?;
        f.read_exact(&mut h)?;
        if h.iter().all(|&b| b == 0) {
            // 已有结尾标记
            return Ok(());
        }
        let size = parse_octal(&h[124..136]);
        let Some(size) = size else { break };
        let end = off + 512 + size + pad(size) as u64;
        if end > len {
            break;
        }
        match h[156] {
            b'x' | b'g' | b'L' | b'K' => {
                pending.get_or_insert(off);
            }
            _ => {
                pending = None;
                good = end;
            }
        }
        off = end;
    }
    f.set_len(good)?;
    f.seek(SeekFrom::Start(good))?;
    f.write_all(&[0u8; 1024])?;
    f.sync_all()
}

fn parse_octal(b: &[u8]) -> Option<u64> {
    let s: String = b
        .iter()
        .take_while(|&&c| c != 0 && c != b' ')
        .map(|&c| c as char)
        .collect();
    let s = s.trim();
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 8).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 简单读取 tar（支持 PAX path），返回 (路径, 内容)。
    fn read_tar(p: &Path) -> Vec<(String, Vec<u8>)> {
        let data = fs::read(p).unwrap();
        let mut out = Vec::new();
        let mut off = 0usize;
        let mut pax_path: Option<String> = None;
        while off + 512 <= data.len() {
            let h = &data[off..off + 512];
            if h.iter().all(|&b| b == 0) {
                break;
            }
            let size = parse_octal(&h[124..136]).unwrap() as usize;
            let body = &data[off + 512..off + 512 + size];
            match h[156] {
                b'x' => {
                    let s = String::from_utf8(body.to_vec()).unwrap();
                    let rec = s.split_once(' ').unwrap().1;
                    pax_path = Some(rec.strip_prefix("path=").unwrap().trim_end().to_string());
                }
                _ => {
                    let name = pax_path.take().unwrap_or_else(|| {
                        String::from_utf8_lossy(&h[..100])
                            .trim_end_matches('\0')
                            .to_string()
                    });
                    out.push((name, body.to_vec()));
                }
            }
            off += 512 + size + pad(size as u64);
        }
        out
    }

    #[test]
    fn pax_record_length_is_self_consistent() {
        for v in ["a", "目录/文件.jpg", &"x".repeat(200), &"y".repeat(9990)] {
            let r = pax_record("path", v);
            let s = String::from_utf8(r.clone()).unwrap();
            let n: usize = s.split_once(' ').unwrap().0.parse().unwrap();
            assert_eq!(n, r.len());
        }
    }

    #[test]
    fn writes_valid_tar_with_long_and_unicode_names() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.tar");
        let mut f = File::create(&p).unwrap();
        let long = format!("{}/end.txt", "深".repeat(60));
        write_entry(&mut f, "short.txt", b"hello", 1_700_000_000_000).unwrap();
        write_entry(&mut f, &long, &[7u8; 1000], 0).unwrap();
        write_entry(&mut f, "empty", b"", 0).unwrap();
        f.write_all(&[0u8; 1024]).unwrap();
        drop(f);
        let got = read_tar(&p);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], ("short.txt".to_string(), b"hello".to_vec()));
        assert_eq!(got[1].0, long);
        assert_eq!(got[1].1, vec![7u8; 1000]);
        assert_eq!(got[2].1.len(), 0);
        // 与系统 tar 互通（有的话）
        if let Ok(o) = std::process::Command::new("tar")
            .arg("-tf")
            .arg(&p)
            .output()
        {
            if o.status.success() {
                let list = String::from_utf8_lossy(&o.stdout);
                assert!(list.contains("short.txt"));
                assert!(list.contains("end.txt"));
            }
        }
    }

    #[test]
    fn repair_truncates_partial_entry() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b.tar");
        let mut f = File::create(&p).unwrap();
        write_entry(&mut f, "one", &[1u8; 700], 0).unwrap();
        let good = f.stream_position().unwrap();
        write_entry(&mut f, "目录/二", &[2u8; 3000], 0).unwrap();
        drop(f);
        // 模拟中断：第二个条目只写了一半
        let f = File::options().write(true).open(&p).unwrap();
        f.set_len(good + 900).unwrap();
        drop(f);
        repair_tar(&p).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().len(), good + 1024);
        let got = read_tar(&p);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "one");
        // 已经完整的分卷再修整不变
        repair_tar(&p).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().len(), good + 1024);
    }

    #[test]
    fn volumes_rotate_and_resume() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = Volumes::open(dir.path().to_path_buf(), "bk-abc".into(), 16 * 1024).unwrap();
        for i in 0..10 {
            v.append(&format!("f{i}"), &[i as u8; 5000], 0).unwrap();
        }
        // 模拟崩溃：不写结尾标记
        drop(v);
        let mut v = Volumes::open(dir.path().to_path_buf(), "bk-abc".into(), 16 * 1024).unwrap();
        let name = v.append("after", b"x", 0).unwrap();
        v.close().unwrap();
        let mut names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(name, *names.last().unwrap());
        let mut total = 0;
        for n in &names {
            total += read_tar(&dir.path().join(n)).len();
        }
        assert_eq!(total, 11);
        assert_eq!(volume_index("bk-abc-0003.tar", "bk-abc"), Some(3));
        assert_eq!(volume_index("bk-abcd-0003.tar", "bk-abc"), None);
    }

    #[test]
    fn move_file_preserves_mtime_and_removes_source() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("s/a/b.txt");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, b"data").unwrap();
        let t = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        File::options()
            .write(true)
            .open(&src)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(t))
            .unwrap();
        let dst = dir.path().join("d/a/b.txt");
        assert!(move_file(&src, &dst).unwrap());
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"data");
        assert_eq!(fs::metadata(&dst).unwrap().modified().unwrap(), t);
        assert!(!move_file(&src, &dst).unwrap());
    }
}
