//! 七牛 Kodo / S3 兼容存储的精简异步客户端。
//!
//! 全局共享一个 `reqwest::Client`（连接池复用），这是碎文件高吞吐的前提。

pub mod auth;
pub mod error;
mod kodo;
pub mod marker;
mod s3;
pub mod sigv4;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

pub use auth::Credentials;
pub use error::{ClientError, ErrorCode, Result};
use kodo_core::{ListPage, RemoteObject};

pub const DEFAULT_UC_URL: &str = "https://uc.qiniuapi.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Kodo,
    S3,
}

/// 连接配置（公有云、私有云或 S3 兼容端点）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    pub mode: Mode,
    /// Kodo 模式：UC 地址（私有云改成自己的 UC）。
    pub uc_url: String,
    /// S3 模式：端点，如 `https://s3.cn-east-1.qiniucs.com`。
    pub s3_endpoint: Option<String>,
    /// S3 模式：区域。
    pub s3_region: Option<String>,
    /// S3 模式：路径风格（MinIO 等需要）。
    pub s3_path_style: bool,
    /// 单请求超时（秒），对流式下载为“无数据”超时。
    pub timeout_secs: u64,
    /// 每个主机的空闲连接上限。
    pub pool_max_idle_per_host: usize,
    /// 传输（下载/上传数据）使用的独立连接池数量。
    ///
    /// 七牛的下载端点走 HTTP/2，单个连接池会把所有并发请求复用到一条 TCP 连接上，
    /// 受单连接拥塞窗口和服务端并发流上限约束，并发再高也快不起来。
    /// 分成多个连接池后请求轮流分配，每个池各有一条（或多条）连接。
    pub transfer_connections: usize,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            mode: Mode::Kodo,
            uc_url: DEFAULT_UC_URL.to_string(),
            s3_endpoint: None,
            s3_region: None,
            s3_path_style: false,
            timeout_secs: 60,
            pool_max_idle_per_host: 256,
            transfer_connections: DEFAULT_TRANSFER_CONNECTIONS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegionInfo {
    pub id: String,
    pub s3_id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BucketInfo {
    pub name: String,
    pub region: String,
    pub created_at: i64,
    pub remark: String,
    /// 0 自有 1 只读共享 2 读写共享
    pub perm: u8,
    pub private: bool,
}

/// 单桶解析出的服务地址。
#[derive(Debug, Clone, Default)]
pub struct BucketHosts {
    pub region: String,
    pub rs: String,
    pub rsf: String,
    pub up: String,
    pub io: String,
    pub s3: String,
    pub s3_region: String,
}

/// rs 批量操作。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BatchOp {
    Delete { key: String },
    Move { from: String, to: String },
    Copy { from: String, to: String },
    ChangeType { key: String, storage_class: u8 },
    Restore { key: String, days: u32 },
}

pub struct MultipartPart {
    pub number: u32,
    pub etag: String,
}

/// 传输连接池默认数量。实测（2026-12）七牛 S3 端点：1 个池 100 文件/秒，32 个池同并发下约 3 倍。
pub const DEFAULT_TRANSFER_CONNECTIONS: usize = 32;

struct Inner {
    cfg: ClientConfig,
    creds: Credentials,
    http: reqwest::Client,
    transfer: Vec<reqwest::Client>,
    next_transfer: AtomicUsize,
    hosts: Mutex<HashMap<String, BucketHosts>>,
}

