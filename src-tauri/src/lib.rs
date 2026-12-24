//! BucketFerry 云渡 桌面端：Tauri 命令即本地 API，所有输入在 Rust 端校验。

mod ops;
mod profiles;
mod settings;
mod update;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use kodo_client::{BucketInfo, Client, Credentials, RegionInfo};
use kodo_core::{ItemState, ListPage, TransferOptions};
use kodo_manifest::{ErrorGroup, Page, PageQuery};
use kodo_transfer::manager::{NewDownload, NewUpload};
use kodo_transfer::{TaskManager, TaskSummary};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{Manager, State};

use profiles::{Profile, ProfileStore};
use settings::{Settings, SettingsStore};

pub struct AppState {
    data_dir: PathBuf,
    profiles: Arc<ProfileStore>,
    settings_store: SettingsStore,
    settings: Mutex<Settings>,
    clients: Arc<Mutex<HashMap<String, Client>>>,
    mgr: Arc<TaskManager>,
    updater: update::Updater,
}

type R<T> = Result<T, String>;

impl AppState {
    fn client(&self, profile_id: &str) -> R<Client> {
        get_client(&self.profiles, &self.clients, profile_id)
    }
}

fn get_client(
    profiles: &ProfileStore,
    cache: &Mutex<HashMap<String, Client>>,
    id: &str,
) -> R<Client> {
    if let Some(c) = cache.lock().get(id) {
        return Ok(c.clone());
    }
    let p = profiles.get(id).ok_or("账号不存在")?;
    let creds = profiles.credentials(id)?;
    let c = Client::new(p.client_config(), creds).map_err(|e| e.to_string())?;
    cache.lock().insert(id.to_string(), c.clone());
    Ok(c)
}

fn check_bucket(b: &str) -> R<()> {
    if b.is_empty()
        || b.len() > 63
        || !b
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err("空间名称不合法".into());
    }
    Ok(())
}

fn check_key(k: &str) -> R<()> {
    if k.len() > 1024 || k.contains('\0') {
        return Err("文件名不合法".into());
    }
    Ok(())
}

// ---------------- 账号 ----------------

#[derive(Serialize)]
struct ProfilesView {
    profiles: Vec<Profile>,
    active: Option<String>,
}

#[tauri::command]
fn profiles_list(st: State<'_, AppState>) -> ProfilesView {
    let (profiles, active) = st.profiles.list();
    ProfilesView { profiles, active }
}

