//! Mock Kodo：实现客户端用到的 UC / rs / rsf / up / 下载接口，支持故障注入。

use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Multipart, Path, Query, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE, Engine};
use bytes::Bytes;
use parking_lot::RwLock;
use rand::Rng;
use serde_json::{json, Value};

use kodo_client::Credentials;
use kodo_core::qetag;

#[derive(Clone)]
pub struct Obj {
    pub size: u64,
    pub hash: String,
    pub put_time: i64,
    pub file_type: u8,
    pub restored: bool,
    /// None 表示内容由 key 确定性生成。
    pub data: Option<Bytes>,
}

#[derive(Default)]
pub struct Bucket {
    pub objects: BTreeMap<String, Obj>,
    pub region: String,
    pub remark: String,
}

/// 故障注入配置。
#[derive(Debug, Clone, Default)]
pub struct Faults {
    /// 下载请求返回 503 的概率（0–1）。
    pub download_fail_rate: f64,
    /// 列举请求返回 503 的概率。
    pub list_fail_rate: f64,
    /// 每个请求附加延迟（毫秒）。
    pub latency_ms: u64,
    /// 下载响应体在中途断开的概率。
    pub truncate_rate: f64,
    /// 同时进行的下载超过该值返回 429（0 不限）。
    pub max_inflight_downloads: u64,
}

/// 分片上传会话：(bucket, key, 分片号 → 内容)
pub type UploadSession = (String, String, BTreeMap<u32, Bytes>);

pub struct MockState {
    pub creds: Credentials,
    pub base_url: RwLock<String>,
    pub buckets: RwLock<HashMap<String, Bucket>>,
    pub faults: RwLock<Faults>,
    pub uploads: RwLock<HashMap<String, UploadSession>>,
    pub stats: Stats,
    inflight: AtomicU64,
}

#[derive(Default)]
pub struct Stats {
    pub list_calls: AtomicU64,
    pub download_calls: AtomicU64,
    pub download_bytes: AtomicU64,
    pub upload_calls: AtomicU64,
    pub throttled: AtomicU64,
    pub max_inflight: AtomicU64,
}

/// 由 key 生成确定性内容。
pub fn generated_content(key: &str, size: u64) -> Bytes {
    let seed = key.as_bytes();
    let mut v = Vec::with_capacity(size as usize);
    let mut i = 0usize;
    while (v.len() as u64) < size {
        v.push(seed.get(i % seed.len().max(1)).copied().unwrap_or(b'x') ^ (i as u8));
        i += 1;
    }
    Bytes::from(v)
}

impl MockState {
    pub fn new(ak: &str, sk: &str) -> Arc<Self> {
        Arc::new(Self {
            creds: Credentials::new(ak, sk),
            base_url: RwLock::new(String::new()),
            buckets: RwLock::new(HashMap::new()),
            faults: RwLock::new(Faults::default()),
            uploads: RwLock::new(HashMap::new()),
            stats: Stats::default(),
            inflight: AtomicU64::new(0),
        })
    }

    pub fn create_bucket(&self, name: &str) {
        self.buckets
            .write()
            .entry(name.to_string())
            .or_insert_with(|| Bucket {
                region: "z0".into(),
                ..Default::default()
            });
    }

    pub fn put(&self, bucket: &str, key: &str, data: Bytes) {
        self.put_typed(bucket, key, data, 0);
    }

    pub fn put_typed(&self, bucket: &str, key: &str, data: Bytes, file_type: u8) {
        let hash = qetag::of_bytes(&data);
        let mut b = self.buckets.write();
        let bk = b.entry(bucket.to_string()).or_default();
        bk.objects.insert(
            key.to_string(),
            Obj {
                size: data.len() as u64,
                hash,
                put_time: now_100ns(),
                file_type,
                restored: false,
                data: Some(data),
            },
        );
    }

