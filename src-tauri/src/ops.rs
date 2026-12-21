//! 批量文件操作（删除/移动/复制/改存储类型/解冻），目录会先展开为全部对象，按 1000 条一批执行并回传进度。

use std::sync::Arc;

use kodo_client::{BatchOp, Client};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpKind {
    Delete,
    /// 移动到目标目录（`to_prefix` 以 `/` 结尾）或重命名单个对象（`to_key`）
    Move {
        to_prefix: Option<String>,
        to_key: Option<String>,
    },
    Copy {
        to_prefix: Option<String>,
        to_key: Option<String>,
    },
    /// 重命名单个文件或目录（目录会把其下全部对象移到新前缀）
    Rename {
        to: String,
    },
    ChangeType {
        storage_class: u8,
    },
    Restore {
        days: u32,
    },
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct OpProgress {
    pub job_id: String,
    pub total: u64,
    pub done: u64,
    pub failed: u64,
    pub listing: bool,
    pub finished: bool,
    pub errors: Vec<(String, String)>,
}

fn target_key(
    key: &str,
    base: &str,
    to_prefix: &Option<String>,
    to_key: &Option<String>,
) -> String {
    if let Some(k) = to_key {
        return k.clone();
    }
    let rel = key.strip_prefix(base).unwrap_or(key);
    format!("{}{rel}", to_prefix.clone().unwrap_or_default())
}

pub async fn run(
    app: AppHandle,
    client: Client,
    bucket: String,
    keys: Vec<String>,
    op: OpKind,
    job_id: String,
) {
    let mut prog = OpProgress {
        job_id: job_id.clone(),
        listing: true,
        ..Default::default()
    };
    let emit = |p: &OpProgress| {
        let _ = app.emit("op-progress", p.clone());
    };
    emit(&prog);
    // 展开目录
    let mut items: Vec<(String, String)> = Vec::new(); // (key, base)
    for k in &keys {
        // 重命名目录时以目录自身为基准，子对象整体平移到新前缀
        let base = if matches!(op, OpKind::Rename { .. }) && k.ends_with('/') {
            k.clone()
        } else {
            kodo_core::path::download_base_prefix(k)
        };
        if k.ends_with('/') {
            let mut marker: Option<String> = None;
            loop {
                match client
                    .list(&bucket, k, false, marker.as_deref(), 1000)
                    .await
                {
                    Ok(page) => {
                        for o in page.objects {
                            items.push((o.key, base.clone()));
                        }
                        prog.total = items.len() as u64;
                        emit(&prog);
                        match page.next_marker {
                            Some(m) => marker = Some(m),
                            None => break,
                        }
                    }
                    Err(e) => {
                        prog.errors.push((k.clone(), e.to_string()));
                        break;
                    }
                }
            }
            // 目录占位对象本身
            if !items.iter().any(|(x, _)| x == k) {
                if let Ok(_o) = client.stat(&bucket, k).await {
                    items.push((k.clone(), base.clone()));
                }
            }
        } else {
            items.push((k.clone(), base));
        }
    }
    prog.listing = false;
    prog.total = items.len() as u64;
    emit(&prog);
    let items = Arc::new(items);
    for chunk in items.chunks(1000) {
        let ops: Vec<BatchOp> = chunk
            .iter()
            .map(|(k, base)| match &op {
                OpKind::Delete => BatchOp::Delete { key: k.clone() },
                OpKind::Move { to_prefix, to_key } => BatchOp::Move {
                    from: k.clone(),
                    to: target_key(k, base, to_prefix, to_key),
                },
                OpKind::Copy { to_prefix, to_key } => BatchOp::Copy {
                    from: k.clone(),
                    to: target_key(k, base, to_prefix, to_key),
                },
                OpKind::Rename { to } => {
                    let dest = if base == k && k.ends_with('/') {
                        // 目录占位对象本身
                        to.clone()
                    } else if to.ends_with('/') {
                        target_key(k, base, &Some(to.clone()), &None)
                    } else {
                        to.clone()
                    };
                    BatchOp::Move {
                        from: k.clone(),
                        to: dest,
                    }
                }
                OpKind::ChangeType { storage_class } => BatchOp::ChangeType {
                    key: k.clone(),
                    storage_class: *storage_class,
                },
                OpKind::Restore { days } => BatchOp::Restore {
                    key: k.clone(),
                    days: *days,
                },
            })
            .collect();
        match client.batch(&bucket, &ops).await {
            Ok(results) => {
                for ((k, _), r) in chunk.iter().zip(results) {
                    match r {
                        Ok(()) => prog.done += 1,
                        Err(e) => {
                            prog.failed += 1;
                            if prog.errors.len() < 200 {
                                prog.errors.push((k.clone(), e.to_string()));
                            }
                        }
                    }
                }
            }
            Err(e) => {
                prog.failed += chunk.len() as u64;
                prog.errors.push(("batch".into(), e.to_string()));
            }
        }
        emit(&prog);
    }
    prog.finished = true;
    emit(&prog);
}
