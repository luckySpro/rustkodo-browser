//! 应用设置（界面内管理，JSON 存储）。

use std::path::{Path, PathBuf};

use kodo_core::TransferOptions;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// zh-CN / zh-TW / en / ja / system
    pub language: String,
    /// light / dark / system
    pub theme: String,
    /// 主题色：cangl / zhuqiang / daiqing / dianqing / jiangzi / canghuang
    pub accent: String,
    pub download_dir: String,
    pub max_running_tasks: usize,
    pub download_limit_kb: u64,
    pub upload_limit_kb: u64,
    pub download: TransferOptions,
    pub upload: TransferOptions,
    /// 启动时自动继续未完成任务
    pub resume_on_start: bool,
    pub page_size: u32,
    pub check_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let mut upload = TransferOptions {
            overwrite: kodo_core::OverwritePolicy::Always,
            ..Default::default()
        };
        upload.concurrency = 16;
        upload.max_concurrency = 128;
        Self {
            language: "system".into(),
            theme: "system".into(),
            accent: "cangl".into(),
            download_dir: dirs::download_dir()
                .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            max_running_tasks: 2,
            download_limit_kb: 0,
            upload_limit_kb: 0,
            download: TransferOptions::default(),
            upload,
            resume_on_start: true,
            page_size: 500,
            check_update: true,
        }
    }
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("settings.json"),
        }
    }

    pub fn load(&self) -> Result<Settings, String> {
        match std::fs::read(&self.path) {
            Ok(b) => {
                let mut s: Settings = serde_json::from_slice(&b)
                    .map_err(|e| format!("设置文件解析失败（{}）：{e}", self.path.display()))?;
                // 旧版默认并发偏保守，没改过的升级到新默认
                if s.download.upgrade_legacy_defaults() {
                    let _ = self.save(&s);
                }
                Ok(s)
            }
            Err(_) => Ok(Settings::default()),
        }
    }

    pub fn save(&self, s: &Settings) -> Result<(), String> {
        crate::profiles::atomic_write(&self.path, &serde_json::to_vec_pretty(s).unwrap())
    }
}
