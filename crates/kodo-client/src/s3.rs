//! S3 兼容模式（AWS SigV4）。

use bytes::Bytes;
use reqwest::Method;
use serde::Deserialize;

use crate::error::{ClientError, Result};
use crate::sigv4::{sha256_hex, SigV4};
use crate::{BatchOp, BucketInfo, Client, MultipartPart};
use kodo_core::{ListPage, RemoteObject};

const UNSIGNED: &str = "UNSIGNED-PAYLOAD";

struct Target {
    scheme_host: String,
    host: String,
    path: String,
}

fn split_endpoint(endpoint: &str) -> (String, String) {
    let e = endpoint.trim_end_matches('/');
    let (scheme, rest) = e.split_once("://").unwrap_or(("https", e));
    (scheme.to_string(), rest.to_string())
}

fn target(endpoint: &str, path_style: bool, bucket: &str, key: &str) -> Target {
    let (scheme, host) = split_endpoint(endpoint);
    if bucket.is_empty() {
        return Target {
            scheme_host: format!("{scheme}://{host}"),
            host,
            path: "/".into(),
        };
    }
    if path_style {
        Target {
            scheme_host: format!("{scheme}://{host}"),
            host,
            path: format!("/{bucket}/{key}"),
        }
    } else {
        let vh = format!("{bucket}.{host}");
        Target {
            scheme_host: format!("{scheme}://{vh}"),
            host: vh,
            path: format!("/{key}"),
        }
    }
}

pub fn presign_get(
    c: &Client,
    endpoint: &str,
    region: &str,
    bucket: &str,
    key: &str,
    expires: u64,
) -> String {
    let path_style = c.config().s3_path_style && c.mode() == crate::Mode::S3;
    let t = target(endpoint, path_style, bucket, key);
    let creds = c.credentials();
    SigV4 {
        access_key: &creds.access_key,
        secret_key: &creds.secret_key,
        region,
        service: "s3",
    }
    .presign(
        "GET",
        &t.scheme_host,
        &t.host,
        &t.path,
        expires.min(7 * 24 * 3600),
        crate::now(),
    )
}

struct Req<'a> {
    method: Method,
    bucket: &'a str,
    key: &'a str,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Bytes,
    sign_body: bool,
}

async fn send(c: &Client, r: Req<'_>) -> Result<reqwest::Response> {
    let endpoint = c
        .config()
        .s3_endpoint
        .clone()
        .ok_or_else(|| ClientError::Invalid("未配置 S3 端点".into()))?;
    let region = c
        .config()
        .s3_region
        .clone()
        .unwrap_or_else(|| "us-east-1".into());
    let t = target(&endpoint, c.config().s3_path_style, r.bucket, r.key);
    let payload = if r.sign_body {
        sha256_hex(&r.body)
    } else {
        UNSIGNED.to_string()
    };
    let creds = c.credentials();
    let signed = SigV4 {
        access_key: &creds.access_key,
        secret_key: &creds.secret_key,
        region: &region,
        service: "s3",
    }
    .sign(
        r.method.as_str(),
        &t.host,
        &t.path,
        &r.query,
        &r.headers,
        &payload,
        crate::now(),
    );
    let mut url = format!("{}{}", t.scheme_host, crate::sigv4::encode_path(&t.path));
    if !r.query.is_empty() {
        let q: Vec<String> = r
            .query
            .iter()
            .map(|(k, v)| {
                if v.is_empty() {
                    crate::sigv4::encode(k)
                } else {
                    format!("{}={}", crate::sigv4::encode(k), crate::sigv4::encode(v))
                }
            })
            .collect();
        url.push('?');
        url.push_str(&q.join("&"));
    }
    let mut req = c
        .http()
        .request(r.method, url)
        .header("Authorization", signed.authorization)
        .header("x-amz-date", signed.amz_date)
        .header("x-amz-content-sha256", signed.content_sha256);
    for (k, v) in &r.headers {
        req = req.header(k, v);
    }
    let resp = req.body(r.body).send().await?;
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        Ok(resp)
    } else {
        let text = resp.text().await.unwrap_or_default();
        Err(ClientError::from_status(status, &text))
    }
}

fn req<'a>(method: Method, bucket: &'a str, key: &'a str) -> Req<'a> {
    Req {
        method,
        bucket,
        key,
        query: vec![],
        headers: vec![],
        body: Bytes::new(),
        sign_body: true,
    }
}

