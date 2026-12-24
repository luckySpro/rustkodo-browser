//! AWS Signature V4（S3 兼容模式与七牛 S3 端点下载）。

use hmac::{Hmac, Mac};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

type HmacSha256 = Hmac<Sha256>;

/// RFC 3986 unreserved 之外全部编码。
pub const S3_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');
const S3_PATH: &AsciiSet = &S3_ENCODE.remove(b'/');

pub fn encode(s: &str) -> String {
    utf8_percent_encode(s, S3_ENCODE).to_string()
}

pub fn encode_path(s: &str) -> String {
    utf8_percent_encode(s, S3_PATH).to_string()
}

pub(crate) fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).expect("hmac");
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub struct SigV4<'a> {
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub region: &'a str,
    pub service: &'a str,
}

pub struct SignedHeaders {
    pub authorization: String,
    pub amz_date: String,
    pub content_sha256: String,
}

pub(crate) fn fmt_dates(now: OffsetDateTime) -> (String, String) {
    let f = time::macros::format_description!("[year][month][day]T[hour][minute][second]Z");
    let amz = now.format(&f).expect("date");
    (amz[..8].to_string(), amz)
}

impl SigV4<'_> {
    fn signing_key(&self, date: &str) -> Vec<u8> {
        let k = hmac(
            format!("AWS4{}", self.secret_key).as_bytes(),
            date.as_bytes(),
        );
        let k = hmac(&k, self.region.as_bytes());
        let k = hmac(&k, self.service.as_bytes());
        hmac(&k, b"aws4_request")
    }

    fn canonical_query(query: &[(String, String)]) -> String {
        let mut q: Vec<(String, String)> =
            query.iter().map(|(k, v)| (encode(k), encode(v))).collect();
        q.sort();
        q.iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&")
    }

    /// 预签名 GET/PUT URL。`path` 为未编码路径（以 `/` 开头）。
    pub fn presign(
        &self,
        method: &str,
        scheme_host: &str,
        host: &str,
        path: &str,
        expires: u64,
        now: OffsetDateTime,
    ) -> String {
        let (date, amz) = fmt_dates(now);
        let scope = format!("{date}/{}/{}/aws4_request", self.region, self.service);
        let mut query = vec![
            (
                "X-Amz-Algorithm".to_string(),
                "AWS4-HMAC-SHA256".to_string(),
            ),
            (
                "X-Amz-Credential".to_string(),
                format!("{}/{scope}", self.access_key),
            ),
            ("X-Amz-Date".to_string(), amz.clone()),
            ("X-Amz-Expires".to_string(), expires.to_string()),
            ("X-Amz-SignedHeaders".to_string(), "host".to_string()),
        ];
        let cq = Self::canonical_query(&query);
        let canonical = format!(
            "{method}\n{}\n{cq}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD",
            encode_path(path)
        );
        let sts = format!(
            "AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}",
            sha256_hex(canonical.as_bytes())
        );
        let sig = hex::encode(hmac(&self.signing_key(&date), sts.as_bytes()));
        query.push(("X-Amz-Signature".to_string(), sig));
        format!(
            "{scheme_host}{}?{}",
            encode_path(path),
            Self::canonical_query(&query)
        )
    }

    /// 头部签名。`headers` 需包含 host；返回需附加的头。
    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        &self,
        method: &str,
        host: &str,
        path: &str,
        query: &[(String, String)],
        extra_headers: &[(String, String)],
        payload_sha256: &str,
        now: OffsetDateTime,
    ) -> SignedHeaders {
        let (date, amz) = fmt_dates(now);
        let mut headers: Vec<(String, String)> = vec![
            ("host".into(), host.to_string()),
            ("x-amz-content-sha256".into(), payload_sha256.to_string()),
            ("x-amz-date".into(), amz.clone()),
        ];
        for (k, v) in extra_headers {
            headers.push((k.to_ascii_lowercase(), v.trim().to_string()));
        }
        headers.sort();
        let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let signed: String = headers
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(";");
        let canonical = format!(
            "{method}\n{}\n{}\n{canonical_headers}\n{signed}\n{payload_sha256}",
            encode_path(path),
            Self::canonical_query(query)
        );
        let scope = format!("{date}/{}/{}/aws4_request", self.region, self.service);
        let sts = format!(
            "AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}",
            sha256_hex(canonical.as_bytes())
        );
        let sig = hex::encode(hmac(&self.signing_key(&date), sts.as_bytes()));
        SignedHeaders {
            authorization: format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={sig}",
                self.access_key
            ),
            amz_date: amz,
            content_sha256: payload_sha256.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AWS 官方文档的预签名样例（examplebucket / test.txt / 20130524）。
    #[test]
    fn aws_presign_example() {
        let s = SigV4 {
            access_key: "AKIAIOSFODNN7EXAMPLE",
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            region: "us-east-1",
            service: "s3",
        };
        let now = time::macros::datetime!(2013-05-24 00:00:00 UTC);
        let url = s.presign(
            "GET",
            "https://examplebucket.s3.amazonaws.com",
            "examplebucket.s3.amazonaws.com",
            "/test.txt",
            86400,
            now,
        );
        assert!(
            url.contains(
                "X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
            ),
            "{url}"
        );
    }
}
