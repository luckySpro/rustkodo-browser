//! 速度诊断：目标盘是什么、接在哪种接口上，磁盘写小文件和网络下载各有多快，瓶颈在哪边。
//!
//! 只读远端；磁盘测速在目标目录下建一个临时子目录，测完删除。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kodo_client::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

/// 目标盘信息。字段取不到时为 None，不猜测。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskInfo {
    pub path: String,
    pub mount_point: Option<String>,
    pub device: Option<String>,
    pub model: Option<String>,
    /// 文件系统：APFS、exFAT、NTFS、ext4 …
    pub filesystem: Option<String>,
    /// 连接方式：USB、Thunderbolt、NVMe、SATA、PCI-Express、Apple Fabric（内置）…
    pub bus: Option<String>,
    pub external: Option<bool>,
    pub solid_state: Option<bool>,
    /// 系统报告的原始 USB 速率字符串。
    pub usb_speed_raw: Option<String>,
    /// 归一化的 USB 版本说明，如 “USB 3.x Gen 1（5 Gb/s）”。
    pub usb_version: Option<String>,
    /// 接口理论上限（MB/s），用于和实测比较。
    pub link_limit_mb: Option<f64>,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskBench {
    pub small_files: u32,
    pub small_file_kb: u32,
    pub small_files_per_sec: f64,
    pub seq_mb: u32,
    pub seq_mb_per_sec: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NetBench {
    /// “七牛 S3 源站” 或绑定域名。
    pub label: String,
    pub host: String,
    pub files: u32,
    pub errors: u32,
    pub bytes: u64,
    pub secs: f64,
    pub files_per_sec: f64,
    pub mb_per_sec: f64,
    pub avg_ms: f64,
    pub first_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bottleneck {
    Disk,
    Network,
    Balanced,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagReport {
    pub disk: DiskInfo,
    pub disk_bench: Option<DiskBench>,
    pub disk_error: Option<String>,
    pub net: Vec<NetBench>,
    pub bottleneck: Bottleneck,
    /// 一句话结论。
    pub verdict: String,
    pub tips: Vec<String>,
    /// 测试用的样本文件数与平均大小。
    pub sample_files: u32,
    pub sample_avg_kb: f64,
}

/// 完整诊断。`samples` 是任务里的小文件 (key, size)。
pub async fn diagnose(
    client: &Client,
    bucket: &str,
    dest: &Path,
    samples: Vec<(String, u64)>,
    concurrency: usize,
) -> DiagReport {
    let dest = dest.to_path_buf();
    let d2 = dest.clone();
    let disk = tokio::task::spawn_blocking(move || disk_info(&d2))
        .await
        .unwrap_or_default();

    let avg = if samples.is_empty() {
        64 * 1024
    } else {
        samples.iter().map(|s| s.1).sum::<u64>() / samples.len() as u64
    };
    let file_kb = (avg / 1024).clamp(4, 4096) as u32;
    let d3 = dest.clone();
    let (disk_bench, disk_error) =
        match tokio::task::spawn_blocking(move || disk_bench(&d3, file_kb)).await {
            Ok(Ok(b)) => (Some(b), None),
            Ok(Err(e)) => (None, Some(e)),
            Err(e) => (None, Some(e.to_string())),
        };

    let mut net = Vec::new();
    if !samples.is_empty() {
        net.push(net_bench(client, bucket, &samples, None, concurrency).await);
        if let Ok(domains) = client.bucket_domains(bucket).await {
            for d in domains.into_iter().take(2) {
                net.push(net_bench(client, bucket, &samples, Some(&d), concurrency).await);
            }
        }
    }

    let (bottleneck, verdict, tips) = conclude(&disk, disk_bench.as_ref(), &net);
    DiagReport {
        disk,
        disk_bench,
        disk_error,
        net,
        bottleneck,
        verdict,
        tips,
        sample_files: samples.len() as u32,
        sample_avg_kb: (avg as f64 / 1024.0 * 10.0).round() / 10.0,
    }
}

// ---------------------------------------------------------------- 结论

fn conclude(
    disk: &DiskInfo,
    bench: Option<&DiskBench>,
    net: &[NetBench],
) -> (Bottleneck, String, Vec<String>) {
    let mut tips = Vec::new();
    let best_net = net
        .iter()
        .filter(|n| n.files > 0)
        .max_by(|a, b| a.files_per_sec.total_cmp(&b.files_per_sec));
    let src = net.first().filter(|n| n.files > 0);

    // 接口与文件系统的固有问题，先列出来
    if let Some(v) = &disk.usb_version {
        if v.contains("USB 2.0") || v.contains("USB 1") {
            tips.push(format!(
                "目标盘接在 {v} 上，理论上限约 35 MB/s。换到 USB 3 接口（蓝色或标 SS 的口）并使用 USB 3 数据线。"
            ));
        }
    }
    let fs = disk.filesystem.clone().unwrap_or_default().to_lowercase();
    if disk.external == Some(true)
        && (fs.contains("exfat") || fs.contains("fat32") || fs.contains("msdos"))
    {
        tips.push(format!(
            "目标盘是 {}，这类文件系统在同一个文件夹里放几万个文件时，每新建一个文件都要扫描目录，越下越慢。可以先下到内置硬盘再整体拷过去，或把移动硬盘格式化成 APFS（仅 Mac 使用时）。",
            disk.filesystem.clone().unwrap_or_default()
        ));
    }
    if fs.contains("ntfs") && cfg!(target_os = "macos") {
        tips.push("目标盘是 NTFS，Mac 上依赖第三方驱动写入，写小文件通常很慢。".into());
    }
    if disk.solid_state == Some(false)
        && bench.map(|b| b.small_files_per_sec < 500.0).unwrap_or(true)
    {
        tips.push(
            "目标盘是机械硬盘，写大量小文件时磁头来回寻道，每秒通常只有几十到几百个文件。".into(),
        );
    }

    let Some(b) = bench else {
        return (
            Bottleneck::Unknown,
            "磁盘测速失败，无法判断瓶颈。".into(),
            tips,
        );
    };
    let Some(n) = best_net else {
        return (
            Bottleneck::Unknown,
            "网络测速没有成功下载任何文件，请检查网络或账号权限。".into(),
            tips,
        );
    };

    if let (Some(src), true) = (src, net.len() > 1) {
        if n.host != src.host && n.files_per_sec > src.files_per_sec * 1.3 {
            tips.push(format!(
                "绑定域名 {} 比七牛源站快 {:.0}%：可在任务选项的“下载域名”里填它（走 CDN 可能产生 CDN 流量费用）。",
                n.host,
                (n.files_per_sec / src.files_per_sec.max(0.01) - 1.0) * 100.0
            ));
        }
    }

    let d = b.small_files_per_sec;
    let w = n.files_per_sec;
    if d < w * 0.8 {
        if disk.external == Some(true) && b.seq_mb_per_sec > 0.0 && b.seq_mb_per_sec < 30.0 {
            tips.push(format!(
                "顺序写入只有 {:.1} MB/s，比 USB 2.0 的约 35 MB/s 还低，说明盘本身或接口有问题：换一个 USB 3 接口和数据线再测；如果是 U 盘或移动固态盘，用 H2testw 等工具核对一下真实容量。",
                b.seq_mb_per_sec
            ));
        }
        if cfg!(windows) {
            tips.push(
                "Windows Defender 会逐个扫描新建的文件：在“病毒和威胁防护 → 排除项”里加上保存目录，再测一次。".into(),
            );
        }
        tips.push(
            "在任务选项里把“保存方式”改成“先存本地再转存”：先下到本机硬盘，网络尽快跑完，再在后台慢慢搬到目标盘。".into(),
        );
        tips.push(
            "或者改成“打包保存”：小文件顺序写进几个大的 tar 文件，目标盘只做大块写入，通常快很多；用的时候需要先解包。".into(),
        );
        (
            Bottleneck::Disk,
            format!("瓶颈在磁盘：目标盘每秒只能写入约 {d:.0} 个文件，网络每秒能下载约 {w:.0} 个。"),
            tips,
        )
    } else if w < d * 0.8 {
        tips.push(
            "网络是瓶颈时，提高并发上限（设置 → 并发上限）通常有效；若出现限流会自动回落。".into(),
        );
        (
            Bottleneck::Network,
            format!("瓶颈在网络：网络每秒能下载约 {w:.0} 个文件，目标盘每秒能写入约 {d:.0} 个。"),
            tips,
        )
    } else {
        (
            Bottleneck::Balanced,
            format!("网络（约 {w:.0} 个/秒）和磁盘（约 {d:.0} 个/秒）速度接近，两边都接近上限。"),
            tips,
        )
    }
}

// ---------------------------------------------------------------- 网络测速

/// 预热时长：建立连接、TLS 握手、并发爬升，这段时间完成的文件不计入。
const NET_WARMUP_SECS: f64 = 3.0;
/// 计入统计的测量时长。
const NET_MEASURE_SECS: f64 = 9.0;

pub async fn net_bench(
    client: &Client,
    bucket: &str,
    samples: &[(String, u64)],
    domain: Option<&str>,
    concurrency: usize,
) -> NetBench {
    let label = match domain {
        None => "七牛源站（S3 端点）".to_string(),
        Some(d) => format!("绑定域名 {d}"),
    };
    let mut host = domain.unwrap_or_default().to_string();
    let files = Arc::new(AtomicU32::new(0));
    let errors = Arc::new(AtomicU32::new(0));
    let bytes = Arc::new(AtomicU64::new(0));
    let total_ns = Arc::new(AtomicU64::new(0));
    let first_error = Arc::new(parking_lot::Mutex::new(None::<String>));
    let sem = Arc::new(Semaphore::new(concurrency.clamp(1, 512)));
    let start = Instant::now();
    let measure_from = start + Duration::from_secs_f64(NET_WARMUP_SECS);
    let deadline = measure_from + Duration::from_secs_f64(NET_MEASURE_SECS);
    let mut set = JoinSet::new();
    // 样本循环使用直到测量结束；全部失败时尽早停止
    let mut i = 0usize;
    while Instant::now() < deadline && !samples.is_empty() {
        let (key, _) = &samples[i % samples.len()];
        i += 1;
        if i > samples.len()
            && files.load(Ordering::Relaxed) == 0
            && errors.load(Ordering::Relaxed) as usize >= samples.len()
        {
            break;
        }
        let permit = tokio::select! {
            p = sem.clone().acquire_owned() => p.unwrap(),
            _ = tokio::time::sleep_until(deadline.into()) => break,
        };
        let url = match client.download_url(bucket, key, domain, 3600).await {
            Ok(u) => u,
            Err(e) => {
                errors.fetch_add(1, Ordering::Relaxed);
                first_error
                    .lock()
                    .get_or_insert(strip_query(&e.to_string()));
                continue;
            }
        };
        if host.is_empty() {
            host = url
                .split("://")
                .nth(1)
                .and_then(|r| r.split('/').next())
                .unwrap_or_default()
                .to_string();
        }
        let c = client.clone();
        let (f, er, b, ns, fe) = (
            files.clone(),
            errors.clone(),
            bytes.clone(),
            total_ns.clone(),
            first_error.clone(),
        );
        set.spawn(async move {
            let _p = permit;
            let t = Instant::now();
            let r = async {
                let mut resp = c.get(&url, None).await?;
                let mut n = 0u64;
                while let Some(ch) = resp.chunk().await.map_err(kodo_client::ClientError::from)? {
                    n += ch.len() as u64;
                }
                Ok::<u64, kodo_client::ClientError>(n)
            }
            .await;
            let now = Instant::now();
            match r {
                // 只统计测量窗口内完成的
                Ok(n) if now >= measure_from && now <= deadline => {
                    f.fetch_add(1, Ordering::Relaxed);
                    b.fetch_add(n, Ordering::Relaxed);
                    ns.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                }
                Ok(_) => {}
                Err(e) => {
                    er.fetch_add(1, Ordering::Relaxed);
                    fe.lock().get_or_insert(strip_query(&e.to_string()));
                }
            }
        });
        while set.try_join_next().is_some() {}
    }
    // 截止后不再等慢请求
    set.abort_all();
    let secs = NET_MEASURE_SECS;
    let n = files.load(Ordering::Relaxed);
    let b = bytes.load(Ordering::Relaxed);
    let fe = first_error.lock().clone();
    NetBench {
        label,
        host,
        files: n,
        errors: errors.load(Ordering::Relaxed),
        bytes: b,
        secs: round1(secs),
        files_per_sec: round1(n as f64 / secs),
        mb_per_sec: round1(b as f64 / secs / 1048576.0),
        avg_ms: if n > 0 {
            round1(total_ns.load(Ordering::Relaxed) as f64 / n as f64 / 1e6)
        } else {
            0.0
        },
        first_error: fe,
    }
}

/// 错误信息里去掉 URL 的查询串（签名、token），界面上不需要也不该展示。
fn strip_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut skipping = false;
    for ch in s.chars() {
        if skipping {
            if ch == ')' || ch.is_whitespace() {
                skipping = false;
                out.push(ch);
            }
            continue;
        }
        if ch == '?' {
            skipping = true;
            continue;
        }
        out.push(ch);
    }
    out
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

// ---------------------------------------------------------------- 磁盘测速

/// 和下载引擎相同的方式写小文件（多个写盘线程、直接写目标文件），再测顺序写。
pub fn disk_bench(dir: &Path, file_kb: u32) -> Result<DiskBench, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("无法创建目录 {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".rustkodo-speedtest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("目标目录不可写: {e}"))?;
    let guard = RemoveOnDrop(tmp.clone());

    let data = vec![0x5Au8; file_kb as usize * 1024];
    let threads = 16usize;
    let max_files = 2000u32;
    let budget = Duration::from_secs(8);
    let count = AtomicU32::new(0);
    let failed = parking_lot::Mutex::new(None::<String>);
    let start = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                use std::io::Write;
                loop {
                    if start.elapsed() > budget {
                        break;
                    }
                    let i = count.fetch_add(1, Ordering::Relaxed);
                    if i >= max_files {
                        break;
                    }
                    let p = tmp.join(format!("f{i:06}.bin"));
                    let r = std::fs::File::create(&p).and_then(|mut f| f.write_all(&data));
                    if let Err(e) = r {
                        failed.lock().get_or_insert(e.to_string());
                        break;
                    }
                }
            });
        }
    });
    if let Some(e) = failed.into_inner() {
        return Err(format!("写入测试文件失败: {e}"));
    }
    let secs = start.elapsed().as_secs_f64().max(0.001);
    let written = count.load(Ordering::Relaxed).min(max_files);
    // 小文件写入要落盘才算数：同步一次目录所在文件系统的数据
    let sync_start = Instant::now();
    if let Ok(f) = std::fs::File::open(tmp.join("f000000.bin")) {
        let _ = f.sync_all();
    }
    let secs = secs + sync_start.elapsed().as_secs_f64();

    // 顺序写 256 MB（4 MB 一块），最后 fsync
    let seq_mb = 256u32;
    let block = vec![0xA5u8; 4 * 1024 * 1024];
    let t = Instant::now();
    {
        use std::io::Write;
        let mut f = std::fs::File::create(tmp.join("seq.bin")).map_err(|e| e.to_string())?;
        for _ in 0..seq_mb / 4 {
            f.write_all(&block)
                .map_err(|e| format!("顺序写失败: {e}"))?;
        }
        f.sync_all().map_err(|e| e.to_string())?;
    }
    let seq_secs = t.elapsed().as_secs_f64().max(0.001);
    drop(guard);
    Ok(DiskBench {
        small_files: written,
        small_file_kb: file_kb,
        small_files_per_sec: round1(written as f64 / secs),
        seq_mb,
        seq_mb_per_sec: round1(seq_mb as f64 / seq_secs),
    })
}

