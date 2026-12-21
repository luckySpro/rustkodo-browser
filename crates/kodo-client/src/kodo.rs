//! Kodo 原生接口：UC / rs / rsf / up。

use bytes::Bytes;
use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

use crate::auth::{encode_entry, urlsafe_b64, PutPolicy};
use crate::error::{ClientError, Result};
use crate::{BatchOp, BucketHosts, BucketInfo, Client, MultipartPart, RegionInfo};
use kodo_core::{ListPage, RemoteObject};

const FORM: &str = "application/x-www-form-urlencoded";

fn scheme_of(uc: &str) -> &str {
    if uc.starts_with("http://") {
        "http"
    } else {
        "https"
    }
}

fn domain_to_url(scheme: &str, d: &str) -> String {
    if d.starts_with("http://") || d.starts_with("https://") {
        d.trim_end_matches('/').to_string()
    } else {
        format!("{scheme}://{}", d.trim_end_matches('/'))
    }
}

/// 带管理凭证的请求，返回响应文本。
async fn call(
    c: &Client,
    method: Method,
    url: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Result<String> {
    let parsed = url::Url::parse(url).map_err(|e| ClientError::Invalid(e.to_string()))?;
    // 与官方 SDK 一致：没有指定时按表单类型签名并发送。rs 服务对缺少 Content-Type 的请求返回 bad token。
    let content_type = Some(content_type.unwrap_or(FORM));
    let auth = c
        .credentials()
        .sign_v2(method.as_str(), &parsed, content_type, &[], &body);
    let mut req = c
        .http()
        .request(method, parsed)
        .header("Authorization", auth);
    if let Some(ct) = content_type {
        req = req.header("Content-Type", ct);
    }
    let resp = req.body(body).send().await?;
    let status = resp.status().as_u16();
    let text = resp.text().await?;
    if (200..300).contains(&status) {
        Ok(text)
    } else {
        Err(ClientError::from_status(status, &text))
    }
}

fn parse<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|e| ClientError::Decode(format!("{e}: {}", truncate(text))))
}

fn truncate(s: &str) -> String {
    s.chars().take(200).collect()
}

#[derive(Deserialize, Default)]
struct DomainsField {
    #[serde(default)]
    domains: Vec<String>,
    #[serde(default)]
    region_alias: Option<String>,
}

#[derive(Deserialize)]
struct HostEntry {
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    io: DomainsField,
    #[serde(default)]
    up: DomainsField,
    #[serde(default)]
    rs: DomainsField,
    #[serde(default)]
    rsf: DomainsField,
    #[serde(default)]
    s3: DomainsField,
}

fn first(scheme: &str, f: &DomainsField) -> String {
    f.domains
        .first()
        .map(|d| domain_to_url(scheme, d))
        .unwrap_or_default()
}

pub async fn query_hosts(c: &Client, bucket: &str) -> Result<BucketHosts> {
    let uc = c.config().uc_url.trim_end_matches('/');
    let url = format!(
        "{uc}/v4/query?ak={}&bucket={}",
        crate::sigv4::encode(&c.credentials().access_key),
        crate::sigv4::encode(bucket)
    );
    let resp = c.http().get(&url).send().await?;
    let status = resp.status().as_u16();
    let text = resp.text().await?;
    if !(200..300).contains(&status) {
        return Err(ClientError::from_status(status, &text));
    }
    #[derive(Deserialize)]
    struct Q {
        hosts: Vec<HostEntry>,
    }
    let q: Q = parse(&text)?;
    let h = q
        .hosts
        .into_iter()
        .next()
        .ok_or_else(|| ClientError::Decode("空的区域信息".into()))?;
    let scheme = scheme_of(uc);
    Ok(BucketHosts {
        region: h.region.or(h.id).unwrap_or_default(),
        rs: first(scheme, &h.rs),
        rsf: first(scheme, &h.rsf),
        up: first(scheme, &h.up),
        io: first(scheme, &h.io),
        s3: first(scheme, &h.s3),
        s3_region: h.s3.region_alias.clone().unwrap_or_default(),
    })
}

