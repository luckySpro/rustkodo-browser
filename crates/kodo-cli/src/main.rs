//! bucketferry：多云对象存储批量传输命令行。

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use kodo_client::{Client, ClientConfig, Credentials, Mode, Provider};
use kodo_core::{ItemState, OverwritePolicy, SaveMode, TransferOptions};
use kodo_transfer::manager::{NewDownload, NewUpload, TaskEvent};
use kodo_transfer::{RunResult, TaskManager, TaskSummary};

#[derive(Parser)]
#[command(
    name = "bucketferry",
    version,
    about = "多云对象存储海量文件下载/上传（清单续传、增量同步）"
)]
struct Cli {
    #[command(flatten)]
    conn: Conn,
    /// 任务清单目录
    #[arg(long, global = true, env = "BUCKETFERRY_DATA_DIR")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct Conn {
    #[arg(long, global = true, env = "BUCKETFERRY_AK", hide_env_values = true)]
    ak: Option<String>,
    #[arg(long, global = true, env = "BUCKETFERRY_SK", hide_env_values = true)]
    sk: Option<String>,
    /// UC 地址（私有云）
    #[arg(long, global = true, env = "BUCKETFERRY_UC_URL", default_value = kodo_client::DEFAULT_UC_URL)]
    uc_url: String,
    /// 平台：qiniu（默认）、aliyun、tencent、aws、huawei、volcengine、baidu、cloudflare、
    /// google、backblaze、wasabi、digitalocean、minio、custom
    #[arg(long, global = true, env = "BUCKETFERRY_PROVIDER")]
    provider: Option<String>,
    /// S3 端点（平台自带端点时不用填；只填端点不填平台按“其它 S3 兼容存储”处理）
    #[arg(long, global = true, env = "BUCKETFERRY_S3_ENDPOINT")]
    s3_endpoint: Option<String>,
    /// 默认区域，如 cn-hangzhou、ap-guangzhou、us-east-1；各空间的实际区域自动识别
    #[arg(
        long,
        global = true,
        env = "BUCKETFERRY_S3_REGION",
        visible_alias = "region"
    )]
    s3_region: Option<String>,
    #[arg(long, global = true)]
    s3_path_style: bool,
    /// 传输连接池数量（多条连接并行，避免挤在一条 HTTP/2 连接上）
    #[arg(long, global = true, default_value_t = kodo_client::DEFAULT_TRANSFER_CONNECTIONS)]
    connections: usize,
}

#[derive(Args, Clone)]
struct TOpts {
    /// 初始并发（小文件）
    #[arg(long, default_value_t = 64)]
    concurrency: usize,
    /// 并发上限（自适应调整不超过此值）
    #[arg(long, default_value_t = 512)]
    max_concurrency: usize,
    /// 列举并发
    #[arg(long, default_value_t = 16)]
    list_concurrency: usize,
    /// 分片阈值（MB）
    #[arg(long, default_value_t = 16)]
    multipart_threshold_mb: u64,
    /// 分片大小（MB）
    #[arg(long, default_value_t = 8)]
    part_size_mb: u64,
    /// 单文件分片并发
    #[arg(long, default_value_t = 6)]
    part_concurrency: usize,
    /// 限速（KB/s，0 不限）
    #[arg(long, default_value_t = 0)]
    limit_kb: u64,
    /// 已存在文件：skip-same / always / never
    #[arg(long, default_value = "skip-same")]
    overwrite: String,
    /// 下载后按 qetag 严格校验
    #[arg(long)]
    verify: bool,
    /// 下载域名（如 https://cdn.example.com），不填走 S3 端点
    #[arg(long)]
    domain: Option<String>,
    /// 保存方式：direct（直接写入）/ staging（先存本地再转存）/ archive（小文件打包成 tar 分卷）
    #[arg(long, default_value = "direct")]
    save_mode: String,
    /// 先存本地再转存的暂存目录（默认系统缓存目录下的 RustKodo/staging）
    #[arg(long)]
    staging_dir: Option<String>,
    /// 暂存区积压上限（GB），满了下载会等转存腾出空间
    #[arg(long, default_value_t = 20)]
    staging_limit_gb: u64,
    /// 打包保存时每个 tar 分卷的大小上限（MB）
    #[arg(long, default_value_t = 4000)]
    archive_volume_mb: u64,
}