    /// 批量生成对象（内容按 key 生成，hash 预先计算）。
    pub fn generate(&self, bucket: &str, keys: impl IntoIterator<Item = (String, u64)>) {
        let mut b = self.buckets.write();
        let bk = b.entry(bucket.to_string()).or_default();
        for (key, size) in keys {
            let data = generated_content(&key, size);
            let hash = qetag::of_bytes(&data);
            bk.objects.insert(
                key,
                Obj {
                    size,
                    hash,
                    put_time: now_100ns(),
                    file_type: 0,
                    restored: false,
                    data: None,
                },
            );
        }
    }

    pub fn delete(&self, bucket: &str, key: &str) -> bool {
        self.buckets
            .write()
            .get_mut(bucket)
            .map(|b| b.objects.remove(key).is_some())
            .unwrap_or(false)
    }

    pub fn content(&self, bucket: &str, key: &str) -> Option<Bytes> {
        let b = self.buckets.read();
        let o = b.get(bucket)?.objects.get(key)?;
        Some(
            o.data
                .clone()
                .unwrap_or_else(|| generated_content(key, o.size)),
        )
    }

    pub fn object_count(&self, bucket: &str) -> usize {
        self.buckets
            .read()
            .get(bucket)
            .map(|b| b.objects.len())
            .unwrap_or(0)
    }

    fn base(&self) -> String {
        self.base_url.read().clone()
    }

    fn check_auth(&self, method: &Method, uri: &Uri, headers: &HeaderMap, body: &[u8]) -> bool {
        let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let host = headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let url = match url::Url::parse(&format!("http://{host}{uri}")) {
            Ok(u) => u,
            Err(_) => return false,
        };
        // 与真实 rs 服务一致：管理请求缺少 Content-Type 视为签名无效
        let Some(ct) = headers.get("content-type").and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let ct = Some(ct);
        let expect = self.creds.sign_v2(method.as_str(), &url, ct, &[], body);
        expect == auth
    }
}

fn now_100ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64 / 100)
        .unwrap_or(0)
}

type S = Arc<MockState>;

fn err(status: u16, msg: &str) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(json!({ "error": msg })),
    )
        .into_response()
}

fn decode_entry(e: &str) -> Option<(String, String)> {
    let raw = URL_SAFE.decode(e).ok().or_else(|| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(e)
            .ok()
    })?;
    let s = String::from_utf8(raw).ok()?;
    let (b, k) = s.split_once(':')?;
    Some((b.to_string(), k.to_string()))
}

