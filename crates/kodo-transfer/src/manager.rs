//! 多任务管理：任务创建/启动/暂停/删除、排队、全局限速、增量同步、本地校验、远端删除同步。

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use kodo_client::Client;
use kodo_core::path::{download_base_prefix, join_under};
use kodo_core::{qetag, ItemState, StateCounts, TaskKind, TaskStatus, TransferOptions};
use kodo_manifest::{ErrorGroup, Manifest, Page, PageQuery, TaskMeta};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::progress::{Progress, ProgressSnapshot};
use crate::{download, upload, RateLimiter, RunContext, RunResult};

/// 按凭据档案取得客户端。
pub type ClientProvider = Arc<dyn Fn(&str) -> Result<Client, String> + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSummary {
    pub meta: TaskMeta,
    pub counts: StateCounts,
    pub progress: Option<ProgressSnapshot>,
    pub queued: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskEvent {
    Created { id: String },
    Started { id: String },
    Finished { id: String, result: RunResult },
    Removed { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewDownload {
    pub profile_id: String,
    pub bucket: String,
    #[serde(default)]
    pub region: String,
    /// 选中的 key（目录以 `/` 结尾）。
    pub keys: Vec<String>,
    pub dest: String,
    #[serde(default)]
    pub options: TransferOptions,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewUpload {
    pub profile_id: String,
    pub bucket: String,
    #[serde(default)]
    pub region: String,
    pub local_paths: Vec<String>,
    /// 远端目标目录（如 `photos/2024/`）。
    #[serde(default)]
    pub remote_prefix: String,
    #[serde(default)]
    pub options: TransferOptions,
    #[serde(default)]
    pub name: Option<String>,
}

struct Running {
    cancel: CancellationToken,
    progress: Arc<Progress>,
}

struct Entry {
    manifest: Manifest,
    running: Option<Running>,
}

pub struct TaskManager {
    dir: PathBuf,
    provider: ClientProvider,
    download_rate: Arc<RateLimiter>,
    upload_rate: Arc<RateLimiter>,
    max_running: AtomicUsize,
    tasks: Mutex<HashMap<String, Entry>>,
    queue: Mutex<VecDeque<String>>,
    events: broadcast::Sender<TaskEvent>,
    /// 打开时所在的 tokio 运行时。GUI 的同步命令在主线程调用本类型，必须经此句柄派生任务。
    rt: tokio::runtime::Handle,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl TaskManager {
    /// 打开任务目录，加载已有清单。`resume` 为 true 时自动继续上次未完成（运行中）的任务。
    ///
    /// 必须在 tokio 运行时上下文中调用；之后可从任意线程使用。
    pub fn open(
        dir: impl Into<PathBuf>,
        provider: ClientProvider,
        resume: bool,
    ) -> std::io::Result<Arc<Self>> {
        let rt = tokio::runtime::Handle::try_current()
            .map_err(|_| std::io::Error::other("TaskManager::open 需要在 tokio 运行时中调用"))?;
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        let (events, _) = broadcast::channel(256);
        let mgr = Arc::new(Self {
            dir: dir.clone(),
            provider,
            download_rate: RateLimiter::new(0),
            upload_rate: RateLimiter::new(0),
            max_running: AtomicUsize::new(2),
            tasks: Mutex::new(HashMap::new()),
            queue: Mutex::new(VecDeque::new()),
            events,
            rt,
        });
        let mut to_resume = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let p = entry?.path();
            if p.extension().and_then(|e| e.to_str()) != Some("sqlite") {
                continue;
            }
            match Manifest::open(&p) {
                Ok(m) => match m.meta() {
                    Ok(meta) => {
                        if meta.status == TaskStatus::Running {
                            to_resume.push((meta.created_at, meta.id.clone()));
                        }
                        mgr.tasks.lock().insert(
                            meta.id.clone(),
                            Entry {
                                manifest: m,
                                running: None,
                            },
                        );
                    }
                    Err(e) => tracing::warn!("跳过损坏的清单 {}: {e}", p.display()),
                },
                Err(e) => tracing::warn!("无法打开清单 {}: {e}", p.display()),
            }
        }
        to_resume.sort();
        for (_, id) in to_resume {
            if resume {
                mgr.queue.lock().push_back(id);
            } else if let Some(e) = mgr.tasks.lock().get(&id) {
                let _ = e.manifest.update_meta(|m| m.status = TaskStatus::Paused);
            }
        }
        Ok(mgr)
    }

    /// 启动排队任务（需在 tokio 运行时中调用）。
    pub fn kick(self: &Arc<Self>) {
        self.pump();
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TaskEvent> {
        self.events.subscribe()
    }

    pub fn set_max_running(self: &Arc<Self>, n: usize) {
        self.max_running.store(n.max(1), Ordering::Relaxed);
        self.pump();
    }

    pub fn set_speed_limits(&self, download_bps: u64, upload_bps: u64) {
        self.download_rate.set_rate(download_bps);
        self.upload_rate.set_rate(upload_bps);
    }

    fn manifest_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.sqlite"))
    }

    fn manifest(&self, id: &str) -> Result<Manifest, String> {
        self.tasks
            .lock()
            .get(id)
            .map(|e| e.manifest.clone())
            .ok_or_else(|| "任务不存在".to_string())
    }

    fn base_meta(
        kind: TaskKind,
        name: String,
        profile_id: String,
        bucket: String,
        region: String,
        options: TransferOptions,
    ) -> TaskMeta {
        let now = now_ms();
        TaskMeta {
            id: uuid::Uuid::new_v4().simple().to_string(),
            kind,
            name,
            profile_id,
            bucket,
            region,
            remote_prefixes: vec![],
            remote_base: String::new(),
            local_paths: vec![],
            options,
            status: TaskStatus::Created,
            created_at: now,
            updated_at: now,
            list_generation: 0,
            list_done: false,
            last_listed_at: 0,
            last_error: None,
        }
    }

    fn register(self: &Arc<Self>, meta: &TaskMeta) -> Result<Manifest, String> {
        let m = Manifest::create(&self.manifest_path(&meta.id), meta).map_err(|e| e.to_string())?;
        self.tasks.lock().insert(
            meta.id.clone(),
            Entry {
                manifest: m.clone(),
                running: None,
            },
        );
        let _ = self.events.send(TaskEvent::Created {
            id: meta.id.clone(),
        });
        Ok(m)
    }

    pub fn create_download(
        self: &Arc<Self>,
        spec: NewDownload,
        autostart: bool,
    ) -> Result<String, String> {
        if spec.keys.is_empty() {
            return Err("没有选择要下载的文件".into());
        }
        let name = spec
            .name
            .clone()
            .unwrap_or_else(|| default_name(&spec.keys));
        let mut meta = Self::base_meta(
            TaskKind::Download,
            name,
            spec.profile_id,
            spec.bucket,
            spec.region,
            spec.options,
        );
        meta.remote_base = download_base_prefix(&spec.keys[0]);
        meta.remote_prefixes = spec.keys;
        meta.local_paths = vec![spec.dest];
        self.register(&meta)?;
        if autostart {
            self.start(&meta.id)?;
        }
        Ok(meta.id)
    }

    /// 按导入的 key 列表创建下载任务（跳过列举）。
    pub fn create_download_from_list(
        self: &Arc<Self>,
        spec: NewDownload,
        list_file: &Path,
        autostart: bool,
    ) -> Result<String, String> {
        let objects = Manifest::read_key_list(list_file).map_err(|e| e.to_string())?;
        if objects.is_empty() {
            return Err("清单文件中没有 key".into());
        }
        let name = spec.name.clone().unwrap_or_else(|| {
            list_file
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "导入清单".into())
        });
        let mut meta = Self::base_meta(
            TaskKind::Download,
            name,
            spec.profile_id,
            spec.bucket,
            spec.region,
            spec.options,
        );
        meta.remote_base = String::new();
        meta.local_paths = vec![spec.dest];
        meta.list_generation = 1;
        meta.list_done = true;
        let m = self.register(&meta)?;
        m.upsert(1, &objects, false).map_err(|e| e.to_string())?;
        if autostart {
            self.start(&meta.id)?;
        }
        Ok(meta.id)
    }

    pub fn create_upload(
        self: &Arc<Self>,
        spec: NewUpload,
        autostart: bool,
    ) -> Result<String, String> {
        if spec.local_paths.is_empty() {
            return Err("没有选择要上传的文件".into());
        }
        let name = spec
            .name
            .clone()
            .unwrap_or_else(|| default_name(&spec.local_paths));
        let mut meta = Self::base_meta(
            TaskKind::Upload,
            name,
            spec.profile_id,
            spec.bucket,
            spec.region,
            spec.options,
        );
        meta.remote_prefixes = vec![spec.remote_prefix];
        meta.local_paths = spec.local_paths;
        self.register(&meta)?;
        if autostart {
            self.start(&meta.id)?;
        }
        Ok(meta.id)
    }

    /// 排队启动。
    pub fn start(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let m = self.manifest(id)?;
        {
            let t = self.tasks.lock();
            if t.get(id).map(|e| e.running.is_some()).unwrap_or(false) {
                return Ok(());
            }
        }
        {
            let mut q = self.queue.lock();
            if !q.iter().any(|x| x == id) {
                q.push_back(id.to_string());
            }
        }
        let _ = m.update_meta(|meta| {
            if meta.status != TaskStatus::Running {
                meta.status = TaskStatus::Created;
            }
        });
        self.pump();
        Ok(())
    }

    /// 暂停：正在运行的任务会在当前文件写完/中断后停下，排队中的移出队列。
    pub fn pause(&self, id: &str) -> Result<(), String> {
        let m = self.manifest(id)?;
        self.queue.lock().retain(|x| x != id);
        let running = self.tasks.lock().get(id).and_then(|e| {
            e.running
                .as_ref()
                .map(|r| (r.cancel.clone(), r.progress.clone()))
        });
        match running {
            Some((c, p)) => {
                // 先让界面显示"正在暂停"，再通知各环节收尾
                p.pausing.store(true, std::sync::atomic::Ordering::Relaxed);
                c.cancel();
            }
            None => {
                let _ = m.update_meta(|meta| {
                    if meta.status != TaskStatus::Completed {
                        meta.status = TaskStatus::Paused;
                    }
                });
            }
        }
        Ok(())
    }

    pub fn pause_all(&self) {
        let ids: Vec<String> = self.tasks.lock().keys().cloned().collect();
        for id in ids {
            let _ = self.pause(&id);
        }
    }

    /// 等待任务停止运行。
    pub async fn wait_idle(&self, id: &str) {
        loop {
            let running = self
                .tasks
                .lock()
                .get(id)
                .map(|e| e.running.is_some())
                .unwrap_or(false);
            if !running {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// 删除任务（清单与未完成的临时文件）。已下载完成的文件保留。
    pub async fn remove(self: &Arc<Self>, id: &str) -> Result<(), String> {
        self.pause(id)?;
        self.wait_idle(id).await;
        let entry = self.tasks.lock().remove(id);
        if let Some(e) = entry {
            if let Ok(meta) = e.manifest.meta() {
                if meta.kind == TaskKind::Download {
                    cleanup_temp_files(&e.manifest, &meta);
                    if meta.options.save_mode == kodo_core::SaveMode::Staging {
                        // 只清理临时文件和空目录；还没转存的完整文件保留，避免丢数据
                        let root = crate::sink::staging_root(
                            meta.options.staging_dir.as_deref(),
                            &meta.id,
                        );
                        crate::sink::cleanup_staging(&root);
                    }
                }
            }
            drop(e);
        }
        let p = self.manifest_path(id);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", p.display()));
        }
        let _ = self.events.send(TaskEvent::Removed { id: id.to_string() });
        Ok(())
    }

    /// 增量同步：开始新一代列举并运行。
    pub fn sync(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let m = self.manifest(id)?;
        if self
            .tasks
            .lock()
            .get(id)
            .map(|e| e.running.is_some())
            .unwrap_or(false)
        {
            return Err("任务正在运行，请先暂停".into());
        }
        let meta = m.meta().map_err(|e| e.to_string())?;
        if meta.kind == TaskKind::Download {
            let dirs: Vec<String> = meta
                .remote_prefixes
                .iter()
                .filter(|r| r.is_empty() || r.ends_with('/'))
                .cloned()
                .collect();
            if meta.remote_prefixes.is_empty() {
                return Err("导入清单的任务没有可同步的远端目录".into());
            }
            m.begin_generation(&dirs).map_err(|e| e.to_string())?;
        } else {
            m.update_meta(|x| x.list_done = false)
                .map_err(|e| e.to_string())?;
        }
        self.start(id)
    }

    pub fn retry_failed(
        self: &Arc<Self>,
        id: &str,
        include_need_restore: bool,
    ) -> Result<u64, String> {
        let n = self
            .manifest(id)?
            .retry_failed(include_need_restore)
            .map_err(|e| e.to_string())?;
        if n > 0 {
            self.start(id)?;
        }
        Ok(n)
    }

    pub fn retry_items(self: &Arc<Self>, id: &str, ids: &[i64]) -> Result<u64, String> {
        let n = self
            .manifest(id)?
            .retry_items(ids)
            .map_err(|e| e.to_string())?;
        if n > 0 {
            self.start(id)?;
        }
        Ok(n)
    }

    /// 校验本地文件：缺失或大小不符（严格模式下 hash 不符）的条目重新排队，返回数量。
    pub async fn verify_local(self: &Arc<Self>, id: &str, strict: bool) -> Result<u64, String> {
        let m = self.manifest(id)?;
        let meta = m.meta().map_err(|e| e.to_string())?;
        if meta.kind != TaskKind::Download {
            return Err("只有下载任务支持本地校验".into());
        }
        if meta.options.save_mode == kodo_core::SaveMode::Archive {
            return Err("打包保存的任务文件在 tar 分卷里，不支持逐个校验".into());
        }
        let dest = PathBuf::from(meta.local_paths.first().cloned().unwrap_or_default());
        // 先存本地再转存：还在暂存区里的文件也算已下载
        let staging = (meta.options.save_mode == kodo_core::SaveMode::Staging)
            .then(|| crate::sink::staging_root(meta.options.staging_dir.as_deref(), &meta.id));
        let m2 = m.clone();
        let bad = self
            .rt
            .spawn_blocking(move || {
                let mut bad = Vec::new();
                for st in [ItemState::Done, ItemState::Skipped] {
                    let _ = m2.for_each(Some(st), |it| {
                        let Some(rel) = it.local_rel_path.as_ref() else {
                            return true;
                        };
                        let Some(mut p) = join_under(&dest, Path::new(rel)) else {
                            return true;
                        };
                        if !p.exists() {
                            if let Some(sp) =
                                staging.as_ref().and_then(|s| join_under(s, Path::new(rel)))
                            {
                                if sp.exists() {
                                    p = sp;
                                }
                            }
                        }
                        let ok = match std::fs::metadata(&p) {
                            Ok(md) => {
                                (it.size == 0 || md.len() == it.size)
                                    && (!strict
                                        || !qetag::looks_like_qetag(&it.etag)
                                        || qetag::of_file(&p)
                                            .map(|h| h == it.etag)
                                            .unwrap_or(false))
                            }
                            Err(_) => false,
                        };
                        if !ok {
                            // 内容损坏的本地文件先删掉，否则“大小相同则跳过”会把它当成已下载
                            if p.exists() {
                                let _ = std::fs::remove_file(&p);
                            }
                            bad.push(it.id);
                        }
                        true
                    });
                }
                bad
            })
            .await
            .map_err(|e| e.to_string())?;
        let n = m.requeue_ids(&bad).map_err(|e| e.to_string())?;
        Ok(n)
    }

    /// 速度诊断：目标盘信息、磁盘写小文件测速、网络下载测速（源站与绑定域名），给出瓶颈判断。
    /// 只读远端；磁盘测速用目标目录下的临时子目录，测完删除。任务运行时也可以做，但结果会受它影响。
    pub async fn diagnose(self: &Arc<Self>, id: &str) -> Result<crate::diag::DiagReport, String> {
        let m = self.manifest(id)?;
        let meta = m.meta().map_err(|e| e.to_string())?;
        if meta.kind != TaskKind::Download {
            return Err("只有下载任务支持速度诊断".into());
        }
        let dest = PathBuf::from(meta.local_paths.first().cloned().unwrap_or_default());
        let m2 = m.clone();
        let samples = self
            .rt
            .spawn_blocking(move || {
                let mut v = Vec::new();
                let _ = m2.for_each(None, |it| {
                    if it.size > 0 && it.size <= 8 * 1024 * 1024 {
                        v.push((it.key.clone(), it.size));
                    }
                    v.len() < 600
                });
                v
            })
            .await
            .map_err(|e| e.to_string())?;
        let client = (self.provider)(&meta.profile_id)?;
        let conc = meta.options.max_concurrency.clamp(16, 512);
        let bucket = meta.bucket.clone();
        let r = self
            .rt
            .spawn(
                async move { crate::diag::diagnose(&client, &bucket, &dest, samples, conc).await },
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(r)
    }

    /// 同步删除：删除“远端已删除”条目对应的本地文件，并从清单移除。返回删除的文件数。
    pub async fn delete_local_for_remote_deleted(&self, id: &str) -> Result<u64, String> {
        let m = self.manifest(id)?;
        let meta = m.meta().map_err(|e| e.to_string())?;
        if meta.kind != TaskKind::Download {
            return Err("只有下载任务支持同步删除".into());
        }
        if !meta.list_done {
            return Err("本次同步的列举尚未完成，为避免误删暂不能执行".into());
        }
        if meta.options.save_mode == kodo_core::SaveMode::Archive {
            return Err("打包保存的文件在 tar 分卷里，无法单独删除".into());
        }
        let dest = PathBuf::from(meta.local_paths.first().cloned().unwrap_or_default());
        let m2 = m.clone();
        self.rt
            .spawn_blocking(move || {
                let mut ids = Vec::new();
                let mut deleted = 0u64;
                let _ = m2.for_each(Some(ItemState::RemoteDeleted), |it| {
                    if let Some(p) = it
                        .local_rel_path
                        .as_ref()
                        .and_then(|r| join_under(&dest, Path::new(r)))
                    {
                        if std::fs::remove_file(&p).is_ok() {
                            deleted += 1;
                        }
                    }
                    ids.push(it.id);
                    true
                });
                m2.delete_items(&ids).map_err(|e| e.to_string())?;
                Ok(deleted)
            })
            .await
            .map_err(|e| e.to_string())?
    }

    pub fn page(&self, id: &str, q: &PageQuery) -> Result<Page, String> {
        self.manifest(id)?.page(q).map_err(|e| e.to_string())
    }

    pub fn error_groups(&self, id: &str) -> Result<Vec<ErrorGroup>, String> {
        self.manifest(id)?.error_groups().map_err(|e| e.to_string())
    }

    pub fn export_csv(
        &self,
        id: &str,
        out: &Path,
        state: Option<ItemState>,
    ) -> Result<u64, String> {
        self.manifest(id)?
            .export_csv(out, state)
            .map_err(|e| e.to_string())
    }

    pub fn update_options(&self, id: &str, options: TransferOptions) -> Result<(), String> {
        self.manifest(id)?
            .update_meta(|m| m.options = options)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn summary(&self, id: &str) -> Result<TaskSummary, String> {
        let (m, progress) = {
            let t = self.tasks.lock();
            let e = t.get(id).ok_or("任务不存在")?;
            (
                e.manifest.clone(),
                e.running.as_ref().map(|r| r.progress.snapshot()),
            )
        };
        let queued = self.queue.lock().iter().any(|x| x == id);
        Ok(TaskSummary {
            meta: m.meta().map_err(|e| e.to_string())?,
            counts: m.counts().map_err(|e| e.to_string())?,
            progress,
            queued,
        })
    }

    pub fn list(&self) -> Vec<TaskSummary> {
        let ids: Vec<String> = self.tasks.lock().keys().cloned().collect();
        let mut out: Vec<TaskSummary> = ids
            .iter()
            .filter_map(|id| {
                // 清单库正忙时偶尔读取失败：稍等再试一次，仍失败才从这次的列表里略过
                self.summary(id)
                    .or_else(|_| {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        self.summary(id)
                    })
                    .map_err(|e| tracing::warn!(task = %id, "读取任务摘要失败: {e}"))
                    .ok()
            })
            .collect();
        out.sort_by_key(|t| std::cmp::Reverse(t.meta.created_at));
        out
    }

    fn pump(self: &Arc<Self>) {
        loop {
            let running = self
                .tasks
                .lock()
                .values()
                .filter(|e| e.running.is_some())
                .count();
            if running >= self.max_running.load(Ordering::Relaxed) {
                return;
            }
            let Some(id) = self.queue.lock().pop_front() else {
                return;
            };
            if let Err(e) = self.launch(&id) {
                tracing::error!(task = %id, "启动失败: {e}");
                if let Ok(m) = self.manifest(&id) {
                    let _ = m.update_meta(|meta| {
                        meta.status = TaskStatus::Error;
                        meta.last_error = Some(e.clone());
                    });
                }
                let _ = self.events.send(TaskEvent::Finished {
                    id: id.clone(),
                    result: RunResult::Error { message: e },
                });
            }
        }
    }

    fn launch(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let m = self.manifest(id)?;
        let meta = m.meta().map_err(|e| e.to_string())?;
        let client = (self.provider)(&meta.profile_id)?;
        let cancel = CancellationToken::new();
        let progress = Arc::new(Progress::default());
        let rate = match meta.kind {
            TaskKind::Download => self.download_rate.clone(),
            TaskKind::Upload => self.upload_rate.clone(),
        };
        if meta.options.speed_limit > 0 {
            rate.set_rate(meta.options.speed_limit);
        }
        let ctx = RunContext {
            client,
            manifest: m,
            cancel: cancel.clone(),
            progress: progress.clone(),
            rate,
        };
        {
            let mut t = self.tasks.lock();
            let e = t.get_mut(id).ok_or("任务不存在")?;
            e.running = Some(Running { cancel, progress });
        }
        let _ = self.events.send(TaskEvent::Started { id: id.to_string() });
        let me = self.clone();
        let id = id.to_string();
        let kind = meta.kind;
        self.rt.spawn(async move {
            let ctx2 = ctx.clone();
            let h = tokio::spawn(async move {
                match kind {
                    TaskKind::Download => download::run(ctx2).await,
                    TaskKind::Upload => upload::run(ctx2).await,
                }
            });
            let result = match h.await {
                Ok(r) => r,
                Err(e) => {
                    let _ = ctx.manifest.recover_running();
                    let msg = format!("任务异常退出（已保存进度，可继续）: {e}");
                    let _ = ctx.manifest.update_meta(|m| {
                        m.status = TaskStatus::Error;
                        m.last_error = Some(msg.clone());
                    });
                    RunResult::Error { message: msg }
                }
            };
            if let Some(e) = me.tasks.lock().get_mut(&id) {
                e.running = None;
            }
            let _ = me.events.send(TaskEvent::Finished {
                id: id.clone(),
                result,
            });
            me.pump();
        });
        Ok(())
    }
}

fn default_name(paths: &[String]) -> String {
    let first = paths[0].trim_end_matches(['/', '\\']);
    let base = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let base = if base.is_empty() { "根目录" } else { base };
    if paths.len() > 1 {
        format!("{base} 等 {} 项", paths.len())
    } else {
        base.to_string()
    }
}

fn cleanup_temp_files(m: &Manifest, meta: &TaskMeta) {
    let dest = PathBuf::from(meta.local_paths.first().cloned().unwrap_or_default());
    let _ = m.for_each(Some(ItemState::Pending), |it| {
        if let Some(rel) = kodo_core::path::key_to_relative(&it.key, &meta.remote_base) {
            if let Some(p) = join_under(&dest, &rel) {
                let _ = std::fs::remove_file(kodo_core::path::temp_path(&p));
            }
        }
        true
    });
}
