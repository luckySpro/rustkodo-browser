use serde::{Deserialize, Serialize};

/// 远端对象（列举得到）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteObject {
    pub key: String,
    pub size: u64,
    /// 七牛 hash（qetag）或 S3 ETag（去掉引号）。
    pub etag: String,
    /// 毫秒时间戳。
    pub mtime_ms: i64,
    pub mime: Option<String>,
    /// 0 标准 1 低频 2 归档 3 深度归档 4 归档直读
    pub storage_class: u8,
}

/// 一页列举结果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListPage {
    pub objects: Vec<RemoteObject>,
    pub common_prefixes: Vec<String>,
    /// 下一页 marker，`None` 表示该前缀列举完毕。
    pub next_marker: Option<String>,
}

/// 清单条目状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
    RemoteDeleted,
    NeedRestore,
}

impl ItemState {
    pub const ALL: [ItemState; 7] = [
        ItemState::Pending,
        ItemState::Running,
        ItemState::Done,
        ItemState::Failed,
        ItemState::Skipped,
        ItemState::RemoteDeleted,
        ItemState::NeedRestore,
    ];

    pub fn as_i64(self) -> i64 {
        match self {
            ItemState::Pending => 0,
            ItemState::Running => 1,
            ItemState::Done => 2,
            ItemState::Failed => 3,
            ItemState::Skipped => 4,
            ItemState::RemoteDeleted => 5,
            ItemState::NeedRestore => 6,
        }
    }

    pub fn from_i64(v: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_i64() == v)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ItemState::Pending => "pending",
            ItemState::Running => "running",
            ItemState::Done => "done",
            ItemState::Failed => "failed",
            ItemState::Skipped => "skipped",
            ItemState::RemoteDeleted => "remote_deleted",
            ItemState::NeedRestore => "need_restore",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.as_str() == s)
    }
}

/// 任务类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Download,
    Upload,
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskKind::Download => "download",
            TaskKind::Upload => "upload",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "download" => Some(Self::Download),
            "upload" => Some(Self::Upload),
            _ => None,
        }
    }
}

/// 任务整体状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// 新建，尚未开始。
    Created,
    /// 正在列举/传输。
    Running,
    /// 用户暂停。
    Paused,
    /// 全部条目到达终态（可能有失败）。
    Completed,
    /// 无法继续（例如凭据失效），需要用户处理。
    Error,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Created => "created",
            TaskStatus::Running => "running",
            TaskStatus::Paused => "paused",
            TaskStatus::Completed => "completed",
            TaskStatus::Error => "error",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "created" => Some(Self::Created),
            "running" => Some(Self::Running),
            "paused" => Some(Self::Paused),
            "completed" => Some(Self::Completed),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// 下载任务选项（存入清单库 task.options_json）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TransferOptions {
    /// 小文件并发（初始值，AIMD 会在 [1, max] 内调整）。
    pub concurrency: usize,
    /// 并发上限。
    pub max_concurrency: usize,
    /// 列举并发。
    pub list_concurrency: usize,
    /// 大于该值走分片（字节）。
    pub multipart_threshold: u64,
    /// 分片大小（字节）。
    pub part_size: u64,
    /// 单文件分片并发。
    pub part_concurrency: usize,
    /// 同时进行的大文件数。
    pub large_file_slots: usize,
    /// 限速（字节/秒），0 不限。
    pub speed_limit: u64,
    /// 已存在文件的处理方式。
    pub overwrite: OverwritePolicy,
    /// 完成后用 qetag 严格校验。
    pub verify_hash: bool,
    /// 单条目最大重试次数。
    pub max_attempts: u32,
    /// 上传：跳过空目录。
    pub skip_empty_dirs: bool,
    /// 下载域名（为空则由客户端自动选择）。
    pub domain: Option<String>,
    /// 上传：存储类型（0 标准 1 低频 2 归档 3 深度归档 4 归档直读）。
    pub storage_class: Option<u8>,
    /// 下载：保存方式。
    pub save_mode: SaveMode,
    /// 下载（先存本地再转存）：暂存目录，为空则用系统缓存目录。
    pub staging_dir: Option<String>,
    /// 下载（先存本地再转存）：暂存区最多积压多少 MB，满了就等转存腾出空间再继续下载。
    pub staging_limit_mb: u64,
    /// 下载（打包保存）：每个 tar 分卷的大小上限（MB）。默认 4000，兼容 FAT32 的 4 GB 单文件限制。
    pub archive_volume_mb: u64,
}

/// 下载文件的保存方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveMode {
    /// 直接写入目标目录。
    #[default]
    Direct,
    /// 先下载到本机暂存目录，再在后台按目标盘能承受的速度搬过去。
    Staging,
    /// 小文件顺序写进 tar 分卷（大文件仍按原样保存）。
    Archive,
}

impl TransferOptions {
    /// v0.1.0 的默认并发（32 起步、上限 128、列举 8）偏保守。
    /// 用户没改过时（仍等于旧默认）升级到新默认，返回是否有改动。
    pub fn upgrade_legacy_defaults(&mut self) -> bool {
        if self.concurrency == 32 && self.max_concurrency == 128 && self.list_concurrency == 8 {
            let d = Self::default();
            self.concurrency = d.concurrency;
            self.max_concurrency = d.max_concurrency;
            self.list_concurrency = d.list_concurrency;
            return true;
        }
        false
    }
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            concurrency: 64,
            max_concurrency: 512,
            list_concurrency: 16,
            multipart_threshold: 16 * 1024 * 1024,
            part_size: 8 * 1024 * 1024,
            part_concurrency: 6,
            large_file_slots: 4,
            speed_limit: 0,
            overwrite: OverwritePolicy::SkipSame,
            verify_hash: false,
            max_attempts: 5,
            skip_empty_dirs: true,
            domain: None,
            storage_class: None,
            save_mode: SaveMode::Direct,
            staging_dir: None,
            staging_limit_mb: 20 * 1024,
            archive_volume_mb: 4000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverwritePolicy {
    /// 大小一致（及可选 hash 一致）则跳过，否则覆盖。
    SkipSame,
    /// 总是覆盖。
    Always,
    /// 已存在即跳过。
    Never,
}

/// 状态计数快照。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StateCounts {
    pub pending: u64,
    pub running: u64,
    pub done: u64,
    pub failed: u64,
    pub skipped: u64,
    pub remote_deleted: u64,
    pub need_restore: u64,
    pub total: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
}

impl StateCounts {
    pub fn add(&mut self, state: ItemState, n: u64) {
        match state {
            ItemState::Pending => self.pending += n,
            ItemState::Running => self.running += n,
            ItemState::Done => self.done += n,
            ItemState::Failed => self.failed += n,
            ItemState::Skipped => self.skipped += n,
            ItemState::RemoteDeleted => self.remote_deleted += n,
            ItemState::NeedRestore => self.need_restore += n,
        }
        self.total += n;
    }

    /// 是否已无可执行条目。
    pub fn is_settled(&self) -> bool {
        self.pending == 0 && self.running == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrip() {
        for s in ItemState::ALL {
            assert_eq!(ItemState::from_i64(s.as_i64()), Some(s));
            assert_eq!(ItemState::parse(s.as_str()), Some(s));
        }
    }

    #[test]
    fn options_default_from_partial_json() {
        let o: TransferOptions = serde_json::from_str(r#"{"concurrency":4}"#).unwrap();
        assert_eq!(o.concurrency, 4);
        assert_eq!(o.max_attempts, 5);
    }
}