pub async fn list_regions(c: &Client) -> Result<Vec<RegionInfo>> {
    let uc = c.config().uc_url.trim_end_matches('/');
    let text = call(c, Method::GET, &format!("{uc}/regions"), None, vec![]).await?;
    #[derive(Deserialize)]
    struct R {
        #[serde(default)]
        regions: Vec<HostEntry>,
    }
    let r: R = parse(&text)?;
    Ok(r.regions
        .into_iter()
        .map(|h| {
            let id = h.id.clone().or(h.region.clone()).unwrap_or_default();
            RegionInfo {
                s3_id: h.s3.region_alias.clone().unwrap_or_else(|| id.clone()),
                label: h.description.clone().unwrap_or_else(|| id.clone()),
                id,
            }
        })
        .collect())
}

pub async fn list_buckets(c: &Client) -> Result<Vec<BucketInfo>> {
    let uc = c.config().uc_url.trim_end_matches('/');
    let text = call(
        c,
        Method::GET,
        &format!("{uc}/v2/buckets?shared=rd"),
        None,
        vec![],
    )
    .await?;
    if text.trim().is_empty() || text.trim() == "null" {
        return Ok(vec![]);
    }
    let arr: Vec<Value> = parse(&text)?;
    Ok(arr
        .into_iter()
        .map(|v| BucketInfo {
            name: v["tbl"].as_str().unwrap_or_default().to_string(),
            region: v["region"]
                .as_str()
                .or(v["zone"].as_str())
                .unwrap_or_default()
                .to_string(),
            created_at: v["ctime"].as_i64().unwrap_or(0),
            remark: v["remark"].as_str().unwrap_or_default().to_string(),
            perm: v["perm"].as_u64().unwrap_or(0) as u8,
            private: v["private"].as_i64().unwrap_or(0) != 0,
        })
        .filter(|b| !b.name.is_empty())
        .collect())
}

pub async fn create_bucket(c: &Client, name: &str, region: &str) -> Result<()> {
    let uc = c.config().uc_url.trim_end_matches('/');
    call(
        c,
        Method::POST,
        &format!("{uc}/mkbucketv3/{name}/region/{region}"),
        Some(FORM),
        vec![],
    )
    .await
    .map(|_| ())
}

pub async fn delete_bucket(c: &Client, name: &str) -> Result<()> {
    let uc = c.config().uc_url.trim_end_matches('/');
    call(
        c,
        Method::POST,
        &format!("{uc}/drop/{name}"),
        Some(FORM),
        vec![],
    )
    .await
    .map(|_| ())
}

pub async fn update_remark(c: &Client, name: &str, remark: &str) -> Result<()> {
    let uc = c.config().uc_url.trim_end_matches('/');
    let body = serde_json::to_vec(&serde_json::json!({ "remark": remark })).unwrap();
    call(
        c,
        Method::PUT,
        &format!("{uc}/buckets/{name}?remark"),
        Some("application/json"),
        body,
    )
    .await
    .map(|_| ())
}

pub async fn domains(c: &Client, bucket: &str) -> Result<Vec<String>> {
    let uc = c.config().uc_url.trim_end_matches('/');
    let text = call(
        c,
        Method::GET,
        &format!("{uc}/v2/domains?tbl={}", crate::sigv4::encode(bucket)),
        None,
        vec![],
    )
    .await?;
    let v: Vec<String> = parse(&text).unwrap_or_default();
    Ok(v)
}

#[derive(Deserialize)]
struct ListItem {
    key: String,
    #[serde(default)]
    hash: String,
    #[serde(default)]
    fsize: u64,
    #[serde(default, rename = "mimeType")]
    mime_type: Option<String>,
    #[serde(default, rename = "putTime")]
    put_time: i64,
    #[serde(default, rename = "type")]
    file_type: u8,
}

impl From<ListItem> for RemoteObject {
    fn from(i: ListItem) -> Self {
        RemoteObject {
            key: i.key,
            size: i.fsize,
            etag: i.hash,
            mtime_ms: i.put_time / 10_000,
            mime: i.mime_type,
            storage_class: i.file_type,
        }
    }
}