fn xml<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T> {
    quick_xml::de::from_str(text).map_err(|e| ClientError::Decode(e.to_string()))
}

pub async fn list_buckets(c: &Client) -> Result<Vec<BucketInfo>> {
    let text = send(c, req(Method::GET, "", "")).await?.text().await?;
    #[derive(Deserialize)]
    struct R {
        #[serde(rename = "Buckets", default)]
        buckets: Option<Bs>,
    }
    #[derive(Deserialize)]
    struct Bs {
        #[serde(rename = "Bucket", default)]
        bucket: Vec<B>,
    }
    #[derive(Deserialize)]
    struct B {
        #[serde(rename = "Name")]
        name: String,
    }
    let r: R = xml(&text)?;
    let region = c.config().s3_region.clone().unwrap_or_default();
    Ok(r.buckets
        .map(|b| b.bucket)
        .unwrap_or_default()
        .into_iter()
        .map(|b| BucketInfo {
            name: b.name,
            region: region.clone(),
            created_at: 0,
            remark: String::new(),
            perm: 0,
            private: true,
        })
        .collect())
}

pub async fn create_bucket(c: &Client, name: &str) -> Result<()> {
    send(c, req(Method::PUT, name, "")).await.map(|_| ())
}

pub async fn delete_bucket(c: &Client, name: &str) -> Result<()> {
    send(c, req(Method::DELETE, name, "")).await.map(|_| ())
}

pub async fn list(
    c: &Client,
    bucket: &str,
    prefix: &str,
    delimiter: bool,
    marker: Option<&str>,
    limit: u32,
) -> Result<ListPage> {
    let mut r = req(Method::GET, bucket, "");
    r.query.push(("list-type".into(), "2".into()));
    r.query.push(("prefix".into(), prefix.into()));
    r.query
        .push(("max-keys".into(), limit.clamp(1, 1000).to_string()));
    if delimiter {
        r.query.push(("delimiter".into(), "/".into()));
    }
    if let Some(m) = marker.filter(|m| !m.is_empty()) {
        r.query.push(("continuation-token".into(), m.into()));
    }
    let text = send(c, r).await?.text().await?;
    #[derive(Deserialize)]
    struct R {
        #[serde(rename = "Contents", default)]
        contents: Vec<Obj>,
        #[serde(rename = "CommonPrefixes", default)]
        prefixes: Vec<P>,
        #[serde(rename = "NextContinuationToken", default)]
        next: Option<String>,
        #[serde(rename = "IsTruncated", default)]
        truncated: Option<String>,
    }
    #[derive(Deserialize)]
    struct Obj {
        #[serde(rename = "Key")]
        key: String,
        #[serde(rename = "Size", default)]
        size: u64,
        #[serde(rename = "ETag", default)]
        etag: String,
        #[serde(rename = "LastModified", default)]
        last_modified: String,
        #[serde(rename = "StorageClass", default)]
        storage_class: String,
    }
    #[derive(Deserialize)]
    struct P {
        #[serde(rename = "Prefix")]
        prefix: String,
    }
    let r: R = xml(&text)?;
    let truncated = r.truncated.as_deref() == Some("true");
    Ok(ListPage {
        objects: r
            .contents
            .into_iter()
            .map(|o| RemoteObject {
                key: o.key,
                size: o.size,
                etag: o.etag.trim_matches('"').to_string(),
                mtime_ms: parse_rfc3339(&o.last_modified),
                mime: None,
                storage_class: storage_class_from_s3(&o.storage_class),
            })
            .collect(),
        common_prefixes: r.prefixes.into_iter().map(|p| p.prefix).collect(),
        next_marker: if truncated { r.next } else { None },
    })
}

fn parse_rfc3339(s: &str) -> i64 {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
        .unwrap_or(0)
}

fn storage_class_from_s3(s: &str) -> u8 {
    match s {
        "LINE" | "STANDARD_IA" => 1,
        "GLACIER" => 2,
        "DEEP_ARCHIVE" => 3,
        "GLACIER_IR" => 4,
        _ => 0,
    }
}

