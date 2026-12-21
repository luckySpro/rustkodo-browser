//! 七牛鉴权：管理凭证 V2、上传凭证、私有下载链接。

use base64::{engine::general_purpose::URL_SAFE, Engine};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;

type HmacSha1 = Hmac<Sha1>;

#[derive(Clone, Serialize, Deserialize)]
pub struct Credentials {
    pub access_key: String,
    pub secret_key: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("access_key", &self.access_key)
            .field("secret_key", &"***")
            .finish()
    }
}

pub fn urlsafe_b64(data: &[u8]) -> String {
    URL_SAFE.encode(data)
}

/// `bucket:key` 的 URL 安全 Base64，rs 接口的 EncodedEntryURI。
pub fn encode_entry(bucket: &str, key: &str) -> String {
    urlsafe_b64(format!("{bucket}:{key}").as_bytes())
}

impl Credentials {
    pub fn new(ak: impl Into<String>, sk: impl Into<String>) -> Self {
        Self {
            access_key: ak.into(),
            secret_key: sk.into(),
        }
    }

    fn hmac(&self, data: &[u8]) -> String {
        let mut mac = HmacSha1::new_from_slice(self.secret_key.as_bytes()).expect("hmac key");
        mac.update(data);
        urlsafe_b64(&mac.finalize().into_bytes())
    }

    /// 管理凭证 V2：`Qiniu AK:sign`。
    pub fn sign_v2(
        &self,
        method: &str,
        url: &url::Url,
        content_type: Option<&str>,
        qiniu_headers: &[(&str, &str)],
        body: &[u8],
    ) -> String {
        let mut data = format!("{} {}", method, url.path());
        if let Some(q) = url.query() {
            data.push('?');
            data.push_str(q);
        }
        let host = match url.port() {
            Some(p) => format!("{}:{}", url.host_str().unwrap_or(""), p),
            None => url.host_str().unwrap_or("").to_string(),
        };
        data.push_str("\nHost: ");
        data.push_str(&host);
        data.push('\n');
        let ct = content_type.unwrap_or("");
        let include_body = ct == "application/json" || ct == "application/x-www-form-urlencoded";
        if include_body {
            data.push_str("Content-Type: ");
            data.push_str(ct);
            data.push('\n');
        }
        let mut hs: Vec<(String, &str)> = qiniu_headers
            .iter()
            .map(|(k, v)| (canonical_header(k), *v))
            .filter(|(k, _)| k.starts_with("X-Qiniu-") && k.len() > 8)
            .collect();
        hs.sort();
        for (k, v) in hs {
            data.push_str(&format!("{k}: {v}\n"));
        }
        data.push('\n');
        let mut bytes = data.into_bytes();
        if include_body {
            bytes.extend_from_slice(body);
        }
        format!("Qiniu {}:{}", self.access_key, self.hmac(&bytes))
    }

    /// 上传凭证。
    pub fn upload_token(&self, policy: &PutPolicy) -> String {
        let json = serde_json::to_vec(policy).expect("policy json");
        let encoded = urlsafe_b64(&json);
        let sign = self.hmac(encoded.as_bytes());
        format!("{}:{}:{}", self.access_key, sign, encoded)
    }

    /// 私有空间下载链接：`url?e=deadline&token=AK:sign`。
    pub fn sign_private_url(&self, base_url: &str, deadline_unix: i64) -> String {
        let sep = if base_url.contains('?') { '&' } else { '?' };
        let with_e = format!("{base_url}{sep}e={deadline_unix}");
        let sign = self.hmac(with_e.as_bytes());
        format!("{with_e}&token={}:{}", self.access_key, sign)
    }

    /// 校验私有下载链接（mock 服务使用）。
    pub fn verify_private_url(&self, url_without_token: &str, token: &str) -> bool {
        let expect = format!(
            "{}:{}",
            self.access_key,
            self.hmac(url_without_token.as_bytes())
        );
        expect == token
    }

