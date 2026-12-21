//! 增量对比规则。

use crate::{ItemState, RemoteObject};

/// 清单中已有条目的关键字段。
#[derive(Debug, Clone)]
pub struct KnownItem {
    pub size: u64,
    pub etag: String,
    pub state: ItemState,
}

/// 新一轮列举看到一个对象后应如何处理清单条目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertAction {
    /// 新对象，插入为 pending。
    Insert,
    /// 内容变化，重置为 pending 并清空分片。
    Reset,
    /// 未变化，只刷新代次。
    Touch,
    /// 曾被标记远端删除，现在又出现：按内容决定 reset 或恢复 done。
    Revive { changed: bool },
}

pub fn decide(known: Option<&KnownItem>, obj: &RemoteObject) -> UpsertAction {
    match known {
        None => UpsertAction::Insert,
        Some(k) => {
            let changed = k.size != obj.size || (!k.etag.is_empty() && k.etag != obj.etag);
            if k.state == ItemState::RemoteDeleted {
                UpsertAction::Revive { changed }
            } else if changed {
                UpsertAction::Reset
            } else {
                UpsertAction::Touch
            }
        }
    }
}

/// 本地文件与远端是否一致（快速模式：只比大小）。
pub fn local_matches_fast(local_size: Option<u64>, remote_size: u64) -> bool {
    local_size == Some(remote_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(size: u64, etag: &str) -> RemoteObject {
        RemoteObject {
            key: "k".into(),
            size,
            etag: etag.into(),
            mtime_ms: 0,
            mime: None,
            storage_class: 0,
        }
    }

    #[test]
    fn decisions() {
        assert_eq!(decide(None, &obj(1, "a")), UpsertAction::Insert);
        let k = KnownItem {
            size: 1,
            etag: "a".into(),
            state: ItemState::Done,
        };
        assert_eq!(decide(Some(&k), &obj(1, "a")), UpsertAction::Touch);
        assert_eq!(decide(Some(&k), &obj(2, "a")), UpsertAction::Reset);
        assert_eq!(decide(Some(&k), &obj(1, "b")), UpsertAction::Reset);
        let d = KnownItem {
            state: ItemState::RemoteDeleted,
            ..k.clone()
        };
        assert_eq!(
            decide(Some(&d), &obj(1, "a")),
            UpsertAction::Revive { changed: false }
        );
        assert_eq!(
            decide(Some(&d), &obj(1, "x")),
            UpsertAction::Revive { changed: true }
        );
    }
}