struct RemoveOnDrop(PathBuf);
impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------- 磁盘信息

pub fn disk_info(path: &Path) -> DiskInfo {
    let mut info = DiskInfo {
        path: path.display().to_string(),
        ..Default::default()
    };
    // 目录可能还不存在：向上找到存在的祖先
    let mut p = path.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            break;
        }
    }
    #[cfg(target_os = "macos")]
    mac::fill(&p, &mut info);
    #[cfg(target_os = "linux")]
    linux::fill(&p, &mut info);
    #[cfg(target_os = "windows")]
    windows::fill(&p, &mut info);
    if let Some(raw) = info.usb_speed_raw.clone() {
        if let Some((label, mb)) = usb_label(&raw) {
            info.usb_version = Some(label);
            info.link_limit_mb = Some(mb);
        }
    }
    info
}

/// 把各系统报告的 USB 速率归一成版本说明与理论可用带宽（MB/s，按常见实际上限估算）。
pub fn usb_label(raw: &str) -> Option<(String, f64)> {
    let r = raw.to_lowercase().replace(['_', '-'], " ");
    let has = |s: &str| r.contains(s);
    let mbps: Option<u64> = r
        .split(|c: char| !c.is_ascii_digit())
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse().ok())
        .next();
    let gb = has("gb");
    let v = if has("usb4") || has("thunderbolt") || (gb && mbps == Some(40)) || mbps == Some(40000)
    {
        ("USB4 / 雷雳（40 Gb/s）", 3000.0)
    } else if (gb && mbps == Some(20)) || mbps == Some(20000) {
        ("USB 3.2 Gen 2x2（20 Gb/s）", 1800.0)
    } else if has("super speed plus")
        || has("superspeedplus")
        || (gb && mbps == Some(10))
        || mbps == Some(10000)
    {
        ("USB 3.2 Gen 2（10 Gb/s）", 900.0)
    } else if has("super speed")
        || has("superspeed")
        || (gb && mbps == Some(5))
        || mbps == Some(5000)
    {
        ("USB 3.x Gen 1（5 Gb/s）", 400.0)
    } else if has("high speed") || mbps == Some(480) {
        ("USB 2.0（480 Mb/s）", 35.0)
    } else if has("full speed") || mbps == Some(12) {
        ("USB 1.1（12 Mb/s）", 1.0)
    } else {
        return None;
    };
    Some((v.0.to_string(), v.1))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn df(path: &Path, info: &mut DiskInfo) -> Option<String> {
    let out = Command::new("df").arg("-Pk").arg(path).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().nth(1)?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 6 {
        return None;
    }
    info.total_bytes = cols[1].parse::<u64>().ok().map(|k| k * 1024);
    info.free_bytes = cols[3].parse::<u64>().ok().map(|k| k * 1024);
    // 挂载点可能含空格：从第 6 列起拼回去
    info.mount_point = Some(cols[5..].join(" "));
    info.device = Some(cols[0].to_string());
    Some(cols[0].to_string())
}