pub async fn head(c: &Client, bucket: &str, key: &str) -> Result<RemoteObject> {
    let resp = send(c, req(Method::HEAD, bucket, key)).await?;
    let h = resp.headers();
    let get = |k: &str| {
        h.get(k)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    Ok(RemoteObject {
        key: key.to_string(),
        size: get("content-length").parse().unwrap_or(0),
        etag: get("etag").trim_matches('"').to_string(),
        mtime_ms: time::OffsetDateTime::parse(
            &get("last-modified"),
            &time::format_description::well_known::Rfc2822,
        )
        .map(|t| t.unix_timestamp() * 1000)
        .unwrap_or(0),
        mime: Some(get("content-type")).filter(|s| !s.is_empty()),
        storage_class: storage_class_from_s3(&get("x-amz-storage-class")),
    })
}

pub async fn put_object(c: &Client, bucket: &str, key: &str, data: Bytes) -> Result<String> {
    let mut r = req(Method::PUT, bucket, key);
    r.body = data;
    r.sign_body = false;
    let resp = send(c, r).await?;
    Ok(resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .trim_matches('"')
        .to_string())
}

pub async fn mp_init(c: &Client, bucket: &str, key: &str) -> Result<String> {
    let mut r = req(Method::POST, bucket, key);
    r.query.push(("uploads".into(), String::new()));
    let text = send(c, r).await?.text().await?;
    #[derive(Deserialize)]
    struct R {
        #[serde(rename = "UploadId")]
        upload_id: String,
    }
    Ok(xml::<R>(&text)?.upload_id)
}

pub async fn mp_part(
    c: &Client,
    bucket: &str,
    key: &str,
    upload_id: &str,
    number: u32,
    data: Bytes,
) -> Result<String> {
    let mut r = req(Method::PUT, bucket, key);
    r.query.push(("partNumber".into(), number.to_string()));
    r.query.push(("uploadId".into(), upload_id.into()));
    r.body = data;
    r.sign_body = false;
    let resp = send(c, r).await?;
    Ok(resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string())
}

pub async fn mp_complete(
    c: &Client,
    bucket: &str,
    key: &str,
    upload_id: &str,
    parts: &[MultipartPart],
) -> Result<String> {
    let mut body = String::from("<CompleteMultipartUpload>");
    for p in parts {
        body.push_str(&format!(
            "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
            p.number,
            quick_xml::escape::escape(&p.etag)
        ));
    }
    body.push_str("</CompleteMultipartUpload>");
    let mut r = req(Method::POST, bucket, key);
    r.query.push(("uploadId".into(), upload_id.into()));
    r.body = Bytes::from(body);
    let text = send(c, r).await?.text().await?;
    #[derive(Deserialize)]
    struct R {
        #[serde(rename = "ETag", default)]
        etag: String,
    }
    Ok(xml::<R>(&text)
        .map(|r| r.etag.trim_matches('"').to_string())
        .unwrap_or_default())
}

pub async fn mp_abort(c: &Client, bucket: &str, key: &str, upload_id: &str) -> Result<()> {
    let mut r = req(Method::DELETE, bucket, key);
    r.query.push(("uploadId".into(), upload_id.into()));
    send(c, r).await.map(|_| ())
}

async fn copy(c: &Client, bucket: &str, from: &str, to: &str) -> Result<()> {
    let mut r = req(Method::PUT, bucket, to);
    r.headers.push((
        "x-amz-copy-source".into(),
        format!("/{bucket}/{}", crate::sigv4::encode_path(from)),
    ));
    send(c, r).await.map(|_| ())
}

async fn delete(c: &Client, bucket: &str, key: &str) -> Result<()> {
    send(c, req(Method::DELETE, bucket, key)).await.map(|_| ())
}

pub async fn batch(c: &Client, bucket: &str, ops: &[BatchOp]) -> Result<Vec<Result<()>>> {
    use futures::stream::{self, StreamExt};
    let results = stream::iter(ops.iter().cloned())
        .map(|op| async move {
            match op {
                BatchOp::Delete { key } => delete(c, bucket, &key).await,
                BatchOp::Copy { from, to } => copy(c, bucket, &from, &to).await,
                BatchOp::Move { from, to } => {
                    copy(c, bucket, &from, &to).await?;
                    delete(c, bucket, &from).await
                }
                BatchOp::ChangeType { .. } => Err(ClientError::Unsupported("S3 模式修改存储类型")),
                BatchOp::Restore { .. } => Err(ClientError::Unsupported("S3 模式解冻")),
            }
        })
        .buffered(16)
        .collect::<Vec<_>>()
        .await;
    Ok(results)
}
