//! 传输引擎。
//!
//! 数据流：列举器池 → 清单库（批量事务） → 调度器按批领取 → 小文件池 / 大文件池 → 结果批量落库。
//! 内存只保存“正在跑的 + 下一批”，与清单总量无关。

pub mod diag;
pub mod download;
pub mod limiter;
pub mod listing;
pub mod manager;
pub mod progress;
mod recorder;
mod sched;
pub mod sink;
pub mod upload;
mod util;

use std::sync::Arc;

use kodo_client::Client;
use kodo_manifest::Manifest;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

pub use limiter::{Aimd, RateLimiter};
pub use manager::{ClientProvider, TaskManager, TaskSummary};
pub use progress::{Progress, ProgressSnapshot};

/// 一次运行所需的上下文。
#[derive(Clone)]
pub struct RunContext {
    pub client: Client,
    pub manifest: Manifest,
    pub cancel: CancellationToken,
    pub progress: Arc<Progress>,
    pub rate: Arc<RateLimiter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunResult {
    /// 所有条目到达终态。
    Completed { failed: u64 },
    /// 被用户暂停或取消。
    Paused,
    /// 无法继续。
    Error { message: String },
}