#[allow(dead_code)]
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::collections::HashMap;

    fn diskutil(dev: &str) -> HashMap<String, String> {
        let mut m = HashMap::new();
        if let Some(t) = run("/usr/sbin/diskutil", &["info", dev]) {
            for line in t.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let v = v.trim();
                    if !v.is_empty() {
                        m.insert(k.trim().to_string(), v.to_string());
                    }
                }
            }
        }
        m
    }

    pub fn fill(path: &Path, info: &mut DiskInfo) {
        let Some(dev) = df(path, info) else {
            info.notes.push("无法确定目录所在的磁盘".into());
            return;
        };
        let v = diskutil(&dev);
        info.filesystem = v
            .get("File System Personality")
            .or_else(|| v.get("Type (Bundle)"))
            .cloned();
        // APFS 卷：总线等信息在物理存储上
        let mut whole = v.get("Part of Whole").cloned();
        let mut d = v.clone();
        if let Some(store) = v.get("APFS Physical Store") {
            let s = diskutil(store);
            whole = s.get("Part of Whole").cloned().or(whole);
            d = s;
        }
        if let Some(w) = &whole {
            let wd = diskutil(w);
            for (k, val) in wd {
                d.entry(k).or_insert(val);
            }
        }
        info.bus = d.get("Protocol").cloned();
        info.model = d.get("Device / Media Name").cloned();
        info.external = d
            .get("Device Location")
            .map(|l| l.eq_ignore_ascii_case("External"))
            .or_else(|| d.get("Internal").map(|i| i == "No"));
        info.solid_state = d.get("Solid State").map(|s| s == "Yes");
        if info.external == Some(true) {
            if let Some(w) = whole.as_deref() {
                info.usb_speed_raw = usb_speed(w);
                if info.usb_speed_raw.is_none() {
                    info.notes.push("系统没有报告这块盘的 USB 速率".into());
                }
            }
        }
    }

    /// 在 system_profiler 的 USB/雷雳设备树里找到挂着这块盘（bsd_name）的设备，读它的速率字段。
    fn usb_speed(whole: &str) -> Option<String> {
        for ty in [
            "SPUSBHostDataType",
            "SPUSBDataType",
            "SPThunderboltDataType",
        ] {
            let Some(t) = run("/usr/sbin/system_profiler", &[ty, "-json"]) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else {
                continue;
            };
            let mut stack = Vec::new();
            if let Some(s) = find_speed(&v, whole, &mut stack) {
                return Some(s);
            }
        }
        None
    }

    fn speed_of(o: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
        o.iter()
            .find(|(k, v)| k.to_lowercase().contains("speed") && v.is_string())
            .map(|(_, v)| v.as_str().unwrap().to_string())
    }

    fn find_speed<'a>(
        v: &'a serde_json::Value,
        whole: &str,
        stack: &mut Vec<&'a serde_json::Map<String, serde_json::Value>>,
    ) -> Option<String> {
        match v {
            serde_json::Value::Object(o) => {
                if o.get("bsd_name").and_then(|b| b.as_str()) == Some(whole) {
                    if let Some(s) = speed_of(o) {
                        return Some(s);
                    }
                    for anc in stack.iter().rev() {
                        if let Some(s) = speed_of(anc) {
                            return Some(s);
                        }
                    }
                }
                stack.push(o);
                for child in o.values() {
                    if let Some(s) = find_speed(child, whole, stack) {
                        return Some(s);
                    }
                }
                stack.pop();
                None
            }
            serde_json::Value::Array(a) => a.iter().find_map(|c| find_speed(c, whole, stack)),
            _ => None,
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    pub fn fill(path: &Path, info: &mut DiskInfo) {
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        // mountinfo：找最长匹配的挂载点
        if let Ok(mi) = std::fs::read_to_string("/proc/self/mountinfo") {
            let mut best: Option<(usize, String, String)> = None;
            for line in mi.lines() {
                let f: Vec<&str> = line.split(' ').collect();
                let Some(sep) = f.iter().position(|x| *x == "-") else {
                    continue;
                };
                let mp = f
                    .get(4)
                    .map(|s| s.replace("\\040", " "))
                    .unwrap_or_default();
                if canon.starts_with(&mp) && best.as_ref().map(|b| mp.len() > b.0).unwrap_or(true) {
                    let fs = f.get(sep + 1).unwrap_or(&"").to_string();
                    let src = f.get(sep + 2).unwrap_or(&"").to_string();
                    best = Some((mp.len(), fs, src));
                    info.mount_point = Some(mp);
                }
            }
            if let Some((_, fs, src)) = best {
                info.filesystem = Some(fs);
                info.device = Some(src);
            }
        }
        let _ = df(path, info);
        let Some(dev) = info.device.clone().filter(|d| d.starts_with("/dev/")) else {
            return;
        };
        let name = Path::new(&dev)
            .canonicalize()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| dev.trim_start_matches("/dev/").to_string());
        let sys = Path::new("/sys/class/block").join(&name);
        let Ok(real) = std::fs::canonicalize(&sys) else {
            return;
        };
        let disk = if real.join("partition").exists() {
            real.parent()
                .map(|p| p.to_path_buf())
                .unwrap_or(real.clone())
        } else {
            real.clone()
        };
        let rs = real.to_string_lossy();
        info.bus = Some(
            if rs.contains("/usb") {
                "USB"
            } else if rs.contains("nvme") {
                "NVMe"
            } else if rs.contains("/ata") {
                "SATA"
            } else if rs.contains("virtio") {
                "virtio"
            } else {
                "其他"
            }
            .to_string(),
        );
        info.external = std::fs::read_to_string(disk.join("removable"))
            .ok()
            .map(|s| s.trim() == "1" || rs.contains("/usb"));
        info.solid_state = std::fs::read_to_string(disk.join("queue/rotational"))
            .ok()
            .map(|s| s.trim() == "0");
        info.model = std::fs::read_to_string(disk.join("device/model"))
            .ok()
            .map(|s| s.trim().to_string());
        // 向上找 USB 设备目录（同时有 speed 与 version 文件）
        let mut p = disk.as_path();
        while let Some(parent) = p.parent() {
            if parent.join("speed").exists() && parent.join("version").exists() {
                if let Ok(s) = std::fs::read_to_string(parent.join("speed")) {
                    info.usb_speed_raw = Some(format!("{} Mb/s", s.trim()));
                }
                break;
            }
            p = parent;
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;

    pub fn fill(path: &Path, info: &mut DiskInfo) {
        let Some(letter) = path
            .to_string_lossy()
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic())
        else {
            return;
        };
        info.mount_point = Some(format!("{letter}:\\"));
        let script = format!(
            "$ErrorActionPreference='SilentlyContinue';\
             $v=Get-Volume -DriveLetter {letter};\
             $k=Get-Partition -DriveLetter {letter} | Get-Disk;\
             $pd=Get-PhysicalDisk | Where-Object {{ $_.DeviceId -eq [string]$k.Number }};\
             [pscustomobject]@{{fs=$v.FileSystem;size=$v.Size;free=$v.SizeRemaining;bus=[string]$k.BusType;model=$k.FriendlyName;media=[string]$pd.MediaType}} | ConvertTo-Json -Compress"
        );
        let Some(out) = run(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
        ) else {
            info.notes.push("无法通过 PowerShell 读取磁盘信息".into());
            return;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(out.trim()) else {
            return;
        };
        let s = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .map(|x| x.to_string())
                .filter(|x| !x.is_empty())
        };
        info.filesystem = s("fs");
        info.bus = s("bus");
        info.model = s("model");
        info.total_bytes = v.get("size").and_then(|x| x.as_u64());
        info.free_bytes = v.get("free").and_then(|x| x.as_u64());
        info.external = info.bus.as_deref().map(|b| b.eq_ignore_ascii_case("USB"));
        info.solid_state = s("media").and_then(|m| match m.as_str() {
            "SSD" => Some(true),
            "HDD" => Some(false),
            _ => None,
        });
        if info.external == Some(true) {
            info.notes
                .push("Windows 不直接提供 USB 协议版本，请参考磁盘写入测速结果。".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_text_hides_signature() {
        assert_eq!(
            strip_query(
                "网络错误: error sending request for url (http://a.com/k.jpg?e=1&token=ak:sig)"
            ),
            "网络错误: error sending request for url (http://a.com/k.jpg)"
        );
    }

    #[test]
    fn usb_labels() {
        assert!(usb_label("Up to 480 Mb/s").unwrap().0.contains("USB 2.0"));
        assert!(usb_label("high_speed").unwrap().0.contains("USB 2.0"));
        assert!(usb_label("super_speed").unwrap().0.contains("Gen 1"));
        assert!(usb_label("Up to 5 Gb/s").unwrap().0.contains("Gen 1"));
        assert!(usb_label("super_speed_plus").unwrap().0.contains("Gen 2"));
        assert!(usb_label("Up to 10 Gb/s").unwrap().0.contains("Gen 2"));
        assert!(usb_label("5000 Mb/s").unwrap().0.contains("Gen 1"));
        assert!(usb_label("Up to 40 Gb/s").unwrap().0.contains("40"));
        assert!(usb_label("unknown").is_none());
    }

    #[test]
    fn disk_bench_runs_and_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let b = disk_bench(d.path(), 16).unwrap();
        assert!(b.small_files > 0 && b.small_files_per_sec > 0.0 && b.seq_mb_per_sec > 0.0);
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
        let info = disk_info(d.path());
        assert!(info.mount_point.is_some() || cfg!(target_os = "windows"));
    }

    #[test]
    fn verdict_picks_slower_side() {
        let disk = DiskInfo {
            filesystem: Some("ExFAT".into()),
            external: Some(true),
            usb_version: Some("USB 2.0（480 Mb/s）".into()),
            ..Default::default()
        };
        let bench = DiskBench {
            small_files_per_sec: 40.0,
            ..Default::default()
        };
        let net = vec![NetBench {
            files: 100,
            files_per_sec: 300.0,
            host: "s3".into(),
            ..Default::default()
        }];
        let (b, v, tips) = conclude(&disk, Some(&bench), &net);
        assert_eq!(b, Bottleneck::Disk);
        assert!(v.contains("磁盘"));
        assert!(tips.iter().any(|t| t.contains("USB 3")));
        assert!(tips.iter().any(|t| t.contains("先存本地再转存")));
        assert!(tips.iter().any(|t| t.contains("打包保存")));
        // 外接盘顺序写入低于 USB 2.0 也提示检查盘和接口
        let slow = DiskBench {
            small_files_per_sec: 40.0,
            seq_mb_per_sec: 12.8,
            ..Default::default()
        };
        let (_, _, tips) = conclude(&disk, Some(&slow), &net);
        assert!(tips.iter().any(|t| t.contains("12.8 MB/s")));
        let bench = DiskBench {
            small_files_per_sec: 3000.0,
            ..Default::default()
        };
        assert_eq!(
            conclude(&DiskInfo::default(), Some(&bench), &net).0,
            Bottleneck::Network
        );
    }
}
