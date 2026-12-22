//! 任务清单库。
//!
//! 一个任务一份 SQLite 文件（WAL）。条目只存在数据库里，引擎按批领取，
//! 因此内存占用与条目总数无关；进程被强杀后重新打开即可继续。
//!
//! 状态计数由触发器维护在 `counter` 表里，界面轮询计数是 O(1)。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use kodo_core::{ItemState, RemoteObject, StateCounts, TaskKind, TaskStatus, TransferOptions};

pub const SCHEMA_VERSION: i64 = 1;

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("数据库错误: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("文件错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("清单版本 {0} 高于当前客户端支持的 {SCHEMA_VERSION}，请升级客户端")]
    TooNew(i64),
    #[error("清单格式错误: {0}")]
    Invalid(String),
    #[error("CSV 错误: {0}")]
    Csv(#[from] csv::Error),
}

pub type Result<T> = std::result::Result<T, ManifestError>;

/// 任务元信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskMeta {
    pub id: String,
    pub kind: TaskKind,
    pub name: String,
    pub profile_id: String,
    pub bucket: String,
    pub region: String,
    /// 下载：远端选中的前缀/对象列表（JSON 数组）；上传：远端目标前缀。
    pub remote_prefixes: Vec<String>,
    /// 下载：远端前缀基准（用于计算相对路径）。
    pub remote_base: String,
    /// 下载：本地目标目录；上传：本地源路径列表。
    pub local_paths: Vec<String>,
    pub options: TransferOptions,
    pub status: TaskStatus,
    pub created_at: i64,
    pub updated_at: i64,
    pub list_generation: i64,
    /// 本代列举是否完成。
    pub list_done: bool,
    pub last_listed_at: i64,
    pub last_error: Option<String>,
}