impl TOpts {
    fn build(&self) -> Result<TransferOptions> {
        Ok(TransferOptions {
            concurrency: self.concurrency,
            max_concurrency: self.max_concurrency.max(self.concurrency),
            list_concurrency: self.list_concurrency,
            multipart_threshold: self.multipart_threshold_mb * 1024 * 1024,
            part_size: self.part_size_mb * 1024 * 1024,
            part_concurrency: self.part_concurrency,
            speed_limit: self.limit_kb * 1024,
            overwrite: match self.overwrite.as_str() {
                "skip-same" => OverwritePolicy::SkipSame,
                "always" => OverwritePolicy::Always,
                "never" => OverwritePolicy::Never,
                o => bail!("未知的 --overwrite: {o}"),
            },
            verify_hash: self.verify,
            domain: self.domain.clone(),
            save_mode: match self.save_mode.as_str() {
                "direct" => SaveMode::Direct,
                "staging" => SaveMode::Staging,
                "archive" => SaveMode::Archive,
                o => bail!("未知的 --save-mode: {o}（可选 direct / staging / archive）"),
            },
            staging_dir: self.staging_dir.clone(),
            staging_limit_mb: self.staging_limit_gb.max(1) * 1024,
            archive_volume_mb: self.archive_volume_mb,
            ..Default::default()
        })
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// 列出空间
    Buckets,
    /// 列出目录
    Ls {
        bucket: String,
        #[arg(default_value = "")]
        prefix: String,
    },
    /// 下载文件或目录（目录以 / 结尾）
    Download {
        bucket: String,
        /// 要下载的 key 或目录前缀；与 --keys-file 二选一
        keys: Vec<String>,
        #[arg(long, short)]
        dest: PathBuf,
        /// 按清单文件下载（每行一个 key，或含 key 列的 CSV）
        #[arg(long)]
        keys_file: Option<PathBuf>,
        #[command(flatten)]
        opts: TOpts,
    },
    /// 上传本地文件或目录
    Upload {
        bucket: String,
        paths: Vec<PathBuf>,
        /// 远端目标目录
        #[arg(long, default_value = "")]
        prefix: String,
        #[command(flatten)]
        opts: TOpts,
    },
    /// 列出任务
    Tasks,
    /// 继续任务
    Resume { id: String },
    /// 增量同步（重新列举，只传变化的部分）
    Sync {
        id: String,
        /// 同步后删除远端已删除文件的本地副本
        #[arg(long)]
        delete_local: bool,
        /// 删除时不再确认
        #[arg(long, short)]
        yes: bool,
    },
    /// 校验本地文件，缺失或损坏的重新排队
    Verify {
        id: String,
        #[arg(long)]
        strict: bool,
    },
    /// 速度诊断：目标盘类型与 USB 版本、磁盘写入测速、网络下载测速，判断瓶颈
    Diag {
        id: String,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 失败的条目重试
    Retry { id: String },
    /// 导出清单 CSV
    Export {
        id: String,
        out: PathBuf,
        /// 只导出某状态：pending/done/failed/skipped/remote_deleted/need_restore
        #[arg(long)]
        state: Option<String>,
    },
    /// 删除任务（保留已下载文件）
    Rm { id: String },
}

fn client_config(c: &Conn) -> Result<ClientConfig> {
    let provider = match c.provider.as_deref() {
        Some("qiniu" | "kodo") => None,
        Some(p) => Some(p.parse::<Provider>().map_err(|e| anyhow!(e))?),
        None => c.s3_endpoint.as_ref().map(|_| Provider::Custom),
    };
    Ok(ClientConfig {
        mode: if provider.is_some() {
            Mode::S3
        } else {
            Mode::Kodo
        },
        provider: provider.unwrap_or_default(),
        uc_url: c.uc_url.clone(),
        s3_endpoint: c.s3_endpoint.clone(),
        s3_region: c.s3_region.clone(),
        s3_path_style: c.s3_path_style,
        transfer_connections: c.connections,
        ..Default::default()
    })
}

fn make_client(c: &Conn) -> Result<Client> {
    let ak =
        c.ak.clone()
            .ok_or_else(|| anyhow!("缺少 AccessKey（--ak 或环境变量 BUCKETFERRY_AK）"))?;
    let sk =
        c.sk.clone()
            .ok_or_else(|| anyhow!("缺少 SecretKey（--sk 或环境变量 BUCKETFERRY_SK）"))?;
    Ok(Client::new(client_config(c)?, Credentials::new(ak, sk))?)
}

fn print_diag(r: &kodo_transfer::diag::DiagReport) {
    let d = &r.disk;
    let o = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".into());
    let b = |v: Option<bool>, y: &str, n: &str| match v {
        Some(true) => y.to_string(),
        Some(false) => n.to_string(),
        None => "—".into(),
    };
    println!("== 目标盘 ==");
    println!("保存位置  {}", d.path);
    println!("型号      {}", o(&d.model));
    println!("文件系统  {}", o(&d.filesystem));
    println!(
        "连接方式  {}  ({})",
        o(&d.bus),
        b(d.external, "外接", "内置")
    );
    println!("介质      {}", b(d.solid_state, "SSD", "HDD"));
    if d.external == Some(true) {
        println!(
            "USB 版本  {}{}",
            d.usb_version
                .clone()
                .or(d.usb_speed_raw.clone())
                .unwrap_or_else(|| "—".into()),
            d.link_limit_mb
                .map(|m| format!("，接口上限约 {m} MB/s"))
                .unwrap_or_default()
        );
    }
    for n in &d.notes {
        println!("  · {n}");
    }
    println!("== 磁盘写入 ==");
    match &r.disk_bench {
        Some(x) => {
            println!(
                "小文件（每个 {} KB）  {} 个/秒",
                x.small_file_kb, x.small_files_per_sec
            );
            println!("顺序写入              {} MB/s", x.seq_mb_per_sec);
        }
        None => println!("失败：{}", r.disk_error.clone().unwrap_or_default()),
    }
    println!(
        "== 网络下载（{} 个样本，平均 {} KB）==",
        r.sample_files, r.sample_avg_kb
    );
    for n in &r.net {
        println!(
            "{:<36} {:>8} 个/秒 {:>8} MB/s {:>8} 毫秒/个{}",
            n.label,
            n.files_per_sec,
            n.mb_per_sec,
            n.avg_ms,
            if n.errors > 0 {
                format!("  失败 {}", n.errors)
            } else {
                String::new()
            }
        );
        if n.files == 0 {
            if let Some(e) = &n.first_error {
                println!("    {e}");
            }
        }
    }
    println!("== 结论 ==");
    println!("{}", r.verdict);
    for t in &r.tips {
        println!("  · {t}");
    }
}

fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1}{}", U[i])
}