#[tauri::command]
async fn profile_test(
    profile: Profile,
    secret: Option<String>,
    st: State<'_, AppState>,
) -> R<usize> {
    let sk = match secret.filter(|s| !s.is_empty()) {
        Some(s) => s,
        None => st.profiles.credentials(&profile.id)?.secret_key,
    };
    let c = Client::new(
        profile.client_config(),
        Credentials::new(profile.access_key.trim(), sk.trim()),
    )
    .map_err(|e| e.to_string())?;
    c.list_buckets()
        .await
        .map(|b| b.len())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn profile_save(
    mut profile: Profile,
    secret: Option<String>,
    st: State<'_, AppState>,
) -> R<Profile> {
    if profile.name.trim().is_empty() {
        profile.name = profile.access_key.chars().take(8).collect();
    }
    if profile.access_key.trim().is_empty() {
        return Err("AccessKey 不能为空".into());
    }
    if profile.id.is_empty() && secret.as_deref().unwrap_or("").is_empty() {
        return Err("SecretKey 不能为空".into());
    }
    profile.access_key = profile.access_key.trim().to_string();
    let saved = st
        .profiles
        .upsert(profile, secret.map(|s| s.trim().to_string()))?;
    st.clients.lock().remove(&saved.id);
    Ok(saved)
}

#[tauri::command]
fn profile_delete(id: String, st: State<'_, AppState>) -> R<()> {
    st.clients.lock().remove(&id);
    st.profiles.remove(&id)
}

#[tauri::command]
fn profile_activate(id: String, st: State<'_, AppState>) -> R<()> {
    st.profiles.get(&id).ok_or("账号不存在")?;
    st.profiles.set_active(Some(id))
}

#[tauri::command]
fn profile_set_domain(
    id: String,
    bucket: String,
    domain: Option<String>,
    st: State<'_, AppState>,
) -> R<()> {
    check_bucket(&bucket)?;
    if let Some(d) = domain.as_deref().filter(|d| !d.is_empty()) {
        if !(d.starts_with("http://") || d.starts_with("https://")) {
            return Err("域名需以 http:// 或 https:// 开头".into());
        }
    }
    st.profiles.set_bucket_domain(&id, &bucket, domain)?;
    // 客户端里带着域名配置（阿里云只能用自定义域名访问时会用到），下次使用时重建
    st.clients.lock().remove(&id);
    Ok(())
}

// ---------------- 空间与文件 ----------------

#[tauri::command]
async fn regions_list(profile: String, st: State<'_, AppState>) -> R<Vec<RegionInfo>> {
    st.client(&profile)?
        .list_regions()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn buckets_list(profile: String, st: State<'_, AppState>) -> R<Vec<BucketInfo>> {
    st.client(&profile)?
        .list_buckets()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn bucket_create(
    profile: String,
    name: String,
    region: String,
    st: State<'_, AppState>,
) -> R<()> {
    check_bucket(&name)?;
    st.client(&profile)?
        .create_bucket(&name, &region)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn bucket_delete(profile: String, name: String, st: State<'_, AppState>) -> R<()> {
    check_bucket(&name)?;
    st.client(&profile)?
        .delete_bucket(&name)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn bucket_remark(
    profile: String,
    name: String,
    remark: String,
    st: State<'_, AppState>,
) -> R<()> {
    check_bucket(&name)?;
    if remark.chars().count() > 100 {
        return Err("备注最多 100 字".into());
    }
    st.client(&profile)?
        .update_bucket_remark(&name, &remark)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn bucket_domains(
    profile: String,
    bucket: String,
    st: State<'_, AppState>,
) -> R<Vec<String>> {
    check_bucket(&bucket)?;
    st.client(&profile)?
        .bucket_domains(&bucket)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn objects_list(
    profile: String,
    bucket: String,
    prefix: String,
    marker: Option<String>,
    limit: Option<u32>,
    st: State<'_, AppState>,
) -> R<ListPage> {
    check_bucket(&bucket)?;
    check_key(&prefix)?;
    st.client(&profile)?
        .list(
            &bucket,
            &prefix,
            true,
            marker.as_deref(),
            limit.unwrap_or(500).clamp(1, 1000),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn folder_create(
    profile: String,
    bucket: String,
    key: String,
    st: State<'_, AppState>,
) -> R<()> {
    check_bucket(&bucket)?;
    check_key(&key)?;
    let key = if key.ends_with('/') {
        key
    } else {
        format!("{key}/")
    };
    st.client(&profile)?
        .put_object(&bucket, &key, Bytes::new(), None)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn object_url(
    profile: String,
    bucket: String,
    key: String,
    domain: Option<String>,
    expires_secs: Option<u64>,
    st: State<'_, AppState>,
) -> R<String> {
    check_bucket(&bucket)?;
    check_key(&key)?;
    let domain = domain.or_else(|| {
        st.profiles
            .get(&profile)
            .and_then(|p| p.bucket_domains.get(&bucket).cloned())
    });
    st.client(&profile)?
        .download_url(
            &bucket,
            &key,
            domain.as_deref(),
            expires_secs.unwrap_or(3600).clamp(60, 7 * 24 * 3600),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn object_text(
    profile: String,
    bucket: String,
    key: String,
    st: State<'_, AppState>,
) -> R<String> {
    let url = object_url(profile.clone(), bucket, key, None, Some(600), st.clone()).await?;
    let c = st.client(&profile)?;
    let resp = c
        .get(&url, Some((0, 256 * 1024 - 1)))
        .await
        .or(c.get(&url, None).await)
        .map_err(|e| e.to_string())?;
    let b = resp.bytes().await.map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&b[..b.len().min(256 * 1024)]).into_owned())
}

#[tauri::command]
async fn objects_op(
    app: tauri::AppHandle,
    profile: String,
    bucket: String,
    keys: Vec<String>,
    op: ops::OpKind,
    st: State<'_, AppState>,
) -> R<String> {
    check_bucket(&bucket)?;
    if keys.is_empty() {
        return Err("没有选择文件".into());
    }
    for k in &keys {
        check_key(k)?;
    }
    let client = st.client(&profile)?;
    let job_id = uuid::Uuid::new_v4().simple().to_string();
    tauri::async_runtime::spawn(ops::run(app, client, bucket, keys, op, job_id.clone()));
    Ok(job_id)
}

// ---------------- 传输任务 ----------------

fn effective_options(
    st: &AppState,
    profile: &str,
    bucket: &str,
    mut o: TransferOptions,
) -> TransferOptions {
    if o.domain.as_deref().unwrap_or("").is_empty() {
        o.domain = st
            .profiles
            .get(profile)
            .and_then(|p| p.bucket_domains.get(bucket).cloned());
    }
    o
}

#[tauri::command]
fn tasks_list(st: State<'_, AppState>) -> Vec<TaskSummary> {
    st.mgr.list()
}

#[tauri::command]
fn task_summary(id: String, st: State<'_, AppState>) -> R<TaskSummary> {
    st.mgr.summary(&id)
}

#[tauri::command]
fn task_create_download(
    mut spec: NewDownload,
    list_file: Option<String>,
    st: State<'_, AppState>,
) -> R<String> {
    check_bucket(&spec.bucket)?;
    if spec.dest.trim().is_empty() {
        return Err("请选择保存目录".into());
    }
    st.profiles.get(&spec.profile_id).ok_or("账号不存在")?;
    spec.options = effective_options(&st, &spec.profile_id, &spec.bucket, spec.options);
    match list_file {
        Some(f) => st
            .mgr
            .create_download_from_list(spec, std::path::Path::new(&f), true),
        None => st.mgr.create_download(spec, true),
    }
}

#[tauri::command]
fn task_create_upload(spec: NewUpload, st: State<'_, AppState>) -> R<String> {
    check_bucket(&spec.bucket)?;
    check_key(&spec.remote_prefix)?;
    st.profiles.get(&spec.profile_id).ok_or("账号不存在")?;
    for p in &spec.local_paths {
        if !std::path::Path::new(p).exists() {
            return Err(format!("本地路径不存在: {p}"));
        }
    }
    st.mgr.create_upload(spec, true)
}

#[tauri::command]
fn task_start(id: String, st: State<'_, AppState>) -> R<()> {
    st.mgr.start(&id)
}

#[tauri::command]
fn task_pause(id: String, st: State<'_, AppState>) -> R<()> {
    st.mgr.pause(&id)
}

#[tauri::command]
fn tasks_pause_all(st: State<'_, AppState>) {
    st.mgr.pause_all()
}

#[tauri::command]
fn tasks_start_all(st: State<'_, AppState>) {
    for t in st.mgr.list() {
        if !matches!(t.meta.status, kodo_core::TaskStatus::Completed) {
            let _ = st.mgr.start(&t.meta.id);
        }
    }
}

#[tauri::command]
async fn task_remove(id: String, st: State<'_, AppState>) -> R<()> {
    st.mgr.remove(&id).await
}

#[tauri::command]
fn task_sync(id: String, st: State<'_, AppState>) -> R<()> {
    st.mgr.sync(&id)
}

#[tauri::command]
async fn task_verify(id: String, strict: bool, st: State<'_, AppState>) -> R<u64> {
    st.mgr.verify_local(&id, strict).await
}

#[tauri::command]
async fn task_diagnose(id: String, st: State<'_, AppState>) -> R<kodo_transfer::diag::DiagReport> {
    st.mgr.diagnose(&id).await
}

#[tauri::command]
fn task_retry_failed(id: String, st: State<'_, AppState>) -> R<u64> {
    st.mgr.retry_failed(&id, true)
}

#[tauri::command]
fn task_retry_items(id: String, ids: Vec<i64>, st: State<'_, AppState>) -> R<u64> {
    st.mgr.retry_items(&id, &ids)
}

#[tauri::command]
fn task_page(id: String, query: PageQuery, st: State<'_, AppState>) -> R<Page> {
    st.mgr.page(&id, &query)
}

#[tauri::command]
fn task_errors(id: String, st: State<'_, AppState>) -> R<Vec<ErrorGroup>> {
    st.mgr.error_groups(&id)
}

#[tauri::command]
fn task_export(id: String, path: String, state: Option<String>, st: State<'_, AppState>) -> R<u64> {
    let s = match state.filter(|s| !s.is_empty()) {
        Some(s) => Some(ItemState::parse(&s).ok_or("未知状态")?),
        None => None,
    };
    st.mgr.export_csv(&id, std::path::Path::new(&path), s)
}

/// 同步删除：界面二次确认后调用，`expected` 必须与当前“远端已删除”数量一致，防止误删。
#[tauri::command]
async fn task_delete_remote_deleted(id: String, expected: u64, st: State<'_, AppState>) -> R<u64> {
    let n = st.mgr.summary(&id)?.counts.remote_deleted;
    if n != expected {
        return Err(format!("待删除数量已变化（{n}），请刷新后重新确认"));
    }
    st.mgr.delete_local_for_remote_deleted(&id).await
}

#[tauri::command]
fn task_update_options(id: String, options: TransferOptions, st: State<'_, AppState>) -> R<()> {
    st.mgr.update_options(&id, options)
}

// ---------------- 设置与系统 ----------------

#[tauri::command]
fn settings_get(st: State<'_, AppState>) -> Settings {
    st.settings.lock().clone()
}

#[tauri::command]
fn settings_save(settings: Settings, st: State<'_, AppState>) -> R<()> {
    let mut s = settings;
    s.max_running_tasks = s.max_running_tasks.clamp(1, 8);
    s.download.concurrency = s.download.concurrency.clamp(1, 512);
    s.download.max_concurrency = s
        .download
        .max_concurrency
        .clamp(s.download.concurrency, 512);
    s.upload.concurrency = s.upload.concurrency.clamp(1, 256);
    s.upload.max_concurrency = s.upload.max_concurrency.clamp(s.upload.concurrency, 256);
    st.settings_store.save(&s)?;
    st.mgr.set_max_running(s.max_running_tasks);
    st.mgr
        .set_speed_limits(s.download_limit_kb * 1024, s.upload_limit_kb * 1024);
    *st.settings.lock() = s;
    Ok(())
}

#[tauri::command]
fn settings_reset(st: State<'_, AppState>) -> R<Settings> {
    let s = Settings::default();
    settings_save(s.clone(), st)?;
    Ok(s)
}

#[derive(Serialize, Deserialize)]
struct AppInfo {
    version: String,
    data_dir: String,
    os: String,
    arch: String,
}

#[tauri::command]
fn app_info(st: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        data_dir: st.data_dir.to_string_lossy().into(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
    }
}

#[tauri::command]
async fn update_check(st: State<'_, AppState>) -> R<update::UpdateStatus> {
    Ok(st.updater.check().await)
}

#[derive(Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum UpdateProgress {
    Started { total: Option<u64> },
    Progress { downloaded: u64 },
    Finished,
}

/// 下载、验签、安装后重启。调用前前端须等待所有保存完成（传输任务会先暂停并落库）。
#[tauri::command]
async fn update_install(
    app: tauri::AppHandle,
    on_event: tauri::ipc::Channel<UpdateProgress>,
    st: State<'_, AppState>,
) -> R<()> {
    st.mgr.pause_all();
    // 暂停有收尾上限，这里再兜底：目标盘卡死时也不让升级一直等下去
    for t in st.mgr.list() {
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            st.mgr.wait_idle(&t.meta.id),
        )
        .await;
    }
    #[cfg(desktop)]
    {
        use tauri_plugin_updater::UpdaterExt;
        // 官方源在国内经常连不上或很慢：检查和下载都依次尝试官方源和镜像，签名照常校验
        let mut endpoints: Vec<url::Url> = Vec::new();
        if let Ok(base) = std::env::var("RUSTKODO_UPDATE_BASE") {
            if base.starts_with("http") {
                endpoints.push(
                    format!("{base}/latest.json")
                        .parse()
                        .map_err(|e: url::ParseError| e.to_string())?,
                );
            }
        }
        if endpoints.is_empty() {
            for base in update::SOURCES {
                endpoints.push(
                    format!("{base}/latest.json")
                        .parse()
                        .map_err(|e: url::ParseError| e.to_string())?,
                );
            }
        }
        let updater = app
            .updater_builder()
            .endpoints(endpoints)
            .map_err(|e| e.to_string())?
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|e| e.to_string())?;
        let Some(mut update) = updater
            .check()
            .await
            .map_err(|e| format!("读取升级信息失败（官方源和镜像都没连上）: {e}"))?
        else {
            return Err("没有可用的更新".into());
        };
        let mut errors = Vec::new();
        let mut bytes = None;
        for url in update::download_candidates(&update.download_url) {
            update.download_url = url.clone();
            // 下载整个安装包允许慢一些
            update.timeout = Some(std::time::Duration::from_secs(15 * 60));
            let mut downloaded = 0u64;
            let mut started = false;
            let ch = on_event.clone();
            let res = update
                .download(
                    |chunk, total| {
                        if !started {
                            let _ = ch.send(UpdateProgress::Started { total });
                            started = true;
                        }
                        downloaded += chunk as u64;
                        let _ = ch.send(UpdateProgress::Progress { downloaded });
                    },
                    || {},
                )
                .await;
            match res {
                Ok(b) => {
                    bytes = Some(b);
                    break;
                }
                Err(e) => {
                    tracing::warn!(%url, "下载升级包失败: {e}");
                    errors.push(format!("{}: {e}", url.host_str().unwrap_or("")));
                }
            }
        }
        let Some(bytes) = bytes else {
            return Err(format!("下载升级包失败：{}", errors.join("；")));
        };
        let _ = on_event.send(UpdateProgress::Finished);
        // Windows 上安装程序会接管并关闭本程序，装完自动重新打开
        update
            .install(bytes)
            .map_err(|e| format!("安装升级包失败: {e}"))?;
        app.restart();
    }
    #[allow(unreachable_code)]
    Err("当前平台请前往下载页面更新".into())
}

/// 数据目录沿用改名前的 `RustKodo`：账号、任务清单和设置都在这里，换目录会让老用户的数据“消失”。
fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("RUSTKODO_DATA_DIR") {
        return PathBuf::from(d);
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("RustKodo")
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RUSTKODO_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .try_init();
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let profiles = Arc::new(ProfileStore::open(&dir));
    let settings_store = SettingsStore::new(&dir);
    let settings = settings_store.load().unwrap_or_else(|e| {
        tracing::error!("{e}，使用默认设置");
        Settings::default()
    });
    let clients: Arc<Mutex<HashMap<String, Client>>> = Arc::new(Mutex::new(HashMap::new()));
    let provider: kodo_transfer::ClientProvider = {
        let profiles = profiles.clone();
        let clients = clients.clone();
        Arc::new(move |id: &str| get_client(&profiles, &clients, id))
    };
    // 在 Tauri 的 tokio 运行时中打开，任务管理器之后用这个运行时派生传输任务
    let mgr = tauri::async_runtime::block_on(async {
        TaskManager::open(dir.join("tasks"), provider, settings.resume_on_start)
    })
    .expect("无法打开任务目录");
    mgr.set_speed_limits(
        settings.download_limit_kb * 1024,
        settings.upload_limit_kb * 1024,
    );

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .setup(move |app| {
            #[cfg(desktop)]
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;
            let pubkey = app
                .config()
                .plugins
                .0
                .get("updater")
                .and_then(|u| u.get("pubkey"))
                .and_then(|p| p.as_str())
                .unwrap_or_default()
                .to_string();
            let updater = update::Updater::new(pubkey, &dir, env!("CARGO_PKG_VERSION"));
            let max_running = settings.max_running_tasks;
            app.manage(AppState {
                data_dir: dir.clone(),
                profiles: profiles.clone(),
                settings_store,
                settings: Mutex::new(settings.clone()),
                clients: clients.clone(),
                mgr: mgr.clone(),
                updater,
            });
            let mgr2 = mgr.clone();
            tauri::async_runtime::spawn(async move {
                mgr2.set_max_running(max_running);
                mgr2.kick();
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                // 关闭窗口前暂停任务，确保进度落库（清单本身崩溃安全，此处为尽快释放网络）
                if let Some(st) = window.try_state::<AppState>() {
                    st.mgr.pause_all();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            profiles_list,
            profile_test,
            profile_save,
            profile_delete,
            profile_activate,
            profile_set_domain,
            regions_list,
            buckets_list,
            bucket_create,
            bucket_delete,
            bucket_remark,
            bucket_domains,
            objects_list,
            folder_create,
            object_url,
            object_text,
            objects_op,
            tasks_list,
            task_summary,
            task_create_download,
            task_create_upload,
            task_start,
            task_pause,
            tasks_pause_all,
            tasks_start_all,
            task_remove,
            task_sync,
            task_verify,
            task_diagnose,
            task_retry_failed,
            task_retry_items,
            task_page,
            task_errors,
            task_export,
            task_delete_remote_deleted,
            task_update_options,
            settings_get,
            settings_save,
            settings_reset,
            app_info,
            update_check,
            update_install,
        ])
        .run(tauri::generate_context!())
        .expect("启动 BucketFerry 失败");
}
