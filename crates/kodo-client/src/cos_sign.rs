//! 腾讯云 COS 请求签名（q-sign-algorithm=sha1）。

use hmac::{Hmac, Mac};
use sha1::{Digest, Sha1};

use crate::sigv4::encode;

fn hmac_hex(key: &str, data: &str) -> String {
    let mut m = Hmac::<Sha1>::new_from_slice(key.as_bytes()).expect("hmac");
    m.update(data.as_bytes());
    hex::encode(m.finalize().into_bytes())
}

/// 规范化成 `k=v&…`（键转小写、编码、排序）和 `k;…` 列表。
fn canonical(pairs: &[(String, String)]) -> (String, String) {
    let mut p: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| (encode(k).to_ascii_lowercase(), encode(v)))
        .collect();
    p.sort();
    (
        p.iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&"),
        p.into_iter().map(|(k, _)| k).collect::<Vec<_>>().join(";"),
    )
}

pub struct Cos<'a> {
    pub secret_id: &'a str,
    pub secret_key: &'a str,
}

impl Cos<'_> {
    /// 签名字段。`path` 为未编码路径（以 `/` 开头），`headers` 是全部参与签名的头（应包含 host）。
    fn fields(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        start: i64,
        end: i64,
    ) -> [(&'static str, String); 7] {
        let (params, param_list) = canonical(query);
        let (hdrs, header_list) = canonical(headers);
        let http = format!(
            "{}\n{path}\n{params}\n{hdrs}\n",
            method.to_ascii_lowercase()
        );
        let time = format!("{start};{end}");
        let sts = format!(
            "sha1\n{time}\n{}\n",
            hex::encode(Sha1::digest(http.as_bytes()))
        );
        let sig = hmac_hex(&hmac_hex(self.secret_key, &time), &sts);
        [
            ("q-sign-algorithm", "sha1".into()),
            ("q-ak", self.secret_id.to_string()),
            ("q-sign-time", time.clone()),
            ("q-key-time", time),
            ("q-header-list", header_list),
            ("q-url-param-list", param_list),
            ("q-signature", sig),
        ]
    }

    pub fn authorization(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        start: i64,
        end: i64,
    ) -> String {
        self.fields(method, path, query, headers, start, end)
            .map(|(k, v)| format!("{k}={v}"))
            .join("&")
    }

    /// 预签名地址的查询串（下载，只签 host）。
    pub fn presign_query(&self, path: &str, host: &str, start: i64, end: i64) -> String {
        self.fields(
            "get",
            path,
            &[],
            &[("host".into(), host.into())],
            start,
            end,
        )
        .map(|(k, v)| format!("{k}={}", encode(&v)))
        .join("&")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 期望值由官方 cos-python-sdk-v5 生成。
    #[test]
    fn matches_official_sdk() {
        let p = |k: &str, v: &str| (k.to_string(), v.to_string());
        let c = Cos {
            secret_id: "AKID",
            secret_key: "SECRET",
        };
        let host = "bkt-1250000000.cos.ap-beijing.myqcloud.com";
        let path = "/目录/a b+c&d.txt";
        let (a, b) = (1798081445, 1798085105);
        assert_eq!(
            c.authorization("POST", path, &[p("uploads", "")],
                &[p("content-type", "text/plain"), p("x-cos-storage-class", "STANDARD_IA"), p("host", host)], a, b),
            "q-sign-algorithm=sha1&q-ak=AKID&q-sign-time=1798081445;1798085105&q-key-time=1798081445;1798085105&q-header-list=content-type;host;x-cos-storage-class&q-url-param-list=uploads&q-signature=a07e35b7de38895f42ad218c169317a969e40c85"
        );
        assert_eq!(
            c.authorization("GET", "/", &[p("prefix", "a/中"), p("max-keys", "10"), p("delimiter", "/")],
                &[p("host", host)], a, b),
            "q-sign-algorithm=sha1&q-ak=AKID&q-sign-time=1798081445;1798085105&q-key-time=1798081445;1798085105&q-header-list=host&q-url-param-list=delimiter;max-keys;prefix&q-signature=6ebe763b9917a08362dd6446796494747c869546"
        );
        assert!(c
            .presign_query(path, host, a, b)
            .ends_with("q-signature=30019efdbfd117d9151847fdc1738883b33da0bf"));
    }
}