pub async fn list(
    c: &Client,
    bucket: &str,
    prefix: &str,
    delimiter: bool,
    marker: Option<&str>,
    limit: u32,
) -> Result<ListPage> {
    let h = c.bucket_hosts(bucket).await?;
    let mut url = url::Url::parse(&format!("{}/list", h.rsf))
        .map_err(|e| ClientError::Invalid(e.to_string()))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("bucket", bucket);
        q.append_pair("prefix", prefix);
        q.append_pair("limit", &limit.clamp(1, 1000).to_string());
        if let Some(m) = marker.filter(|m| !m.is_empty()) {
            q.append_pair("marker", m);
        }
        if delimiter {
            q.append_pair("delimiter", "/");
        }
    }
    let text = call(c, Method::POST, url.as_str(), Some(FORM), vec![]).await?;
    #[derive(Deserialize)]
    struct L {
        #[serde(default)]
        marker: Option<String>,
        #[serde(default)]
        items: Vec<ListItem>,
        #[serde(default, rename = "commonPrefixes")]
        common_prefixes: Vec<String>,
    }
    let l: L = parse(&text)?;
    Ok(ListPage {
        objects: l.items.into_iter().map(Into::into).collect(),
        common_prefixes: l.common_prefixes,
        next_marker: l.marker.filter(|m| !m.is_empty()),
    })
}

pub async fn stat(c: &Client, bucket: &str, key: &str) -> Result<RemoteObject> {
    let h = c.bucket_hosts(bucket).await?;
    let text = call(
        c,
        Method::GET,
        &format!("{}/stat/{}", h.rs, encode_entry(bucket, key)),
        None,
        vec![],
    )
    .await?;
    let v: Value = parse(&text)?;
    Ok(RemoteObject {
        key: key.to_string(),
        size: v["fsize"].as_u64().unwrap_or(0),
        etag: v["hash"].as_str().unwrap_or_default().to_string(),
        mtime_ms: v["putTime"].as_i64().unwrap_or(0) / 10_000,
        mime: v["mimeType"].as_str().map(String::from),
        storage_class: v["type"].as_u64().unwrap_or(0) as u8,
    })
}

fn up_token(c: &Client, bucket: &str, key: &str, storage_class: Option<u8>) -> String {
    let mut p = PutPolicy::for_key(bucket, key, 24 * 3600);
    p.file_type = storage_class.filter(|t| *t != 0);
    c.credentials().upload_token(&p)
}

pub async fn form_upload(
    c: &Client,
    bucket: &str,
    key: &str,
    data: Bytes,
    storage_class: Option<u8>,
) -> Result<String> {
    let h = c.bucket_hosts(bucket).await?;
    let crc = crc32fast::hash(&data);
    let file_name = key.rsplit('/').next().unwrap_or(key).to_string();
    let form = reqwest::multipart::Form::new()
        .text("token", up_token(c, bucket, key, storage_class))
        .text("key", key.to_string())
        .text("crc32", crc.to_string())
        .part(
            "file",
            reqwest::multipart::Part::stream(data).file_name(file_name),
        );
    let resp = c
        .transfer_http()
        .post(format!("{}/", h.up))
        .multipart(form)
        .send()
        .await?;
    let status = resp.status().as_u16();
    let text = resp.text().await?;
    if !(200..300).contains(&status) {
        return Err(ClientError::from_status(status, &text));
    }
    let v: Value = parse(&text)?;
    Ok(v["hash"].as_str().unwrap_or_default().to_string())
}

fn mp_base(up: &str, bucket: &str, key: &str) -> String {
    let k = if key.is_empty() {
        "~".to_string()
    } else {
        urlsafe_b64(key.as_bytes())
    };
    format!("{up}/buckets/{bucket}/objects/{k}/uploads")
}

async fn up_call(
    c: &Client,
    method: Method,
    url: String,
    token: &str,
    content_type: &str,
    body: Bytes,
) -> Result<Value> {
    let resp = c
        .transfer_http()
        .request(method, url)
        .header("Authorization", format!("UpToken {token}"))
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await?;
    let status = resp.status().as_u16();
    let text = resp.text().await?;
    if !(200..300).contains(&status) {
        return Err(ClientError::from_status(status, &text));
    }
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    parse(&text)
}

pub async fn mp_init(c: &Client, bucket: &str, key: &str, sc: Option<u8>) -> Result<String> {
    let h = c.bucket_hosts(bucket).await?;
    let token = up_token(c, bucket, key, sc);
    let v = up_call(
        c,
        Method::POST,
        mp_base(&h.up, bucket, key),
        &token,
        "application/json",
        Bytes::new(),
    )
    .await?;
    v["uploadId"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| ClientError::Decode("缺少 uploadId".into()))
}