async fn latency(s: &S) {
    let ms = s.faults.read().latency_ms;
    if ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

fn hosts_json(s: &S) -> Value {
    let base = s.base();
    json!({
        "region": "z0", "id": "z0", "description": "Mock 华东",
        "io": {"domains": [base]}, "up": {"domains": [base]}, "uc": {"domains": [base]},
        "rs": {"domains": [base]}, "rsf": {"domains": [base]}, "api": {"domains": [base]},
        "s3": {"domains": [], "region_alias": "cn-east-1"}
    })
}

async fn v4_query(State(s): State<S>) -> Response {
    Json(json!({ "hosts": [hosts_json(&s)] })).into_response()
}

/// 管理接口统一入口：校验签名后分发。
async fn manage(
    State(s): State<S>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    latency(&s).await;
    if !s.check_auth(&method, &uri, &headers, &body) {
        return err(401, "bad token");
    }
    let path = uri.path().to_string();
    let query: HashMap<String, String> = uri
        .query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method.as_str(), parts.as_slice()) {
        ("GET", ["regions"]) => Json(json!({ "regions": [hosts_json(&s)] })).into_response(),
        ("GET", ["v2", "buckets"]) => {
            let b = s.buckets.read();
            let mut v: Vec<Value> = b
                .iter()
                .map(|(n, bk)| json!({"tbl": n, "region": bk.region, "ctime": 1700000000, "remark": bk.remark, "perm": 0, "private": 1}))
                .collect();
            v.sort_by(|a, b| a["tbl"].as_str().cmp(&b["tbl"].as_str()));
            Json(Value::Array(v)).into_response()
        }
        ("GET", ["v2", "domains"]) => {
            let tbl = query.get("tbl").cloned().unwrap_or_default();
            Json(json!([format!("{}/dl/{}", s.base(), tbl)])).into_response()
        }
        ("POST", ["mkbucketv3", name, "region", region]) => {
            let mut b = s.buckets.write();
            if b.contains_key(*name) {
                return err(614, "the bucket already exists");
            }
            b.insert(
                name.to_string(),
                Bucket {
                    region: region.to_string(),
                    ..Default::default()
                },
            );
            Json(json!({})).into_response()
        }
        ("POST", ["drop", name]) => {
            s.buckets.write().remove(*name);
            Json(json!({})).into_response()
        }
        ("PUT", ["buckets", name]) => {
            let v: Value = serde_json::from_slice(&body).unwrap_or_default();
            if let Some(b) = s.buckets.write().get_mut(*name) {
                b.remark = v["remark"].as_str().unwrap_or_default().to_string();
            }
            Json(json!({})).into_response()
        }
        ("POST", ["list"]) => list(&s, &query),
        ("GET", ["stat", entry]) => {
            let Some((b, k)) = decode_entry(entry) else {
                return err(400, "bad entry");
            };
            let bs = s.buckets.read();
            match bs.get(&b).and_then(|bk| bk.objects.get(&k)) {
                Some(o) => Json(json!({"fsize": o.size, "hash": o.hash, "putTime": o.put_time, "type": o.file_type, "mimeType": "application/octet-stream"})).into_response(),
                None => err(612, "no such file or directory"),
            }
        }
        ("POST", ["batch"]) => {
            let ops: Vec<String> = url::form_urlencoded::parse(&body)
                .filter(|(k, _)| k == "op")
                .map(|(_, v)| v.into_owned())
                .collect();
            let results: Vec<Value> = ops
                .iter()
                .map(|op| {
                    let ps: Vec<&str> = op.trim_start_matches('/').split('/').collect();
                    let (code, e) = rs_op(&s, &ps);
                    if code == 200 {
                        json!({"code": 200})
                    } else {
                        json!({"code": code, "data": {"error": e}})
                    }
                })
                .collect();
            Json(Value::Array(results)).into_response()
        }
        (_, ps) => {
            let (code, e) = rs_op(&s, ps);
            if code == 200 {
                Json(json!({})).into_response()
            } else {
                err(code, &e)
            }
        }
    }
}

fn rs_op(s: &S, ps: &[&str]) -> (u16, String) {
    let mut bs = s.buckets.write();
    match ps {
        ["delete", e] => {
            let Some((b, k)) = decode_entry(e) else {
                return (400, "bad entry".into());
            };
            match bs.get_mut(&b).and_then(|bk| bk.objects.remove(&k)) {
                Some(_) => (200, String::new()),
                None => (612, "no such file or directory".into()),
            }
        }
        [op @ ("move" | "copy"), from, to, "force", force] => {
            let (Some((fb, fk)), Some((tb, tk))) = (decode_entry(from), decode_entry(to)) else {
                return (400, "bad entry".into());
            };
            let Some(obj) = bs.get(&fb).and_then(|b| b.objects.get(&fk)).cloned() else {
                return (612, "no such file or directory".into());
            };
            let obj = Obj {
                data: Some(
                    obj.data
                        .clone()
                        .unwrap_or_else(|| generated_content(&fk, obj.size)),
                ),
                ..obj
            };
            if *force != "true"
                && bs
                    .get(&tb)
                    .map(|b| b.objects.contains_key(&tk))
                    .unwrap_or(false)
            {
                return (614, "file exists".into());
            }
            if *op == "move" {
                bs.get_mut(&fb).map(|b| b.objects.remove(&fk));
            }
            bs.entry(tb).or_default().objects.insert(tk, obj);
            (200, String::new())
        }
        ["chtype", e, "type", t] => {
            let Some((b, k)) = decode_entry(e) else {
                return (400, "bad entry".into());
            };
            match bs.get_mut(&b).and_then(|bk| bk.objects.get_mut(&k)) {
                Some(o) => {
                    o.file_type = t.parse().unwrap_or(0);
                    (200, String::new())
                }
                None => (612, "no such file or directory".into()),
            }
        }
        ["restoreAr", e, "freezeAfterDays", _] => {
            let Some((b, k)) = decode_entry(e) else {
                return (400, "bad entry".into());
            };
            match bs.get_mut(&b).and_then(|bk| bk.objects.get_mut(&k)) {
                Some(o) => {
                    o.restored = true;
                    (200, String::new())
                }
                None => (612, "no such file or directory".into()),
            }
        }
        _ => (404, "unknown api".into()),
    }
}