/// 清单条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub id: i64,
    pub key: String,
    pub size: u64,
    pub etag: String,
    pub mtime_ms: i64,
    pub storage_class: u8,
    pub state: ItemState,
    pub attempts: u32,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub local_rel_path: Option<String>,
    pub bytes_done: u64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageQuery {
    pub state: Option<ItemState>,
    pub search: Option<String>,
    pub offset: u64,
    pub limit: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    pub items: Vec<Item>,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorGroup {
    pub code: String,
    pub count: u64,
    pub sample: String,
}

/// 批量写入的条目结果。
#[derive(Debug, Clone)]
pub enum Outcome {
    Done {
        id: i64,
        bytes: u64,
        local_rel_path: Option<String>,
    },
    Skipped {
        id: i64,
        reason: &'static str,
    },
    Failed {
        id: i64,
        code: String,
        message: String,
        retry: bool,
    },
    NeedRestore {
        id: i64,
    },
    /// 放回 pending（暂停、取消时）。
    Requeue {
        id: i64,
    },
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS task (
    id TEXT PRIMARY KEY,
    json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS list_cursor (
    prefix TEXT PRIMARY KEY,
    marker TEXT,
    done INTEGER NOT NULL DEFAULT 0,
    generation INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS item (
    id INTEGER PRIMARY KEY,
    key TEXT NOT NULL UNIQUE,
    size INTEGER NOT NULL,
    etag TEXT NOT NULL DEFAULT '',
    mtime INTEGER NOT NULL DEFAULT 0,
    storage_class INTEGER NOT NULL DEFAULT 0,
    state INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    error_code TEXT,
    error_message TEXT,
    local_rel_path TEXT,
    bytes_done INTEGER NOT NULL DEFAULT 0,
    seen_gen INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS item_state_id ON item(state, id);
CREATE INDEX IF NOT EXISTS item_seen ON item(seen_gen);
CREATE TABLE IF NOT EXISTS part (
    item_id INTEGER NOT NULL,
    idx INTEGER NOT NULL,
    etag TEXT,
    PRIMARY KEY (item_id, idx)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS upload_session (
    item_id INTEGER PRIMARY KEY,
    upload_id TEXT NOT NULL,
    part_size INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS counter (
    state INTEGER PRIMARY KEY,
    n INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO counter(state) VALUES (0),(1),(2),(3),(4),(5),(6);
CREATE TRIGGER IF NOT EXISTS item_ai AFTER INSERT ON item BEGIN
    UPDATE counter SET n = n + 1, bytes = bytes + NEW.size WHERE state = NEW.state;
END;
CREATE TRIGGER IF NOT EXISTS item_ad AFTER DELETE ON item BEGIN
    UPDATE counter SET n = n - 1, bytes = bytes - OLD.size WHERE state = OLD.state;
END;
CREATE TRIGGER IF NOT EXISTS item_au AFTER UPDATE OF state, size ON item
WHEN OLD.state != NEW.state OR OLD.size != NEW.size BEGIN
    UPDATE counter SET n = n - 1, bytes = bytes - OLD.size WHERE state = OLD.state;
    UPDATE counter SET n = n + 1, bytes = bytes + NEW.size WHERE state = NEW.state;
END;
"#;

fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(30))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "cache_size", -16_000i64)?; // 16 MB
    Ok(())
}

/// 清单库句柄（可克隆，线程安全）。
#[derive(Clone)]
pub struct Manifest {
    path: Arc<PathBuf>,
    writer: Arc<Mutex<Connection>>,
    reader: Arc<Mutex<Connection>>,
    /// 大文件池领取用的 (state, size) 索引是否已建。旧清单在第一次领取时补建
    /// （几千万条约需几十秒），不放在打开时，免得拖慢软件启动。
    claim_index: Arc<std::sync::atomic::AtomicBool>,
}

impl Manifest {
    /// 新建清单库。
    pub fn create(path: &Path, meta: &TaskMeta) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let m = Self::open_inner(path)?;
        {
            let c = m.writer.lock();
            c.execute(
                "INSERT OR REPLACE INTO task(id, json) VALUES (?1, ?2)",
                params![meta.id, serde_json::to_string(meta).unwrap()],
            )?;
        }
        Ok(m)
    }

    /// 打开已有清单库，并把崩溃时残留的 running 条目放回 pending。
    pub fn open(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Err(ManifestError::Invalid(format!(
                "清单不存在: {}",
                path.display()
            )));
        }
        let m = Self::open_inner(path)?;
        m.recover_running()?;
        Ok(m)
    }

    fn open_inner(path: &Path) -> Result<Self> {
        let w = Connection::open(path)?;
        configure(&w)?;
        let version: Option<String> = w
            .query_row("SELECT v FROM meta WHERE k='schema_version'", [], |r| {
                r.get(0)
            })
            .optional()
            .unwrap_or(None);
        if let Some(v) = version.as_deref().and_then(|v| v.parse::<i64>().ok()) {
            if v > SCHEMA_VERSION {
                return Err(ManifestError::TooNew(v));
            }
        }
        w.execute_batch(SCHEMA)?;
        w.execute(
            "INSERT OR REPLACE INTO meta(k, v) VALUES ('schema_version', ?1)",
            params![SCHEMA_VERSION.to_string()],
        )?;
        let r = Connection::open(path)?;
        configure(&r)?;
        Ok(Self {
            path: Arc::new(path.to_path_buf()),
            writer: Arc::new(Mutex::new(w)),
            reader: Arc::new(Mutex::new(r)),
            claim_index: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    // ---------------- 任务元信息 ----------------

    pub fn meta(&self) -> Result<TaskMeta> {
        let c = self.reader.lock();
        let json: String = c.query_row("SELECT json FROM task LIMIT 1", [], |r| r.get(0))?;
        serde_json::from_str(&json).map_err(|e| ManifestError::Invalid(e.to_string()))
    }

    pub fn update_meta(&self, f: impl FnOnce(&mut TaskMeta)) -> Result<TaskMeta> {
        let c = self.writer.lock();
        let json: String = c.query_row("SELECT json FROM task LIMIT 1", [], |r| r.get(0))?;
        let mut meta: TaskMeta =
            serde_json::from_str(&json).map_err(|e| ManifestError::Invalid(e.to_string()))?;
        f(&mut meta);
        meta.updated_at = now_ms();
        c.execute(
            "UPDATE task SET json = ?1 WHERE id = ?2",
            params![serde_json::to_string(&meta).unwrap(), meta.id],
        )?;
        Ok(meta)
    }

    // ---------------- 列举进度 ----------------

    /// 开始新一代列举：代次 +1，重置前缀游标。返回新代次。
    pub fn begin_generation(&self, roots: &[String]) -> Result<i64> {
        let meta = self.update_meta(|m| {
            m.list_generation += 1;
            m.list_done = false;
        })?;
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM list_cursor", [])?;
        for p in roots {
            tx.execute(
                "INSERT OR REPLACE INTO list_cursor(prefix, marker, done, generation) VALUES (?1, NULL, 0, ?2)",
                params![p, meta.list_generation],
            )?;
        }
        tx.commit()?;
        Ok(meta.list_generation)
    }

    /// 未完成的前缀游标。
    pub fn open_cursors(&self) -> Result<Vec<(String, Option<String>)>> {
        let c = self.reader.lock();
        let mut st =
            c.prepare("SELECT prefix, marker FROM list_cursor WHERE done = 0 ORDER BY prefix")?;
        let rows = st
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// 一页列举结果入库：对象 upsert、子前缀登记、本前缀游标前移。原子提交。
    pub fn apply_list_page(
        &self,
        generation: i64,
        prefix: &str,
        objects: &[RemoteObject],
        sub_prefixes: &[String],
        next_marker: Option<&str>,
        compare_mtime: bool,
    ) -> Result<()> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        upsert_objects(&tx, generation, objects, compare_mtime)?;
        for sp in sub_prefixes {
            tx.execute(
                "INSERT OR IGNORE INTO list_cursor(prefix, marker, done, generation) VALUES (?1, NULL, 0, ?2)",
                params![sp, generation],
            )?;
        }
        tx.execute(
            "UPDATE list_cursor SET marker = ?2, done = ?3 WHERE prefix = ?1",
            params![prefix, next_marker, next_marker.is_none() as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 与 `apply_list_page` 相同，但把本游标拆成若干新游标（各带起始 marker），本游标标记完成。原子提交。
    pub fn apply_list_page_split(
        &self,
        generation: i64,
        cursor: &str,
        objects: &[RemoteObject],
        sub_prefixes: &[String],
        new_cursors: &[(String, String)],
    ) -> Result<()> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        upsert_objects(&tx, generation, objects, false)?;
        for sp in sub_prefixes {
            tx.execute(
                "INSERT OR IGNORE INTO list_cursor(prefix, marker, done, generation) VALUES (?1, NULL, 0, ?2)",
                params![sp, generation],
            )?;
        }
        for (id, marker) in new_cursors {
            tx.execute(
                "INSERT OR IGNORE INTO list_cursor(prefix, marker, done, generation) VALUES (?1, ?2, 0, ?3)",
                params![id, marker, generation],
            )?;
        }
        tx.execute(
            "UPDATE list_cursor SET marker = NULL, done = 1 WHERE prefix = ?1",
            params![cursor],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 直接写入对象（导入清单、上传遍历）。
    pub fn upsert(
        &self,
        generation: i64,
        objects: &[RemoteObject],
        compare_mtime: bool,
    ) -> Result<()> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        upsert_objects(&tx, generation, objects, compare_mtime)?;
        tx.commit()?;
        Ok(())
    }

    /// 上传任务：写入本地文件条目（附带本地绝对路径）。
    pub fn upsert_local(&self, generation: i64, entries: &[(RemoteObject, String)]) -> Result<()> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        let objs: Vec<RemoteObject> = entries.iter().map(|(o, _)| o.clone()).collect();
        upsert_objects_inner(&tx, generation, &objs, true, true)?;
        {
            let mut st = tx.prepare_cached("UPDATE item SET local_rel_path = ?2 WHERE key = ?1")?;
            for (o, p) in entries {
                st.execute(params![o.key, p])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 列举完成：把本代没见到的条目标记为远端已删除，返回数量。
    pub fn finish_generation(&self, generation: i64) -> Result<u64> {
        let n = {
            let c = self.writer.lock();
            c.execute(
                "UPDATE item SET state = ?1, updated_at = ?2 WHERE seen_gen < ?3 AND state != ?1",
                params![ItemState::RemoteDeleted.as_i64(), now_ms(), generation],
            )? as u64
        };
        self.update_meta(|m| {
            m.list_done = true;
            m.last_listed_at = now_ms();
        })?;
        Ok(n)
    }

    // ---------------- 调度 ----------------

    /// 领取一批 pending 条目并置为 running。`min_size`/`max_size` 用于区分大小文件池。
    pub fn claim(&self, limit: usize, min_size: u64, max_size: u64) -> Result<Vec<Item>> {
        let mut c = self.writer.lock();
        if !self.claim_index.load(std::sync::atomic::Ordering::Relaxed) {
            c.execute_batch("CREATE INDEX IF NOT EXISTS item_state_size ON item(state, size);")?;
            self.claim_index
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let tx = c.transaction()?;
        let items = {
            let mut st = tx.prepare_cached(
                // 两个池各用合适的索引：小文件池按 id 顺序取（item_state_id），
                // 大文件池按大小范围取（item_state_size）。大文件很少时，若也走 (state, id)
                // 就要把几千万个待下载条目扫一遍才凑够一批，而且全程占着写连接，拖住整个任务。
                if min_size > 0 {
                    "SELECT id, key, size, etag, mtime, storage_class, state, attempts, error_code, error_message,
                            local_rel_path, bytes_done, updated_at
                     FROM item INDEXED BY item_state_size
                     WHERE state = 0 AND size >= ?1 AND size < ?2 ORDER BY id LIMIT ?3"
                } else {
                    "SELECT id, key, size, etag, mtime, storage_class, state, attempts, error_code, error_message,
                            local_rel_path, bytes_done, updated_at
                     FROM item INDEXED BY item_state_id
                     WHERE state = 0 AND size >= ?1 AND size < ?2 ORDER BY id LIMIT ?3"
                },
            )?;
            let rows = st
                .query_map(
                    params![min_size as i64, clamp_i64(max_size), limit as i64],
                    row_to_item,
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        {
            let mut up =
                tx.prepare_cached("UPDATE item SET state = 1, updated_at = ?2 WHERE id = ?1")?;
            let now = now_ms();
            for it in &items {
                up.execute(params![it.id, now])?;
            }
        }
        tx.commit()?;
        Ok(items
            .into_iter()
            .map(|mut i| {
                i.state = ItemState::Running;
                i
            })
            .collect())
    }

    /// 批量写入结果（一个事务）。
    pub fn record(&self, outcomes: &[Outcome], max_attempts: u32) -> Result<()> {
        if outcomes.is_empty() {
            return Ok(());
        }
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        let now = now_ms();
        for o in outcomes {
            match o {
                Outcome::Done {
                    id,
                    bytes,
                    local_rel_path,
                } => {
                    tx.prepare_cached(
                        "UPDATE item SET state = 2, bytes_done = ?2, error_code = NULL, error_message = NULL,
                         local_rel_path = COALESCE(?3, local_rel_path), updated_at = ?4 WHERE id = ?1",
                    )?
                    .execute(params![id, *bytes as i64, local_rel_path, now])?;
                    tx.prepare_cached("DELETE FROM part WHERE item_id = ?1")?
                        .execute(params![id])?;
                    tx.prepare_cached("DELETE FROM upload_session WHERE item_id = ?1")?
                        .execute(params![id])?;
                }
                Outcome::Skipped { id, reason } => {
                    tx.prepare_cached(
                        "UPDATE item SET state = 4, error_code = ?2, error_message = NULL, updated_at = ?3 WHERE id = ?1",
                    )?
                    .execute(params![id, reason, now])?;
                }
                Outcome::Failed {
                    id,
                    code,
                    message,
                    retry,
                } => {
                    // 可重试且未超过次数：回到 pending；否则 failed
                    tx.prepare_cached(
                        "UPDATE item SET attempts = attempts + 1, error_code = ?2, error_message = ?3,
                         state = CASE WHEN ?4 AND attempts + 1 < ?5 THEN 0 ELSE 3 END, updated_at = ?6
                         WHERE id = ?1",
                    )?
                    .execute(params![id, code, message, *retry, max_attempts as i64, now])?;
                }
                Outcome::NeedRestore { id } => {
                    tx.prepare_cached(
                        "UPDATE item SET state = 6, error_code = 'need_restore', updated_at = ?2 WHERE id = ?1",
                    )?
                    .execute(params![id, now])?;
                }
                Outcome::Requeue { id } => {
                    tx.prepare_cached(
                        "UPDATE item SET state = 0, updated_at = ?2 WHERE id = ?1 AND state = 1",
                    )?
                    .execute(params![id, now])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 崩溃/暂停恢复：running → pending。
    pub fn recover_running(&self) -> Result<u64> {
        let c = self.writer.lock();
        Ok(c.execute("UPDATE item SET state = 0 WHERE state = 1", [])? as u64)
    }

    /// 失败（及可选需解冻）条目重新排队。
    pub fn retry_failed(&self, include_need_restore: bool) -> Result<u64> {
        let c = self.writer.lock();
        let sql = if include_need_restore {
            "UPDATE item SET state = 0, attempts = 0 WHERE state IN (3, 6)"
        } else {
            "UPDATE item SET state = 0, attempts = 0 WHERE state = 3"
        };
        Ok(c.execute(sql, [])? as u64)
    }

    pub fn retry_items(&self, ids: &[i64]) -> Result<u64> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        let mut n = 0;
        for id in ids {
            n += tx.execute(
                "UPDATE item SET state = 0, attempts = 0 WHERE id = ?1 AND state IN (3, 4, 6)",
                params![id],
            )?;
        }
        tx.commit()?;
        Ok(n as u64)
    }

    /// 本地文件缺失或损坏时由校验流程调用：done/skipped → pending。
    pub fn requeue_ids(&self, ids: &[i64]) -> Result<u64> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        let mut n = 0;
        for id in ids {
            n += tx.execute(
                "UPDATE item SET state = 0, attempts = 0, bytes_done = 0 WHERE id = ?1 AND state IN (2, 4)",
                params![id],
            )?;
            tx.execute("DELETE FROM part WHERE item_id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(n as u64)
    }

    /// 删除条目（远端删除同步到本地后）。
    pub fn delete_items(&self, ids: &[i64]) -> Result<u64> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        let mut n = 0;
        for id in ids {
            n += tx.execute("DELETE FROM item WHERE id = ?1", params![id])?;
            tx.execute("DELETE FROM part WHERE item_id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(n as u64)
    }

    // ---------------- 分片 ----------------

    pub fn done_parts(&self, item_id: i64) -> Result<Vec<(u32, Option<String>)>> {
        let c = self.reader.lock();
        let mut st =
            c.prepare_cached("SELECT idx, etag FROM part WHERE item_id = ?1 ORDER BY idx")?;
        let rows = st
            .query_map(params![item_id], |r| {
                Ok((r.get::<_, i64>(0)? as u32, r.get(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn mark_part(
        &self,
        item_id: i64,
        idx: u32,
        etag: Option<&str>,
        bytes_done: u64,
    ) -> Result<()> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        tx.prepare_cached("INSERT OR REPLACE INTO part(item_id, idx, etag) VALUES (?1, ?2, ?3)")?
            .execute(params![item_id, idx as i64, etag])?;
        tx.prepare_cached("UPDATE item SET bytes_done = ?2 WHERE id = ?1")?
            .execute(params![item_id, bytes_done as i64])?;
        tx.commit()?;
        Ok(())
    }

    pub fn clear_parts(&self, item_id: i64) -> Result<()> {
        let c = self.writer.lock();
        c.execute("DELETE FROM part WHERE item_id = ?1", params![item_id])?;
        c.execute(
            "DELETE FROM upload_session WHERE item_id = ?1",
            params![item_id],
        )?;
        Ok(())
    }

    pub fn upload_session(&self, item_id: i64) -> Result<Option<(String, u64)>> {
        let c = self.reader.lock();
        Ok(c.query_row(
            "SELECT upload_id, part_size FROM upload_session WHERE item_id = ?1",
            params![item_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)),
        )
        .optional()?)
    }

    pub fn save_upload_session(&self, item_id: i64, upload_id: &str, part_size: u64) -> Result<()> {
        let c = self.writer.lock();
        c.execute(
            "INSERT OR REPLACE INTO upload_session(item_id, upload_id, part_size) VALUES (?1, ?2, ?3)",
            params![item_id, upload_id, part_size as i64],
        )?;
        Ok(())
    }

    // ---------------- 查询 ----------------

    pub fn counts(&self) -> Result<StateCounts> {
        let c = self.reader.lock();
        let mut st = c.prepare_cached("SELECT state, n, bytes FROM counter")?;
        let mut out = StateCounts::default();
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (s, n, b) = row?;
            if let Some(state) = ItemState::from_i64(s) {
                out.add(state, n.max(0) as u64);
                out.bytes_total += b.max(0) as u64;
                if matches!(state, ItemState::Done | ItemState::Skipped) {
                    out.bytes_done += b.max(0) as u64;
                }
            }
        }
        Ok(out)
    }

    pub fn page(&self, q: &PageQuery) -> Result<Page> {
        let c = self.reader.lock();
        let limit = q.limit.clamp(1, 1000) as i64;
        let mut where_ = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(s) = q.state {
            where_.push("state = ?".to_string());
            args.push(s.as_i64().into());
        }
        if let Some(s) = q.search.as_ref().filter(|s| !s.is_empty()) {
            where_.push("instr(key, ?) > 0".to_string());
            args.push(s.clone().into());
        }
        let w = if where_.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_.join(" AND "))
        };
        let total: i64 = if q.search.as_ref().is_some_and(|s| !s.is_empty()) {
            c.query_row(
                &format!("SELECT COUNT(*) FROM item {w}"),
                rusqlite::params_from_iter(args.iter()),
                |r| r.get(0),
            )?
        } else if let Some(s) = q.state {
            c.query_row(
                "SELECT n FROM counter WHERE state = ?1",
                params![s.as_i64()],
                |r| r.get(0),
            )?
        } else {
            c.query_row("SELECT SUM(n) FROM counter", [], |r| {
                r.get::<_, Option<i64>>(0)
            })?
            .unwrap_or(0)
        };
        let sql = format!(
            "SELECT id, key, size, etag, mtime, storage_class, state, attempts, error_code, error_message,
                    local_rel_path, bytes_done, updated_at FROM item {w} ORDER BY id LIMIT {limit} OFFSET {}",
            q.offset as i64
        );
        let mut st = c.prepare(&sql)?;
        let items = st
            .query_map(rusqlite::params_from_iter(args.iter()), row_to_item)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Page {
            items,
            total: total.max(0) as u64,
        })
    }

    /// 失败原因聚合。
    pub fn error_groups(&self) -> Result<Vec<ErrorGroup>> {
        let c = self.reader.lock();
        let mut st = c.prepare(
            "SELECT COALESCE(error_code, 'unknown'), COUNT(*), MAX(COALESCE(error_message, ''))
             FROM item WHERE state IN (3, 6) GROUP BY 1 ORDER BY 2 DESC",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(ErrorGroup {
                    code: r.get(0)?,
                    count: r.get::<_, i64>(1)? as u64,
                    sample: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// 按状态流式遍历（导出、校验、删除同步）。回调返回 false 停止。
    pub fn for_each(
        &self,
        state: Option<ItemState>,
        mut f: impl FnMut(&Item) -> bool,
    ) -> Result<()> {
        let mut after = 0i64;
        loop {
            let batch: Vec<Item> = {
                let c = self.reader.lock();
                let (sql, p): (&str, Vec<i64>) = match state {
                    Some(s) => (
                        "SELECT id, key, size, etag, mtime, storage_class, state, attempts, error_code, error_message,
                                local_rel_path, bytes_done, updated_at FROM item WHERE state = ?1 AND id > ?2 ORDER BY id LIMIT 2000",
                        vec![s.as_i64(), after],
                    ),
                    None => (
                        "SELECT id, key, size, etag, mtime, storage_class, state, attempts, error_code, error_message,
                                local_rel_path, bytes_done, updated_at FROM item WHERE id > ?1 ORDER BY id LIMIT 2000",
                        vec![after],
                    ),
                };
                let mut st = c.prepare_cached(sql)?;
                let rows = st
                    .query_map(rusqlite::params_from_iter(p.iter()), row_to_item)?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            if batch.is_empty() {
                return Ok(());
            }
            for it in &batch {
                if !f(it) {
                    return Ok(());
                }
            }
            after = batch.last().map(|i| i.id).unwrap_or(after);
        }
    }

    // ---------------- 导入导出 ----------------

    /// 导出 CSV：key,size,etag,state,local_path,error。
    pub fn export_csv(&self, out: &Path, state: Option<ItemState>) -> Result<u64> {
        let mut w = csv::Writer::from_path(out)?;
        w.write_record([
            "key",
            "size",
            "etag",
            "mtime_ms",
            "state",
            "local_path",
            "error",
        ])?;
        let mut n = 0u64;
        let mut err: Option<csv::Error> = None;
        self.for_each(state, |it| {
            let r = w.write_record([
                it.key.as_str(),
                &it.size.to_string(),
                it.etag.as_str(),
                &it.mtime_ms.to_string(),
                it.state.as_str(),
                it.local_rel_path.as_deref().unwrap_or(""),
                it.error_message.as_deref().unwrap_or(""),
            ]);
            match r {
                Ok(()) => {
                    n += 1;
                    true
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            }
        })?;
        if let Some(e) = err {
            return Err(e.into());
        }
        w.flush()?;
        Ok(n)
    }

    /// 读取 key 列表文件：每行一个 key，或 CSV（首列 key，可带 size/etag 列）。
    pub fn read_key_list(path: &Path) -> Result<Vec<RemoteObject>> {
        let text = std::fs::read_to_string(path)?;
        let mut out = Vec::new();
        let mut lines = text.lines().peekable();
        let is_csv_header = lines
            .peek()
            .map(|l| l.trim_start_matches('\u{feff}').starts_with("key,"))
            .unwrap_or(false);
        if is_csv_header {
            let mut rdr = csv::Reader::from_reader(text.trim_start_matches('\u{feff}').as_bytes());
            let headers = rdr.headers()?.clone();
            let col = |name: &str| headers.iter().position(|h| h == name);
            let (ki, si, ei) = (col("key").unwrap_or(0), col("size"), col("etag"));
            for rec in rdr.records() {
                let rec = rec?;
                let key = rec.get(ki).unwrap_or("").to_string();
                if key.is_empty() {
                    continue;
                }
                out.push(RemoteObject {
                    key,
                    size: si
                        .and_then(|i| rec.get(i))
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0),
                    etag: ei.and_then(|i| rec.get(i)).unwrap_or("").to_string(),
                    mtime_ms: 0,
                    mime: None,
                    storage_class: 0,
                });
            }
        } else {
            for l in lines {
                let k = l.trim().trim_start_matches('\u{feff}');
                if k.is_empty() || k.starts_with('#') {
                    continue;
                }
                out.push(RemoteObject {
                    key: k.to_string(),
                    size: 0,
                    etag: String::new(),
                    mtime_ms: 0,
                    mime: None,
                    storage_class: 0,
                });
            }
        }
        Ok(out)
    }

    /// 定期 checkpoint，避免 WAL 无限增长。
    pub fn checkpoint(&self) -> Result<()> {
        let c = self.writer.lock();
        c.pragma_update(None, "wal_checkpoint", "PASSIVE")?;
        Ok(())
    }
}

fn clamp_i64(v: u64) -> i64 {
    v.min(i64::MAX as u64) as i64
}

fn upsert_objects(
    tx: &Transaction<'_>,
    generation: i64,
    objects: &[RemoteObject],
    compare_mtime: bool,
) -> Result<()> {
    upsert_objects_inner(tx, generation, objects, compare_mtime, false)
}

fn upsert_objects_inner(
    tx: &Transaction<'_>,
    generation: i64,
    objects: &[RemoteObject],
    compare_mtime: bool,
    keep_dir_markers: bool,
) -> Result<()> {
    // changed: 大小变化，或双方都有 etag 且不同，或（上传任务）mtime 变化
    let sql = if compare_mtime {
        "INSERT INTO item(key, size, etag, mtime, storage_class, state, seen_gen, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7)
         ON CONFLICT(key) DO UPDATE SET
            state = CASE WHEN item.size != excluded.size OR item.mtime != excluded.mtime THEN 0
                         WHEN item.state = 5 THEN 0 ELSE item.state END,
            attempts = CASE WHEN item.size != excluded.size OR item.mtime != excluded.mtime THEN 0 ELSE item.attempts END,
            bytes_done = CASE WHEN item.size != excluded.size OR item.mtime != excluded.mtime THEN 0 ELSE item.bytes_done END,
            size = excluded.size, mtime = excluded.mtime, storage_class = excluded.storage_class,
            seen_gen = excluded.seen_gen, updated_at = excluded.updated_at"
    } else {
        "INSERT INTO item(key, size, etag, mtime, storage_class, state, seen_gen, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7)
         ON CONFLICT(key) DO UPDATE SET
            state = CASE WHEN item.size != excluded.size OR (item.etag != '' AND excluded.etag != '' AND item.etag != excluded.etag) THEN 0
                         WHEN item.state = 5 THEN 0 ELSE item.state END,
            attempts = CASE WHEN item.size != excluded.size OR (item.etag != '' AND excluded.etag != '' AND item.etag != excluded.etag) THEN 0 ELSE item.attempts END,
            bytes_done = CASE WHEN item.size != excluded.size OR (item.etag != '' AND excluded.etag != '' AND item.etag != excluded.etag) THEN 0 ELSE item.bytes_done END,
            size = excluded.size, etag = CASE WHEN excluded.etag != '' THEN excluded.etag ELSE item.etag END,
            mtime = excluded.mtime, storage_class = excluded.storage_class,
            seen_gen = excluded.seen_gen, updated_at = excluded.updated_at"
    };
    let mut st = tx.prepare_cached(sql)?;
    let now = now_ms();
    for o in objects {
        if o.key.ends_with('/') && !keep_dir_markers {
            continue; // 下载时忽略目录占位对象
        }
        st.execute(params![
            o.key,
            o.size as i64,
            o.etag,
            o.mtime_ms,
            o.storage_class as i64,
            generation,
            now
        ])?;
    }
    // 内容变化的条目 bytes_done 归零；引擎领取到 bytes_done = 0 的条目时会清空旧分片记录。
    Ok(())
}

fn row_to_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        key: r.get(1)?,
        size: r.get::<_, i64>(2)? as u64,
        etag: r.get(3)?,
        mtime_ms: r.get(4)?,
        storage_class: r.get::<_, i64>(5)? as u8,
        state: ItemState::from_i64(r.get(6)?).unwrap_or(ItemState::Pending),
        attempts: r.get::<_, i64>(7)? as u32,
        error_code: r.get(8)?,
        error_message: r.get(9)?,
        local_rel_path: r.get(10)?,
        bytes_done: r.get::<_, i64>(11)? as u64,
        updated_at: r.get(12)?,
    })
}

#[cfg(test)]
mod tests;