fn print_summary(s: &TaskSummary) {
    let c = &s.counts;
    println!(
        "{}  {:<9} {:<8} {}  完成 {}/{}  失败 {}  跳过 {}  远端已删 {}  {}",
        s.meta.id,
        s.meta.kind.as_str(),
        s.meta.status.as_str(),
        s.meta.name,
        c.done + c.skipped,
        c.total,
        c.failed + c.need_restore,
        c.skipped,
        c.remote_deleted,
        human(c.bytes_done),
    );
}

async fn run_and_watch(mgr: &Arc<TaskManager>, id: &str) -> Result<RunResult> {
    watch(mgr, id, |m, id| m.start(id).map(|_| ())).await
}

/// 先订阅事件再触发（start/sync/retry），避免错过完成事件。
async fn watch(
    mgr: &Arc<TaskManager>,
    id: &str,
    trigger: impl FnOnce(&Arc<TaskManager>, &str) -> std::result::Result<(), String>,
) -> Result<RunResult> {
    let mut rx = mgr.subscribe();
    trigger(mgr, id).map_err(|e| anyhow!(e))?;
    let mgr2 = mgr.clone();
    let id2 = id.to_string();
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Ok(s) = mgr2.summary(&id2) {
                let c = &s.counts;
                let p = s.progress.unwrap_or_default();
                eprint!(
                    "\r{} 已完成 {}/{} 失败 {} | {}/s {:.0} 文件/s | 并发 {} 活动 {}{}   ",
                    if p.listing { "列举中…" } else { "" },
                    c.done + c.skipped,
                    c.total,
                    c.failed,
                    human(p.bytes_per_sec),
                    p.files_per_sec,
                    p.concurrency,
                    p.active,
                    if p.listing {
                        format!(" | 已列举 {}", p.listed_objects)
                    } else {
                        String::new()
                    },
                );
                if p.move_pending > 0 || p.moved_files > 0 {
                    eprint!("| 待转存 {} 已转存 {}   ", p.move_pending, p.moved_files);
                }
                let _ = std::io::stderr().flush();
            }
        }
    });
    let ctrlc = {
        let mgr = mgr.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!("\n正在暂停，进度已保存，可用 `bucketferry resume {id}` 继续…");
                let _ = mgr.pause(&id);
            }
        })
    };
    let result = loop {
        match rx.recv().await {
            Ok(TaskEvent::Finished { id: fid, result }) if fid == id => break result,
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            Err(e) => bail!(e),
        }
    };
    ticker.abort();
    ctrlc.abort();
    eprintln!();
    if let Ok(s) = mgr.summary(id) {
        print_summary(&s);
        if let Ok(groups) = mgr.error_groups(id) {
            for g in groups {
                println!(
                    "  失败原因 {:<14} {:>8} 个  例: {}",
                    g.code, g.count, g.sample
                );
            }
        }
    }
    Ok(result)
}