fn list(s: &S, q: &HashMap<String, String>) -> Response {
    s.stats.list_calls.fetch_add(1, Ordering::Relaxed);
    if rand::rng().random::<f64>() < s.faults.read().list_fail_rate {
        return err(503, "service unavailable");
    }
    let bucket = q.get("bucket").cloned().unwrap_or_default();
    let prefix = q.get("prefix").cloned().unwrap_or_default();
    let limit: usize = q
        .get("limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(1000)
        .clamp(1, 1000);
    let delimiter = q.get("delimiter").map(|d| d == "/").unwrap_or(false);
    // 与公有云一致：marker 是 {"c":0,"k":key} 的 URL 安全 Base64
    let marker = q
        .get("marker")
        .map(|m| kodo_client::marker::marker_key(m).unwrap_or_else(|| m.clone()))
        .unwrap_or_default();
    let bs = s.buckets.read();
    let Some(bk) = bs.get(&bucket) else {
        return err(631, "no such bucket");
    };
    let mut items = Vec::new();
    let mut prefixes: Vec<String> = Vec::new();
    let mut cursor: Bound<String> = if marker.is_empty() {
        Bound::Included(prefix.clone())
    } else if delimiter && marker.ends_with('/') {
        // 上一页停在一个子目录上：跳过整个子目录
        Bound::Excluded(format!("{marker}\u{10FFFF}"))
    } else {
        Bound::Excluded(marker)
    };
    let mut last = String::new();
    let mut more = false;
    'outer: loop {
        let mut range = bk.objects.range((cursor.clone(), Bound::Unbounded));
        loop {
            let Some((k, o)) = range.next() else {
                break 'outer;
            };
            if !k.starts_with(&prefix) {
                break 'outer;
            }
            if items.len() + prefixes.len() >= limit {
                more = true;
                break 'outer;
            }
            let rest = &k[prefix.len()..];
            if delimiter {
                if let Some(i) = rest.find('/') {
                    let cp = format!("{prefix}{}", &rest[..=i]);
                    last = cp.clone();
                    prefixes.push(cp.clone());
                    // 跳过该子目录下的全部 key
                    cursor = Bound::Excluded(format!("{cp}\u{10FFFF}"));
                    continue 'outer;
                }
            }
            last = k.clone();
            items.push(json!({"key": k, "hash": o.hash, "fsize": o.size, "putTime": o.put_time, "type": o.file_type, "mimeType": "application/octet-stream"}));
        }
    }
    let mut v = json!({ "items": items });
    if !prefixes.is_empty() {
        v["commonPrefixes"] = json!(prefixes);
    }
    if more {
        v["marker"] = json!(kodo_client::marker::marker_after(&last));
    }
    Json(v).into_response()
}