    /// 校验上传凭证（mock 服务使用），返回策略。
    pub fn verify_upload_token(&self, token: &str) -> Option<PutPolicy> {
        let mut it = token.splitn(3, ':');
        let (ak, sign, encoded) = (it.next()?, it.next()?, it.next()?);
        if ak != self.access_key || self.hmac(encoded.as_bytes()) != sign {
            return None;
        }
        let raw = URL_SAFE.decode(encoded).ok()?;
        serde_json::from_slice(&raw).ok()
    }
}

fn canonical_header(k: &str) -> String {
    k.split('-')
        .map(|p| {
            let mut c = p.chars();
            match c.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + &c.as_str().to_ascii_lowercase(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PutPolicy {
    pub scope: String,
    pub deadline: i64,
    #[serde(rename = "fileType", skip_serializing_if = "Option::is_none")]
    pub file_type: Option<u8>,
    #[serde(rename = "insertOnly", skip_serializing_if = "Option::is_none")]
    pub insert_only: Option<u8>,
}

impl PutPolicy {
    pub fn for_key(bucket: &str, key: &str, valid_secs: i64) -> Self {
        Self {
            scope: format!("{bucket}:{key}"),
            deadline: now_unix() + valid_secs,
            file_type: None,
            insert_only: None,
        }
    }
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry() {
        assert_eq!(encode_entry("b", "k"), "Yjpr");
    }

    #[test]
    fn upload_token_roundtrip() {
        let c = Credentials::new("ak", "sk");
        let t = c.upload_token(&PutPolicy::for_key("b", "k", 60));
        let p = c.verify_upload_token(&t).unwrap();
        assert_eq!(p.scope, "b:k");
        assert!(Credentials::new("ak", "other")
            .verify_upload_token(&t)
            .is_none());
    }

    #[test]
    fn private_url() {
        let c = Credentials::new("ak", "sk");
        let u = c.sign_private_url("http://d.com/a.txt", 100);
        let (base, token) = u.split_once("&token=").unwrap();
        assert_eq!(base, "http://d.com/a.txt?e=100");
        assert!(c.verify_private_url(base, token));
    }

    #[test]
    fn v2_sign_includes_form_body() {
        // 表单/JSON 才把 body 纳入签名
        let c = Credentials::new("ak", "sk");
        let url = url::Url::parse("http://upload.qiniup.com/?v=2").unwrap();
        let a = c.sign_v2(
            "POST",
            &url,
            Some("application/x-www-form-urlencoded"),
            &[],
            b"name=test&language=go",
        );
        let b = c.sign_v2(
            "POST",
            &url,
            Some("application/x-www-form-urlencoded"),
            &[],
            b"name=test&language=rs",
        );
        assert_ne!(a, b);
        let o1 = c.sign_v2("POST", &url, Some("application/octet-stream"), &[], b"x");
        let o2 = c.sign_v2("POST", &url, Some("application/octet-stream"), &[], b"y");
        assert_eq!(o1, o2);
    }

    #[test]
    fn v2_sign_known_vector() {
        // 签名串按 kodo-s3-adapter-sdk 的 generateAccessTokenV2 规则独立计算（Python hmac 验证）：
        // GET http://upload.qiniup.com/ , ak="ak", sk="sk", Content-Type: application/json, X-Qiniu-Bbb: BBB, X-Qiniu-Aaa: DDD, body {"name":"test"}
        let c = Credentials::new("ak", "sk");
        let url = url::Url::parse("http://upload.qiniup.com/").unwrap();
        let s = c.sign_v2(
            "GET",
            &url,
            Some("application/json"),
            &[("X-Qiniu-Bbb", "BBB"), ("X-Qiniu-Aaa", "DDD")],
            br#"{"name":"test"}"#,
        );
        assert_eq!(s, "Qiniu ak:WtERfrq90wdZcrZVM4sfsMtGcIc=");
    }
}