/// 改名前的环境变量 `RUSTKODO_*` 继续有效；同时设置时以 `BUCKETFERRY_*` 为准。
fn adopt_legacy_env() {
    for (k, v) in std::env::vars_os() {
        let Some(name) = k.to_str().and_then(|k| k.strip_prefix("RUSTKODO_")) else {
            continue;
        };
        let new = format!("BUCKETFERRY_{name}");
        if std::env::var_os(&new).is_none() {
            std::env::set_var(new, v);
        }
    }
}

fn main() -> Result<()> {
    // 必须在启动运行时（多线程）之前
    adopt_legacy_env();
    tokio::runtime::Runtime::new()?.block_on(run())
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("BUCKETFERRY_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let data_dir = cli
        .data_dir
        .clone()
        .or_else(|| dirs::data_dir().map(|d| d.join("RustKodo")))
        .context("无法确定数据目录，请用 --data-dir 指定")?;
    let conn = cli.conn.clone();
    let provider: kodo_transfer::ClientProvider =
        Arc::new(move |_p: &str| make_client(&conn).map_err(|e| e.to_string()));
    let mgr = TaskManager::open(data_dir.join("tasks"), provider, false)?;
    mgr.set_max_running(1);

    match cli.cmd {
        Cmd::Buckets => {
            for b in make_client(&cli.conn)?.list_buckets().await? {
                println!("{:<40} {:<8} {}", b.name, b.region, b.remark);
            }
        }
        Cmd::Ls { bucket, prefix } => {
            let c = make_client(&cli.conn)?;
            let mut marker: Option<String> = None;
            loop {
                let p = c
                    .list(&bucket, &prefix, true, marker.as_deref(), 1000)
                    .await?;
                for d in &p.common_prefixes {
                    println!("{:>12}  {d}", "DIR");
                }
                for o in &p.objects {
                    println!("{:>12}  {}", human(o.size), o.key);
                }
                match p.next_marker {
                    Some(m) => marker = Some(m),
                    None => break,
                }
            }
        }
        Cmd::Download {
            bucket,
            keys,
            dest,
            keys_file,
            opts,
        } => {
            let spec = NewDownload {
                profile_id: "cli".into(),
                bucket,
                region: String::new(),
                keys,
                dest: dest.to_string_lossy().into_owned(),
                options: opts.build()?,
                name: None,
            };
            let id = match keys_file {
                Some(f) => mgr.create_download_from_list(spec, &f, false),
                None => mgr.create_download(spec, false),
            }
            .map_err(|e| anyhow!(e))?;
            println!("任务 {id}");
            finish(run_and_watch(&mgr, &id).await?)?;
        }
        Cmd::Upload {
            bucket,
            paths,
            prefix,
            opts,
        } => {
            let id = mgr
                .create_upload(
                    NewUpload {
                        profile_id: "cli".into(),
                        bucket,
                        region: String::new(),
                        local_paths: paths
                            .iter()
                            .map(|p| p.to_string_lossy().into_owned())
                            .collect(),
                        remote_prefix: prefix,
                        options: opts.build()?,
                        name: None,
                    },
                    false,
                )
                .map_err(|e| anyhow!(e))?;
            println!("任务 {id}");
            finish(run_and_watch(&mgr, &id).await?)?;
        }
        Cmd::Tasks => {
            for s in mgr.list() {
                print_summary(&s);
            }
        }
        Cmd::Resume { id } => finish(run_and_watch(&mgr, &id).await?)?,
        Cmd::Sync {
            id,
            delete_local,
            yes,
        } => {
            let r = watch(&mgr, &id, |m, id| m.sync(id)).await?;
            if delete_local {
                let n = mgr
                    .summary(&id)
                    .map_err(|e| anyhow!(e))?
                    .counts
                    .remote_deleted;
                if n > 0 {
                    if !yes {
                        eprint!("将删除 {n} 个本地文件（远端已删除），输入 yes 确认: ");
                        let mut s = String::new();
                        std::io::stdin().read_line(&mut s)?;
                        if s.trim() != "yes" {
                            println!("已取消删除");
                            return finish(r);
                        }
                    }
                    let d = mgr
                        .delete_local_for_remote_deleted(&id)
                        .await
                        .map_err(|e| anyhow!(e))?;
                    println!("已删除 {d} 个本地文件");
                }
            }
            finish(r)?;
        }
        Cmd::Diag { id, json } => {
            eprintln!("正在检测磁盘、测试写入和下载速度（约 30 秒）…");
            let r = mgr.diagnose(&id).await.map_err(|e| anyhow!(e))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                print_diag(&r);
            }
        }
        Cmd::Verify { id, strict } => {
            let n = mgr
                .verify_local(&id, strict)
                .await
                .map_err(|e| anyhow!(e))?;
            println!("{n} 个文件需要重新下载");
            if n > 0 {
                finish(run_and_watch(&mgr, &id).await?)?;
            }
        }
        Cmd::Retry { id } => {
            let mut n = 0;
            let r = watch(&mgr, &id, |m, id| {
                n = m.retry_failed(id, true)?;
                if n == 0 {
                    m.start(id)?;
                }
                Ok(())
            })
            .await?;
            println!("{n} 个条目重新排队");
            finish(r)?;
        }
        Cmd::Export { id, out, state } => {
            let st = match state {
                Some(s) => Some(ItemState::parse(&s).ok_or_else(|| anyhow!("未知状态 {s}"))?),
                None => None,
            };
            let n = mgr.export_csv(&id, &out, st).map_err(|e| anyhow!(e))?;
            println!("已导出 {n} 条到 {}", out.display());
        }
        Cmd::Rm { id } => {
            mgr.remove(&id).await.map_err(|e| anyhow!(e))?;
            println!("已删除任务 {id}");
        }
    }
    Ok(())
}

fn finish(r: RunResult) -> Result<()> {
    match r {
        RunResult::Completed { failed: 0 } => Ok(()),
        RunResult::Completed { failed } => {
            eprintln!("{failed} 个文件失败，可用 `bucketferry retry <id>` 重试或 `bucketferry export <id> f.csv --state failed` 查看");
            std::process::exit(2)
        }
        RunResult::Paused => std::process::exit(130),
        RunResult::Error { message } => Err(anyhow!(message)),
    }
}