pub async fn mp_part(
    c: &Client,
    bucket: &str,
    key: &str,
    upload_id: &str,
    number: u32,
    data: Bytes,
) -> Result<String> {
    let h = c.bucket_hosts(bucket).await?;
    let token = up_token(c, bucket, key, None);
    let url = format!("{}/{upload_id}/{number}", mp_base(&h.up, bucket, key));
    let v = up_call(
        c,
        Method::PUT,
        url,
        &token,
        "application/octet-stream",
        data,
    )
    .await?;
    v["etag"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| ClientError::Decode("缺少 etag".into()))
}

pub async fn mp_complete(
    c: &Client,
    bucket: &str,
    key: &str,
    upload_id: &str,
    parts: &[MultipartPart],
) -> Result<String> {
    let h = c.bucket_hosts(bucket).await?;
    let token = up_token(c, bucket, key, None);
    let body = serde_json::json!({
        "parts": parts.iter().map(|p| serde_json::json!({"partNumber": p.number, "etag": p.etag})).collect::<Vec<_>>(),
        "fname": key.rsplit('/').next().unwrap_or(key),
    });
    let url = format!("{}/{upload_id}", mp_base(&h.up, bucket, key));
    let v = up_call(
        c,
        Method::POST,
        url,
        &token,
        "application/json",
        Bytes::from(serde_json::to_vec(&body).unwrap()),
    )
    .await?;
    Ok(v["hash"].as_str().unwrap_or_default().to_string())
}

pub async fn mp_abort(c: &Client, bucket: &str, key: &str, upload_id: &str) -> Result<()> {
    let h = c.bucket_hosts(bucket).await?;
    let token = up_token(c, bucket, key, None);
    let url = format!("{}/{upload_id}", mp_base(&h.up, bucket, key));
    up_call(
        c,
        Method::DELETE,
        url,
        &token,
        "application/json",
        Bytes::new(),
    )
    .await
    .map(|_| ())
}

fn op_string(bucket: &str, op: &BatchOp) -> String {
    match op {
        BatchOp::Delete { key } => format!("/delete/{}", encode_entry(bucket, key)),
        BatchOp::Move { from, to } => format!(
            "/move/{}/{}/force/false",
            encode_entry(bucket, from),
            encode_entry(bucket, to)
        ),
        BatchOp::Copy { from, to } => format!(
            "/copy/{}/{}/force/false",
            encode_entry(bucket, from),
            encode_entry(bucket, to)
        ),
        BatchOp::ChangeType { key, storage_class } => {
            format!("/chtype/{}/type/{storage_class}", encode_entry(bucket, key))
        }
        BatchOp::Restore { key, days } => {
            format!(
                "/restoreAr/{}/freezeAfterDays/{days}",
                encode_entry(bucket, key)
            )
        }
    }
}

pub async fn batch(c: &Client, bucket: &str, ops: &[BatchOp]) -> Result<Vec<Result<()>>> {
    let h = c.bucket_hosts(bucket).await?;
    let mut out = Vec::with_capacity(ops.len());
    for chunk in ops.chunks(1000) {
        let body: String = chunk
            .iter()
            .map(|op| format!("op={}", crate::sigv4::encode(&op_string(bucket, op))))
            .collect::<Vec<_>>()
            .join("&");
        let text = match call(
            c,
            Method::POST,
            &format!("{}/batch", h.rs),
            Some(FORM),
            body.into_bytes(),
        )
        .await
        {
            Ok(t) => t,
            // 298 部分失败时也返回 JSON 数组
            Err(ClientError::Http {
                status: 298,
                message,
            }) => message,
            Err(e) => return Err(e),
        };
        let arr: Vec<Value> = parse(&text)?;
        for v in arr {
            let code = v["code"].as_u64().unwrap_or(200) as u16;
            if code == 200 {
                out.push(Ok(()));
            } else {
                let msg = v["data"]["error"].as_str().unwrap_or_default();
                out.push(Err(ClientError::from_status(
                    code,
                    &format!(
                        "{{\"error\":{}}}",
                        serde_json::Value::String(msg.to_string())
                    ),
                )));
            }
        }
    }
    Ok(out)
}
