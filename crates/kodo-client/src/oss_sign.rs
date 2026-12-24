//! 阿里云 OSS V4 签名（OSS4-HMAC-SHA256）。
//!
//! 与 AWS V4 的区别：规范路径总是 `/bucket/key`（与使用的域名无关，自定义域名也一样）；
//! 只有 `x-oss-*`、`content-type`、`content-md5` 参与签名；没有值的参数不带等号。

use time::OffsetDateTime;

use crate::sigv4::{encode, encode_path, fmt_dates, hmac, sha256_hex};

const ALGORITHM: &str = "OSS4-HMAC-SHA256";
const PAYLOAD: &str = "UNSIGNED-PAYLOAD";

pub struct OssV4<'a> {
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub region: &'a str,
}

/// `k=v`，空值只写 `k`；用于请求地址与规范查询串。
pub fn query_string(query: &[(String, String)]) -> String {
    let mut q: Vec<(String, String)> = query.iter().map(|(k, v)| (encode(k), encode(v))).collect();
    q.sort();
    q.into_iter()
        .map(|(k, v)| if v.is_empty() { k } else { format!("{k}={v}") })
        .collect::<Vec<_>>()
        .join("&")
}

fn canonical_uri(bucket: &str, key: &str) -> String {
    if bucket.is_empty() {
        "/".into()
    } else {
        encode_path(&format!("/{bucket}/{key}"))
    }
}

impl OssV4<'_> {
    fn scope(&self, date: &str) -> String {
        format!("{date}/{}/oss/aliyun_v4_request", self.region)
    }

    fn signature(&self, date: &str, datetime: &str, canonical: &str) -> String {
        let sts = format!(
            "{ALGORITHM}\n{datetime}\n{}\n{}",
            self.scope(date),
            sha256_hex(canonical.as_bytes())
        );
        let k = hmac(
            format!("aliyun_v4{}", self.secret_key).as_bytes(),
            date.as_bytes(),
        );
        let k = hmac(&k, self.region.as_bytes());
        let k = hmac(&k, b"oss");
        let k = hmac(&k, b"aliyun_v4_request");
        hex::encode(hmac(&k, sts.as_bytes()))
    }

    /// 头部签名，返回需要附加到请求上的头（含 Authorization）。
    pub fn sign(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        now: OffsetDateTime,
    ) -> Vec<(String, String)> {
        let (date, datetime) = fmt_dates(now);
        let mut out = vec![
            ("x-oss-content-sha256".to_string(), PAYLOAD.to_string()),
            ("x-oss-date".to_string(), datetime.clone()),
        ];
        let mut signed: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string()))
            .filter(|(k, _)| k.starts_with("x-oss-") || k == "content-type" || k == "content-md5")
            .chain(out.iter().cloned())
            .collect();
        signed.sort();
        let ch: String = signed.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let canonical = format!(
            "{method}\n{}\n{}\n{ch}\n\n{PAYLOAD}",
            canonical_uri(bucket, key),
            query_string(query)
        );
        let sig = self.signature(&date, &datetime, &canonical);
        out.push((
            "authorization".into(),
            format!(
                "{ALGORITHM} Credential={}/{},Signature={sig}",
                self.access_key,
                self.scope(&date)
            ),
        ));
        out
    }

    /// 预签名下载地址。`base` 是不带参数的完整地址（已编码），可以是空间域名或绑定的自定义域名。
    pub fn presign_get(
        &self,
        base: &str,
        bucket: &str,
        key: &str,
        expires: u64,
        now: OffsetDateTime,
    ) -> String {
        let (date, datetime) = fmt_dates(now);
        let query = [
            ("x-oss-signature-version", ALGORITHM.to_string()),
            ("x-oss-date", datetime.clone()),
            ("x-oss-expires", expires.to_string()),
            (
                "x-oss-credential",
                format!("{}/{}", self.access_key, self.scope(&date)),
            ),
        ]
        .map(|(k, v)| (k.to_string(), v));
        let qs = query_string(&query);
        let canonical = format!("GET\n{}\n{qs}\n\n\n{PAYLOAD}", canonical_uri(bucket, key));
        let sig = self.signature(&date, &datetime, &canonical);
        format!("{base}?{qs}&x-oss-signature={sig}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(k: &str, v: &str) -> (String, String) {
        (k.into(), v.into())
    }

    /// 期望值由官方 alibabacloud-oss-v2 Python SDK 生成。
    #[test]
    fn matches_official_sdk() {
        let s = OssV4 {
            access_key: "AKID",
            secret_key: "SECRET",
            region: "cn-hangzhou",
        };
        let now = time::macros::datetime!(2026-12-24 03:04:05 UTC);
        let key = "目录/a b+c&d.txt";
        let auth = |h: Vec<(String, String)>| h.last().unwrap().1.clone();
        assert_eq!(
            auth(s.sign("POST", "bkt", key, &[p("uploads", "")],
                &[p("content-type", "text/plain"), p("x-oss-storage-class", "IA")], now)),
            "OSS4-HMAC-SHA256 Credential=AKID/20261224/cn-hangzhou/oss/aliyun_v4_request,Signature=a7f0af46b668d27b1d1dd8df0c053d5021676e5a41549fba19d3d6c925201957"
        );
        assert_eq!(
            auth(s.sign("GET", "bkt", "", &[p("list-type", "2"), p("prefix", "a/中"),
                p("delimiter", "/"), p("max-keys", "10")], &[], now)),
            "OSS4-HMAC-SHA256 Credential=AKID/20261224/cn-hangzhou/oss/aliyun_v4_request,Signature=41b6f8ee3ef80f1c2627df4d0af77d70ca8a4637fc620ced8387a0c08fe719da"
        );
        // 自定义域名：路径里没有空间名，但签名仍按 /bucket/key 计算
        let url = s.presign_get(
            &format!("https://img.example.com{}", encode_path(&format!("/{key}"))),
            "bkt",
            key,
            3600,
            now,
        );
        assert!(url.starts_with("https://img.example.com/%E7%9B%AE%E5%BD%95/a%20b%2Bc%26d.txt?"));
        assert!(url.ends_with(
            "x-oss-signature=be3067afe626adc7ec4f58ae9da797058533ea36c2d08186fd69f70551848a53"
        ));
    }
}