async fn download(
    State(s): State<S>,
    Path((bucket, key)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    s.stats.download_calls.fetch_add(1, Ordering::Relaxed);
    let faults = s.faults.read().clone();
    // 签名校验：token 之前的部分
    let raw = raw.unwrap_or_default();
    let Some((e_part, token)) = raw.split_once("&token=") else {
        return err(401, "token required");
    };
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let encoded_key = kodo_client::sigv4::encode_path(&key);
    let signed = format!("http://{host}/dl/{bucket}/{encoded_key}?{e_part}");
    if !s.creds.verify_private_url(&signed, token) {
        return err(401, "bad token");
    }
    let inflight = s.inflight.fetch_add(1, Ordering::SeqCst) + 1;
    s.stats.max_inflight.fetch_max(inflight, Ordering::Relaxed);
    struct Guard(S);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.inflight.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let guard = Guard(s.clone());
    latency(&s).await;
    if faults.max_inflight_downloads > 0 && inflight > faults.max_inflight_downloads {
        s.stats.throttled.fetch_add(1, Ordering::Relaxed);
        return err(429, "too many requests");
    }
    if rand::rng().random::<f64>() < faults.download_fail_rate {
        return err(503, "service unavailable");
    }
    let (data, file_type, restored) = {
        let bs = s.buckets.read();
        let Some(o) = bs.get(&bucket).and_then(|b| b.objects.get(&key)) else {
            return err(404, "file not found");
        };
        (
            o.data
                .clone()
                .unwrap_or_else(|| generated_content(&key, o.size)),
            o.file_type,
            o.restored,
        )
    };
    if (file_type == 2 || file_type == 3) && !restored {
        return err(400, "archive file is not restored");
    }
    let total = data.len() as u64;
    let (status, body, range_hdr) = match headers.get("range").and_then(|v| v.to_str().ok()) {
        Some(r) => {
            let r = r.trim_start_matches("bytes=");
            let (a, b) = r.split_once('-').unwrap_or((r, ""));
            let a: u64 = a.parse().unwrap_or(0);
            let b: u64 = b
                .parse()
                .unwrap_or(total.saturating_sub(1))
                .min(total.saturating_sub(1));
            if a > b || a >= total {
                return err(416, "range not satisfiable");
            }
            (
                StatusCode::PARTIAL_CONTENT,
                data.slice(a as usize..=b as usize),
                Some(format!("bytes {a}-{b}/{total}")),
            )
        }
        None => (StatusCode::OK, data, None),
    };
    s.stats
        .download_bytes
        .fetch_add(body.len() as u64, Ordering::Relaxed);
    let truncate = rand::rng().random::<f64>() < faults.truncate_rate && body.len() > 16;
    let len = body.len();
    let stream_body = if truncate {
        let half = body.slice(..len / 2);
        let st = futures::stream::iter(vec![
            Ok::<Bytes, std::io::Error>(half),
            Err(std::io::Error::other("connection reset")),
        ]);
        Body::from_stream(st)
    } else {
        Body::from(body)
    };
    drop(guard);
    let mut resp = Response::builder()
        .status(status)
        .header("content-length", len.to_string())
        .header("accept-ranges", "bytes")
        .header("etag", "\"mock\"");
    if let Some(cr) = range_hdr {
        resp = resp.header("content-range", cr);
    }
    resp.body(stream_body).unwrap()
}

fn check_uptoken(s: &S, headers: &HeaderMap) -> Option<kodo_client::auth::PutPolicy> {
    let t = headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("UpToken ")?;
    s.creds.verify_upload_token(t)
}

async fn form_upload(State(s): State<S>, mut mp: Multipart) -> Response {
    latency(&s).await;
    s.stats.upload_calls.fetch_add(1, Ordering::Relaxed);
    let (mut token, mut key, mut data) = (String::new(), String::new(), Bytes::new());
    while let Ok(Some(field)) = mp.next_field().await {
        match field.name().unwrap_or("") {
            "token" => token = field.text().await.unwrap_or_default(),
            "key" => key = field.text().await.unwrap_or_default(),
            "file" => data = field.bytes().await.unwrap_or_default(),
            _ => {}
        }
    }
    let Some(policy) = s.creds.verify_upload_token(&token) else {
        return err(401, "bad token");
    };
    let bucket = policy.scope.split(':').next().unwrap_or("").to_string();
    let hash = qetag::of_bytes(&data);
    s.put_typed(&bucket, &key, data, policy.file_type.unwrap_or(0));
    Json(json!({"hash": hash, "key": key})).into_response()
}

async fn mp_router(
    State(s): State<S>,
    method: Method,
    Path(rest): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    latency(&s).await;
    let Some(policy) = check_uptoken(&s, &headers) else {
        return err(401, "bad token");
    };
    let bucket = policy.scope.split(':').next().unwrap_or("").to_string();
    // rest: {bucket}/objects/{b64key}/uploads[/{id}[/{n}]]
    let ps: Vec<&str> = rest.split('/').collect();
    let key = match ps.get(2) {
        Some(&"~") => String::new(),
        Some(k) => String::from_utf8(URL_SAFE.decode(k).unwrap_or_default()).unwrap_or_default(),
        None => return err(400, "bad path"),
    };
    match (method.as_str(), &ps[3..]) {
        ("POST", ["uploads"]) => {
            let id = format!("up{}", rand::rng().random::<u64>());
            s.uploads
                .write()
                .insert(id.clone(), (bucket, key, BTreeMap::new()));
            Json(json!({"uploadId": id, "expireAt": 0})).into_response()
        }
        ("PUT", ["uploads", id, n]) => {
            s.stats.upload_calls.fetch_add(1, Ordering::Relaxed);
            let n: u32 = n.parse().unwrap_or(0);
            let etag = qetag::of_bytes(&body);
            match s.uploads.write().get_mut(*id) {
                Some(u) => {
                    u.2.insert(n, body);
                    Json(json!({"etag": etag, "md5": ""})).into_response()
                }
                None => err(612, "no such upload"),
            }
        }
        ("POST", ["uploads", id]) => {
            let Some((b, k, parts)) = s.uploads.write().remove(*id) else {
                return err(612, "no such upload");
            };
            let req: Value = serde_json::from_slice(&body).unwrap_or_default();
            let mut all = Vec::new();
            for p in req["parts"].as_array().cloned().unwrap_or_default() {
                let n = p["partNumber"].as_u64().unwrap_or(0) as u32;
                match parts.get(&n) {
                    Some(d) => all.extend_from_slice(d),
                    None => return err(400, "missing part"),
                }
            }
            let data = Bytes::from(all);
            let hash = qetag::of_bytes(&data);
            s.put_typed(&b, &k, data, policy.file_type.unwrap_or(0));
            Json(json!({"hash": hash, "key": k})).into_response()
        }
        ("DELETE", ["uploads", id]) => {
            s.uploads.write().remove(*id);
            Json(json!({})).into_response()
        }
        _ => err(404, "unknown"),
    }
}

pub fn router(state: S) -> Router {
    Router::new()
        .route("/v4/query", get(v4_query))
        .route("/", post(form_upload))
        .route("/dl/{bucket}/{*key}", get(download))
        .route("/buckets/{*rest}", any(mp_or_manage))
        .fallback(manage)
        .with_state(state)
}

/// `/buckets/...` 既可能是分片上传（UpToken），也可能是 UC 修改备注（Qiniu 签名）。
async fn mp_or_manage(
    st: State<S>,
    method: Method,
    uri: Uri,
    path: Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let is_up = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|a| a.starts_with("UpToken "))
        .unwrap_or(false);
    if is_up {
        mp_router(st, method, path, headers, body).await
    } else {
        manage(st, method, uri, headers, body).await
    }
}

pub struct MockServer {
    pub state: S,
    pub base_url: String,
    handle: tokio::task::JoinHandle<()>,
}

impl MockServer {
    /// 在随机端口启动。
    pub async fn start(ak: &str, sk: &str) -> std::io::Result<Self> {
        Self::start_on(ak, sk, 0).await
    }

    pub async fn start_on(ak: &str, sk: &str, port: u16) -> std::io::Result<Self> {
        let state = MockState::new(ak, sk);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");
        *state.base_url.write() = base_url.clone();
        let app = router(state.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            state,
            base_url,
            handle,
        })
    }

    pub fn domain(&self, bucket: &str) -> String {
        format!("{}/dl/{bucket}", self.base_url)
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[allow(unused)]
fn _assert_query(_: Query<HashMap<String, String>>) {}
