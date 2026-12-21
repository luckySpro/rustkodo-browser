//! 七牛 rsf 列举游标（marker）。
//!
//! 公有云返回的 marker 是 `{"c":0,"k":"<上一页最后一个 key>"}` 的 URL 安全 Base64，
//! 服务端从 `k` 之后（不含）继续列举。据此可以从任意位置开始列举，
//! 把一个超大平铺目录切成多段并行列举。格式不是公开约定，所以只在解码成功、
//! 格式完全吻合时才使用，否则退回顺序列举。

use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Marker {
    c: i64,
    k: String,
}

/// 解出 marker 指向的 key；格式不符返回 None。
pub fn marker_key(marker: &str) -> Option<String> {
    let raw = URL_SAFE
        .decode(marker)
        .or_else(|_| URL_SAFE_NO_PAD.decode(marker.trim_end_matches('=')))
        .ok()?;
    let m: Marker = serde_json::from_slice(&raw).ok()?;
    (m.c == 0).then_some(m.k)
}

/// 构造从 `key` 之后（不含 `key`）开始列举的 marker。
pub fn marker_after(key: &str) -> String {
    URL_SAFE.encode(
        serde_json::to_vec(&Marker {
            c: 0,
            k: key.to_string(),
        })
        .unwrap(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_real_marker() {
        let m = "eyJjIjowLCJrIjoic2Nob29sZmVlZGluZy8zZDlkZmQyZi1iYmI5LTQzYjUtYjAwNC01OWNiMGRmMjA2NjhfU291cmNlLmpwZyJ9";
        assert_eq!(
            marker_key(m).as_deref(),
            Some("schoolfeeding/3d9dfd2f-bbb9-43b5-b004-59cb0df20668_Source.jpg")
        );
        assert_eq!(
            marker_key(&marker_after("a/中文 b")).as_deref(),
            Some("a/中文 b")
        );
        assert_eq!(marker_key("not-a-marker"), None);
    }
}
