//! 账号档案：元信息存 JSON，SecretKey 存系统钥匙串；钥匙串不可用时退回仅本用户可读的本地文件。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kodo_client::{ClientConfig, Credentials, Mode, Provider};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// 钥匙串里的服务名，沿用改名前的值，否则已保存的密钥读不出来。
const SERVICE: &str = "group.mj.rustkodo";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub mode: Mode,
    /// S3 模式的平台；旧账号没有此字段，按“其它 S3 兼容存储”处理
    #[serde(default)]
    pub provider: Provider,
    #[serde(default = "default_uc")]
    pub uc_url: String,
    #[serde(default)]
    pub s3_endpoint: Option<String>,
    #[serde(default)]
    pub s3_region: Option<String>,
    #[serde(default)]
    pub s3_path_style: bool,
    /// 只使用这些空间（子账号没有列出全部空间的权限时填写）
    #[serde(default)]
    pub buckets: Vec<String>,
    pub access_key: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub remark: String,
    /// 桶 → 首选下载域名
    #[serde(default)]
    pub bucket_domains: HashMap<String, String>,
}

fn default_uc() -> String {
    kodo_client::DEFAULT_UC_URL.to_string()
}

impl Profile {
    pub fn client_config(&self) -> ClientConfig {
        ClientConfig {
            mode: self.mode,
            uc_url: if self.uc_url.is_empty() {
                default_uc()
            } else {
                self.uc_url.clone()
            },
            s3_endpoint: self.s3_endpoint.clone(),
            s3_region: self.s3_region.clone(),
            s3_path_style: self.s3_path_style,
            provider: self.provider,
            buckets: self.buckets.clone(),
            bucket_domains: self.bucket_domains.clone(),
            ..Default::default()
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct FileData {
    profiles: Vec<Profile>,
    active: Option<String>,
}

pub struct ProfileStore {
    path: PathBuf,
    secrets_fallback: PathBuf,
    data: Mutex<FileData>,
    /// 内存缓存，避免频繁访问钥匙串
    secrets: Mutex<HashMap<String, String>>,
}

impl ProfileStore {
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("profiles.json");
        let data = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            secrets_fallback: dir.join("secrets.json"),
            data: Mutex::new(data),
            secrets: Mutex::new(HashMap::new()),
        }
    }

    fn save(&self, d: &FileData) -> Result<(), String> {
        atomic_write(&self.path, &serde_json::to_vec_pretty(d).unwrap())
    }

    pub fn list(&self) -> (Vec<Profile>, Option<String>) {
        let d = self.data.lock();
        (d.profiles.clone(), d.active.clone())
    }

    pub fn get(&self, id: &str) -> Option<Profile> {
        self.data
            .lock()
            .profiles
            .iter()
            .find(|p| p.id == id)
            .cloned()
    }

    #[allow(dead_code)]
    pub fn active(&self) -> Option<Profile> {
        let d = self.data.lock();
        d.active
            .as_ref()
            .and_then(|a| d.profiles.iter().find(|p| &p.id == a).cloned())
    }

    pub fn set_active(&self, id: Option<String>) -> Result<(), String> {
        let mut d = self.data.lock();
        d.active = id;
        self.save(&d)
    }

    /// 新增或更新；`secret` 为 None 时保留原密钥。
    pub fn upsert(&self, mut p: Profile, secret: Option<String>) -> Result<Profile, String> {
        if p.id.is_empty() {
            p.id = uuid::Uuid::new_v4().simple().to_string();
        }
        if p.created_at == 0 {
            p.created_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
        }
        if let Some(s) = secret.filter(|s| !s.is_empty()) {
            self.store_secret(&p.id, &s)?;
        }
        let mut d = self.data.lock();
        match d.profiles.iter_mut().find(|x| x.id == p.id) {
            Some(x) => *x = p.clone(),
            None => d.profiles.push(p.clone()),
        }
        if d.active.is_none() {
            d.active = Some(p.id.clone());
        }
        self.save(&d)?;
        Ok(p)
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        self.delete_secret(id);
        let mut d = self.data.lock();
        d.profiles.retain(|p| p.id != id);
        if d.active.as_deref() == Some(id) {
            d.active = d.profiles.first().map(|p| p.id.clone());
        }
        self.save(&d)
    }

    pub fn set_bucket_domain(
        &self,
        id: &str,
        bucket: &str,
        domain: Option<String>,
    ) -> Result<(), String> {
        let mut d = self.data.lock();
        if let Some(p) = d.profiles.iter_mut().find(|p| p.id == id) {
            match domain.filter(|d| !d.is_empty()) {
                Some(v) => {
                    p.bucket_domains.insert(bucket.to_string(), v);
                }
                None => {
                    p.bucket_domains.remove(bucket);
                }
            }
        }
        self.save(&d)
    }

    pub fn credentials(&self, id: &str) -> Result<Credentials, String> {
        let p = self.get(id).ok_or("账号不存在")?;
        let sk = self
            .load_secret(id)
            .ok_or("找不到该账号的 SecretKey，请重新填写")?;
        Ok(Credentials::new(p.access_key, sk))
    }

    // ---- 密钥 ----

    fn store_secret(&self, id: &str, secret: &str) -> Result<(), String> {
        self.secrets
            .lock()
            .insert(id.to_string(), secret.to_string());
        #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
        {
            if let Ok(entry) = keyring::Entry::new(SERVICE, id) {
                if entry.set_password(secret).is_ok() {
                    self.fallback_remove(id);
                    return Ok(());
                }
            }
        }
        tracing::warn!("系统钥匙串不可用，SecretKey 保存到本地受限文件");
        self.fallback_set(id, Some(secret))
    }

    fn load_secret(&self, id: &str) -> Option<String> {
        if let Some(s) = self.secrets.lock().get(id) {
            return Some(s.clone());
        }
        #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
        {
            if let Ok(entry) = keyring::Entry::new(SERVICE, id) {
                if let Ok(s) = entry.get_password() {
                    self.secrets.lock().insert(id.to_string(), s.clone());
                    return Some(s);
                }
            }
        }
        let s = self.fallback_get(id)?;
        self.secrets.lock().insert(id.to_string(), s.clone());
        Some(s)
    }

    fn delete_secret(&self, id: &str) {
        self.secrets.lock().remove(id);
        #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
        if let Ok(entry) = keyring::Entry::new(SERVICE, id) {
            let _ = entry.delete_credential();
        }
        self.fallback_remove(id);
    }

    fn fallback_map(&self) -> HashMap<String, String> {
        std::fs::read(&self.secrets_fallback)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn fallback_get(&self, id: &str) -> Option<String> {
        self.fallback_map().get(id).cloned()
    }

    fn fallback_set(&self, id: &str, v: Option<&str>) -> Result<(), String> {
        let mut m = self.fallback_map();
        match v {
            Some(v) => {
                m.insert(id.to_string(), v.to_string());
            }
            None => {
                m.remove(id);
            }
        }
        atomic_write(&self.secrets_fallback, &serde_json::to_vec(&m).unwrap())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &self.secrets_fallback,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        Ok(())
    }

    fn fallback_remove(&self, id: &str) {
        if self.secrets_fallback.exists() {
            let _ = self.fallback_set(id, None);
        }
    }
}

/// 临时文件 + rename 原子写入，并保留一份 .bak。
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    if path.exists() {
        let _ = std::fs::copy(path, path.with_extension("json.bak"));
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}