#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    pub fn new(cfg: ClientConfig, creds: Credentials) -> Result<Self> {
        let build = || {
            reqwest::Client::builder()
                .user_agent(concat!("RustKodo/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(cfg.timeout_secs.max(5)))
                .pool_max_idle_per_host(cfg.pool_max_idle_per_host)
                .pool_idle_timeout(Duration::from_secs(90))
                .tcp_keepalive(Duration::from_secs(30))
                .tcp_nodelay(true)
                .build()
                .map_err(|e| ClientError::Invalid(e.to_string()))
        };
        let http = build()?;
        let transfer = (0..cfg.transfer_connections.clamp(1, 256))
            .map(|_| build())
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            inner: Arc::new(Inner {
                cfg,
                creds,
                http,
                transfer,
                next_transfer: AtomicUsize::new(0),
                hosts: Mutex::new(HashMap::new()),
            }),
        })
    }

    pub fn config(&self) -> &ClientConfig {
        &self.inner.cfg
    }

    pub fn credentials(&self) -> &Credentials {
        &self.inner.creds
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.inner.http
    }

    /// 传输数据用的连接池（轮流分配，避免所有请求挤在一条 HTTP/2 连接上）。
    pub fn transfer_http(&self) -> &reqwest::Client {
        let t = &self.inner.transfer;
        let i = self.inner.next_transfer.fetch_add(1, Ordering::Relaxed) % t.len();
        &t[i]
    }

    pub fn mode(&self) -> Mode {
        self.inner.cfg.mode
    }

    /// 验证凭据：能列出桶即有效。
    pub async fn verify(&self) -> Result<()> {
        self.list_buckets().await.map(|_| ())
    }

    pub async fn list_regions(&self) -> Result<Vec<RegionInfo>> {
        match self.mode() {
            Mode::Kodo => kodo::list_regions(self).await,
            Mode::S3 => Ok(vec![RegionInfo {
                id: self.s3_region(),
                s3_id: self.s3_region(),
                label: self.s3_region(),
            }]),
        }
    }

    pub async fn list_buckets(&self) -> Result<Vec<BucketInfo>> {
        match self.mode() {
            Mode::Kodo => kodo::list_buckets(self).await,
            Mode::S3 => s3::list_buckets(self).await,
        }
    }

    pub async fn create_bucket(&self, name: &str, region: &str) -> Result<()> {
        match self.mode() {
            Mode::Kodo => kodo::create_bucket(self, name, region).await,
            Mode::S3 => s3::create_bucket(self, name).await,
        }
    }

    pub async fn delete_bucket(&self, name: &str) -> Result<()> {
        match self.mode() {
            Mode::Kodo => kodo::delete_bucket(self, name).await,
            Mode::S3 => s3::delete_bucket(self, name).await,
        }
    }

    pub async fn update_bucket_remark(&self, name: &str, remark: &str) -> Result<()> {
        match self.mode() {
            Mode::Kodo => kodo::update_remark(self, name, remark).await,
            Mode::S3 => Err(ClientError::Unsupported("bucket remark")),
        }
    }

    /// 桶绑定的下载域名（CDN/源站），S3 模式为空。
    pub async fn bucket_domains(&self, bucket: &str) -> Result<Vec<String>> {
        match self.mode() {
            Mode::Kodo => kodo::domains(self, bucket).await,
            Mode::S3 => Ok(vec![]),
        }
    }

    /// 列举一页。`delimiter=true` 时按 `/` 折叠子目录。
    pub async fn list(
        &self,
        bucket: &str,
        prefix: &str,
        delimiter: bool,
        marker: Option<&str>,
        limit: u32,
    ) -> Result<ListPage> {
        match self.mode() {
            Mode::Kodo => kodo::list(self, bucket, prefix, delimiter, marker, limit).await,
            Mode::S3 => s3::list(self, bucket, prefix, delimiter, marker, limit).await,
        }
    }

    pub async fn stat(&self, bucket: &str, key: &str) -> Result<RemoteObject> {
        match self.mode() {
            Mode::Kodo => kodo::stat(self, bucket, key).await,
            Mode::S3 => s3::head(self, bucket, key).await,
        }
    }

    /// 生成下载地址。`domain` 形如 `https://cdn.example.com`；为空时走 S3 端点预签名。
    pub async fn download_url(
        &self,
        bucket: &str,
        key: &str,
        domain: Option<&str>,
        expires_secs: u64,
    ) -> Result<String> {
        if let Some(d) = domain.filter(|d| !d.is_empty()) {
            let d = if d.starts_with("http://") || d.starts_with("https://") {
                d.trim_end_matches('/').to_string()
            } else {
                format!("http://{}", d.trim_end_matches('/'))
            };
            let base = format!("{d}/{}", sigv4::encode_path(key));
            let deadline = auth::now_unix() + expires_secs as i64;
            return Ok(self.inner.creds.sign_private_url(&base, deadline));
        }
        let (endpoint, region) = self.s3_endpoint_for(bucket).await?;
        Ok(s3::presign_get(
            self,
            &endpoint,
            &region,
            bucket,
            key,
            expires_secs,
        ))
    }

    /// GET 下载，可带 Range（闭区间）。返回成功的响应体流。
    pub async fn get(&self, url: &str, range: Option<(u64, u64)>) -> Result<reqwest::Response> {
        let mut req = self.transfer_http().get(url);
        if let Some((a, b)) = range {
            req = req.header(reqwest::header::RANGE, format!("bytes={a}-{b}"));
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            if range.is_some() && status != 206 {
                return Err(ClientError::Invalid("服务器不支持 Range 请求".into()));
            }
            Ok(resp)
        } else {
            let body = resp.text().await.unwrap_or_default();
            Err(ClientError::from_status(status, &body))
        }
    }

    /// 小文件一次上传，返回 etag。
    pub async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        data: Bytes,
        storage_class: Option<u8>,
    ) -> Result<String> {
        match self.mode() {
            Mode::Kodo => kodo::form_upload(self, bucket, key, data, storage_class).await,
            Mode::S3 => s3::put_object(self, bucket, key, data).await,
        }
    }

    pub async fn multipart_init(
        &self,
        bucket: &str,
        key: &str,
        storage_class: Option<u8>,
    ) -> Result<String> {
        match self.mode() {
            Mode::Kodo => kodo::mp_init(self, bucket, key, storage_class).await,
            Mode::S3 => s3::mp_init(self, bucket, key).await,
        }
    }

    pub async fn multipart_upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        number: u32,
        data: Bytes,
    ) -> Result<String> {
        match self.mode() {
            Mode::Kodo => kodo::mp_part(self, bucket, key, upload_id, number, data).await,
            Mode::S3 => s3::mp_part(self, bucket, key, upload_id, number, data).await,
        }
    }

    pub async fn multipart_complete(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[MultipartPart],
    ) -> Result<String> {
        match self.mode() {
            Mode::Kodo => kodo::mp_complete(self, bucket, key, upload_id, parts).await,
            Mode::S3 => s3::mp_complete(self, bucket, key, upload_id, parts).await,
        }
    }

    pub async fn multipart_abort(&self, bucket: &str, key: &str, upload_id: &str) -> Result<()> {
        match self.mode() {
            Mode::Kodo => kodo::mp_abort(self, bucket, key, upload_id).await,
            Mode::S3 => s3::mp_abort(self, bucket, key, upload_id).await,
        }
    }

    /// 批量操作（同一个桶），返回与输入一一对应的结果。Kodo 每批最多 1000 条。
    pub async fn batch(&self, bucket: &str, ops: &[BatchOp]) -> Result<Vec<Result<()>>> {
        match self.mode() {
            Mode::Kodo => kodo::batch(self, bucket, ops).await,
            Mode::S3 => s3::batch(self, bucket, ops).await,
        }
    }

    // ---- 内部 ----

    fn s3_region(&self) -> String {
        self.inner
            .cfg
            .s3_region
            .clone()
            .unwrap_or_else(|| "us-east-1".into())
    }

    async fn s3_endpoint_for(&self, bucket: &str) -> Result<(String, String)> {
        match self.mode() {
            Mode::S3 => Ok((
                self.inner
                    .cfg
                    .s3_endpoint
                    .clone()
                    .ok_or_else(|| ClientError::Invalid("未配置 S3 端点".into()))?,
                self.s3_region(),
            )),
            Mode::Kodo => {
                let h = self.bucket_hosts(bucket).await?;
                if h.s3.is_empty() {
                    return Err(ClientError::Invalid(
                        "该区域没有 S3 端点，请为桶选择下载域名".into(),
                    ));
                }
                Ok((h.s3, h.s3_region))
            }
        }
    }

    pub async fn bucket_hosts(&self, bucket: &str) -> Result<BucketHosts> {
        if let Some(h) = self.inner.hosts.lock().get(bucket) {
            return Ok(h.clone());
        }
        let h = kodo::query_hosts(self, bucket).await?;
        self.inner
            .hosts
            .lock()
            .insert(bucket.to_string(), h.clone());
        Ok(h)
    }
}

pub(crate) fn now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}
