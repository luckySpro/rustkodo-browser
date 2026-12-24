//! S3 系接口：亚马逊 S3、阿里云 OSS、腾讯云 COS 以及其它 S3 兼容存储。
//!
//! 这些平台的接口路径和 XML 基本一致，差别在签名方式、自定义头前缀、列举版本和存储类型名称，
//! 这里统一用 `x-amz-` 头编写请求，发送时再按平台换成对应的前缀和签名。

use std::time::Duration;

use base64::Engine;
use bytes::Bytes;
use md5::{Digest, Md5};
use reqwest::Method;
use serde::Deserialize;

use crate::cos_sign::Cos;
use crate::error::{ClientError, Result};
use crate::oss_sign::{self, OssV4};
use crate::provider::Dialect;
use crate::sigv4::{encode_path, sha256_hex, SigV4};
use crate::{BatchOp, BucketInfo, Client, Credentials, MultipartPart, Provider};
use kodo_core::{ListPage, RemoteObject};

const UNSIGNED: &str = "UNSIGNED-PAYLOAD";
/// ListObjectsV2 下表示“从某个 key 之后开始”的内部游标前缀，与服务端返回的 token 区分。
const AFTER: &str = "@after:";
/// 超过该大小的对象用分片复制（阿里云单次复制上限 1 GB，其它平台 5 GB）。
const COPY_MULTIPART: u64 = 1024 * 1024 * 1024;
const COPY_PART: u64 = 512 * 1024 * 1024;

struct Target {
    scheme_host: String,
    host: String,
    path: String,
}

fn split_endpoint(endpoint: &str) -> (String, String) {
    let e = endpoint.trim().trim_end_matches('/');
    let (scheme, rest) = e.split_once("://").unwrap_or(("https", e));
    (scheme.to_string(), rest.to_string())
}

fn target(endpoint: &str, path_style: bool, bucket: &str, key: &str) -> Target {
    let (scheme, host) = split_endpoint(endpoint);
    let (host, path) = if bucket.is_empty() {
        (host, "/".into())
    } else if path_style {
        (host, format!("/{bucket}/{key}"))
    } else {
        (format!("{bucket}.{host}"), format!("/{key}"))
    };
    Target {
        scheme_host: format!("{scheme}://{host}"),
        host,
        path,
    }
}

/// 某个区域的端点：优先用户填写的（支持 `{region}` 占位），否则用平台自带的。
fn endpoint(c: &Client, region: &str) -> Result<String> {
    if let Some(e) = c
        .config()
        .s3_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        return Ok(e.replace("{region}", region));
    }
    c.provider()
        .endpoint(region)
        .ok_or_else(|| ClientError::Invalid("未配置 S3 端点".into()))
}

/// 列举空间等账号级接口的端点。
fn service_endpoint(c: &Client) -> Result<String> {
    let custom = c.config().s3_endpoint.as_deref().unwrap_or("").trim();
    if c.provider() == Provider::Tencent && custom.is_empty() {
        return Ok("https://service.cos.myqcloud.com".into());
    }
    endpoint(c, &c.s3_region())
}

fn path_style(c: &Client, bucket: &str) -> bool {
    c.config().s3_path_style
        // 空间名带点时，虚拟主机域名对不上 AWS 的通配符证书
        || (c.provider() == Provider::Aws && bucket.contains('.'))
        || matches!(c.provider(), Provider::Minio | Provider::Cloudflare)
}

fn cname_domain(c: &Client, bucket: &str) -> Option<String> {
    let d = c.config().bucket_domains.get(bucket)?.trim();
    (!d.is_empty()).then(|| {
        if d.contains("://") {
            d.to_string()
        } else {
            format!("http://{d}")
        }
    })
}

fn cname_only(c: &Client, bucket: &str) -> bool {
    c.inner.cname_only.lock().get(bucket) == Some(&true)
}

/// 空间所在区域。各家的签名或端点都依赖它，识别后缓存。
async fn bucket_region(c: &Client, bucket: &str) -> Result<String> {
    if let Some(r) = c.inner.regions.lock().get(bucket) {
        return Ok(r.clone());
    }
    let default = c.s3_region();
    let endpoint_fixed = c
        .config()
        .s3_endpoint
        .as_deref()
        .is_some_and(|e| !e.trim().is_empty() && !e.contains("{region}"));
    let region = if !c.provider().is_regional() || endpoint_fixed {
        default
    } else {
        match lookup_region(c, bucket, &default).await {
            Ok(Some(r)) => r,
            Ok(None) => default,
            Err(e) if e.is_retryable() => return Err(e),
            // 没有查询权限时按账号的默认区域访问
            Err(_) => default,
        }
    };
    c.inner
        .regions
        .lock()
        .insert(bucket.to_string(), region.clone());
    Ok(region)
}

async fn lookup_region(c: &Client, bucket: &str, default: &str) -> Result<Option<String>> {
    if c.provider() == Provider::Aws {
        // HeadBucket 无论成功、301 还是 403 都会带上空间的真实区域
        let resp = send_to(c, default, &req(Method::HEAD, bucket, "")).await?;
        return Ok(header(&resp, "x-amz-bucket-region"));
    }
    match fetch_buckets(c).await {
        Ok(list) => {
            let found = list.into_iter().find(|b| b.name == bucket);
            if let Some(r) = found.map(|b| b.region).filter(|r| !r.is_empty()) {
                return Ok(Some(r));
            }
        }
        Err(e) if e.is_retryable() => return Err(e),
        Err(_) => {}
    }
    let mut r = req(Method::GET, bucket, "");
    r.query.push(("location".into(), String::new()));
    let text = check(send_to(c, default, &r).await?).await?.text().await?;
    // <LocationConstraint>xx</LocationConstraint>，部分平台再套一层 <Location>
    let loc = text
        .rsplit_once("</Location")
        .and_then(|(head, _)| head.rsplit_once('>'))
        .map(|(_, v)| c.provider().normalize_region(v));
    Ok(loc.filter(|l| !l.is_empty()))
}

pub async fn presign_get(c: &Client, bucket: &str, key: &str, expires: u64) -> Result<String> {
    // 重启后续传时，下载链接可能是这个空间的第一个请求：先列举一次，确认默认域名能否使用
    if c.provider() == Provider::Aliyun
        && cname_domain(c, bucket).is_some()
        && !c.inner.cname_only.lock().contains_key(bucket)
    {
        match list(c, bucket, "", false, None, 1).await {
            Err(e) if e.is_retryable() => return Err(e),
            // 没有列举权限等错误不影响下载，由下载请求自己报告
            _ => {}
        }
    }
    if cname_only(c, bucket) {
        if let Some(d) = cname_domain(c, bucket) {
            return domain_url(c, &d, bucket, key, expires).await;
        }
    }
    let region = bucket_region(c, bucket).await?;
    let ep = endpoint(c, &region)?;
    let ps = path_style(c, bucket);
    if c.provider().dialect() == Dialect::Aws {
        return Ok(presign_v4(
            c.credentials(),
            &ep,
            &region,
            ps,
            bucket,
            key,
            expires,
        ));
    }
    let t = target(&ep, ps, bucket, key);
    Ok(presign_native(c, &t, &region, bucket, key, expires))
}

/// 经绑定域名下载。对象存储自己验签的平台带签名，其它平台（CloudFront、R2 公开域名等）直接访问。
pub async fn domain_url(
    c: &Client,
    domain: &str,
    bucket: &str,
    key: &str,
    expires: u64,
) -> Result<String> {
    let (scheme, host) = split_endpoint(domain);
    let t = Target {
        scheme_host: format!("{scheme}://{host}"),
        host,
        path: format!("/{key}"),
    };
    if !c.provider().signs_custom_domain() {
        return Ok(format!("{}{}", t.scheme_host, encode_path(&t.path)));
    }
    let region = bucket_region(c, bucket).await?;
    Ok(presign_native(c, &t, &region, bucket, key, expires))
}

fn presign_native(
    c: &Client,
    t: &Target,
    region: &str,
    bucket: &str,
    key: &str,
    expires: u64,
) -> String {
    let creds = c.credentials();
    let expires = expires.min(7 * 24 * 3600);
    let base = format!("{}{}", t.scheme_host, encode_path(&t.path));
    match c.provider().dialect() {
        Dialect::Aws => presign_target(creds, t, region, expires),
        Dialect::Oss => OssV4 {
            access_key: &creds.access_key,
            secret_key: &creds.secret_key,
            region,
        }
        .presign_get(&base, bucket, key, expires, crate::now()),
        Dialect::Cos => {
            let now = crate::auth::now_unix();
            let q = Cos {
                secret_id: &creds.access_key,
                secret_key: &creds.secret_key,
            }
            .presign_query(&t.path, &t.host, now - 60, now + expires as i64);
            format!("{base}?{q}")
        }
    }
}

fn presign_target(creds: &Credentials, t: &Target, region: &str, expires: u64) -> String {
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

pub fn presign_v4(
    creds: &Credentials,
    endpoint: &str,
    region: &str,
    path_style: bool,
    bucket: &str,
    key: &str,
    expires: u64,
) -> String {
    let t = target(endpoint, path_style, bucket, key);
    presign_target(creds, &t, region, expires)
}

struct Req<'a> {
    method: Method,
    bucket: &'a str,
    key: &'a str,
    query: Vec<(String, String)>,
    /// 用 `x-amz-` 前缀书写，发送时按平台替换
    headers: Vec<(String, String)>,
    body: Bytes,
    sign_body: bool,
    /// 传输文件数据：用独立的传输连接池
    data: bool,
    /// 空间管理接口：自定义域名不提供，始终走默认域名
    manage: bool,
}

/// 发送到空间所在区域，非 2xx 转成错误。
async fn send(c: &Client, r: Req<'_>) -> Result<reqwest::Response> {
    let region = bucket_region(c, r.bucket).await?;
    match check(send_to(c, &region, &r).await?).await {
        // 2025-03-20 之后开通的阿里云账号，中国内地空间不能用默认公网域名读写数据
        Err(ClientError::Http { message, .. } | ClientError::Auth(message))
            if !r.manage && message.contains("PublicEndpointForbidden") =>
        {
            if cname_domain(c, r.bucket).is_none() {
                return Err(ClientError::Invalid(format!(
                    "阿里云不允许这个账号用默认公网域名访问空间 {b}：请先在 OSS 控制台给空间绑定自定义域名，\
                     再在“文件”里为该空间设置“下载域名”",
                    b = r.bucket
                )));
            }
            c.inner.cname_only.lock().insert(r.bucket.to_string(), true);
            check(send_to(c, &region, &r).await?).await
        }
        other => {
            // 收到明确答复，说明默认域名可用
            let answered = !matches!(&other, Err(e) if e.is_retryable());
            if c.provider() == Provider::Aliyun && !r.manage && answered {
                let mut seen = c.inner.cname_only.lock();
                if !seen.contains_key(r.bucket) {
                    seen.insert(r.bucket.to_string(), false);
                }
            }
            other
        }
    }
}

async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        Ok(resp)
    } else {
        // HEAD 没有响应体，阿里云把错误 XML 用 Base64 放在这个头里
        let head_error = header(&resp, "x-oss-err")
            .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok())
            .map(|v| String::from_utf8_lossy(&v).into_owned());
        let mut text = resp.text().await.unwrap_or_default();
        if text.is_empty() {
            text = head_error.unwrap_or_default();
        }
        Err(ClientError::from_status(status, &text))
    }
}

async fn send_to(c: &Client, region: &str, r: &Req<'_>) -> Result<reqwest::Response> {
    let dialect = c.provider().dialect();
    let creds = c.credentials();
    let cname = (!r.manage && cname_only(c, r.bucket))
        .then(|| cname_domain(c, r.bucket))
        .flatten();
    let t = match cname {
        Some(d) => {
            let (scheme, host) = split_endpoint(&d);
            Target {
                scheme_host: format!("{scheme}://{host}"),
                host,
                path: format!("/{}", r.key),
            }
        }
        None => {
            let ep = if r.bucket.is_empty() {
                service_endpoint(c)?
            } else {
                endpoint(c, region)?
            };
            target(&ep, path_style(c, r.bucket), r.bucket, r.key)
        }
    };
    let headers: Vec<(String, String)> = r
        .headers
        .iter()
        .map(|(k, v)| {
            let k = match k.strip_prefix("x-amz-") {
                Some(rest) => format!("{}{rest}", dialect.header_prefix()),
                None => k.clone(),
            };
            (k, v.trim().to_string())
        })
        .collect();
    let auth: Vec<(String, String)> = match dialect {
        Dialect::Aws => {
            let payload = if r.sign_body {
                sha256_hex(&r.body)
            } else {
                UNSIGNED.to_string()
            };
            let s = SigV4 {
                access_key: &creds.access_key,
                secret_key: &creds.secret_key,
                region,
                service: "s3",
            }
            .sign(
                r.method.as_str(),
                &t.host,
                &t.path,
                &r.query,
                &headers,
                &payload,
                crate::now(),
            );
            vec![
                ("authorization".into(), s.authorization),
                ("x-amz-date".into(), s.amz_date),
                ("x-amz-content-sha256".into(), s.content_sha256),
            ]
        }
        Dialect::Oss => OssV4 {
            access_key: &creds.access_key,
            secret_key: &creds.secret_key,
            region,
        }
        .sign(
            r.method.as_str(),
            r.bucket,
            r.key,
            &r.query,
            &headers,
            crate::now(),
        ),
        Dialect::Cos => {
            let now = crate::auth::now_unix();
            let mut signed = headers.clone();
            signed.push(("host".into(), t.host.clone()));
            vec![(
                "authorization".into(),
                Cos {
                    secret_id: &creds.access_key,
                    secret_key: &creds.secret_key,
                }
                .authorization(
                    r.method.as_str(),
                    &t.path,
                    &r.query,
                    &signed,
                    now - 60,
                    now + 3600,
                ),
            )]
        }
    };
    let mut url = format!("{}{}", t.scheme_host, encode_path(&t.path));
    if !r.query.is_empty() {
        url.push('?');
        url.push_str(&oss_sign::query_string(&r.query));
    }
    let http = if r.data { c.transfer_http() } else { c.http() };
    let mut rb = http.request(r.method.clone(), url);
    for (k, v) in auth.iter().chain(&headers) {
        rb = rb.header(k, v);
    }
    // 空的 PUT/POST 也要带 Content-Length: 0，否则部分平台返回 411
    if r.body.is_empty() && matches!(r.method, Method::PUT | Method::POST) {
        rb = rb.header(reqwest::header::CONTENT_LENGTH, "0");
    }
    Ok(rb.body(r.body.clone()).send().await?)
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
        data: false,
        manage: false,
    }
}

fn header(resp: &reqwest::Response, k: &str) -> Option<String> {
    resp.headers()
        .get(k)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .map(String::from)
}

fn etag(resp: &reqwest::Response) -> String {
    header(resp, "etag").unwrap_or_default()
}

fn xml<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T> {
    quick_xml::de::from_str(text).map_err(|e| ClientError::Decode(e.to_string()))
}

/// 复制、合并分片可能返回 200，但响应体里是错误。
async fn xml_or_error(resp: reqwest::Response) -> Result<String> {
    let text = resp.text().await?;
    if text.contains("<Error>") {
        return Err(ClientError::from_status(500, &text));
    }
    Ok(text)
}

fn content_type(key: &str) -> Option<String> {
    if key.ends_with('/') {
        return None;
    }
    mime_guess::from_path(key).first_raw().map(String::from)
}

fn class_name(c: &Client, code: u8) -> Result<&'static str> {
    c.provider()
        .storage_class_name(code)
        .ok_or(ClientError::Unsupported("该平台没有这种存储类型"))
}

/// 上传用的头：内容类型与存储类型（标准类型不写，沿用空间默认值）。
fn upload_headers(c: &Client, key: &str, class: Option<u8>) -> Result<Vec<(String, String)>> {
    let mut h = Vec::new();
    if let Some(ct) = content_type(key) {
        h.push(("content-type".to_string(), ct));
    }
    if let Some(code) = class.filter(|v| *v != 0) {
        h.push((
            "x-amz-storage-class".to_string(),
            class_name(c, code)?.to_string(),
        ));
    }
    Ok(h)
}

// ---------------------------------------------------------------- 空间

pub async fn list_buckets(c: &Client) -> Result<Vec<BucketInfo>> {
    if !c.config().buckets.is_empty() {
        // 子账号只能访问指定空间：逐个验证能否列举，全部失败才报错
        let (mut out, mut err) = (Vec::new(), None);
        for name in &c.config().buckets {
            match list(c, name, "", true, None, 1).await {
                Ok(_) => out.push(BucketInfo {
                    region: bucket_region(c, name).await.unwrap_or_default(),
                    name: name.clone(),
                    created_at: 0,
                    remark: String::new(),
                    perm: 0,
                    private: true,
                }),
                Err(e) => err = Some(e),
            }
        }
        return match err {
            Some(e) if out.is_empty() => Err(e),
            _ => Ok(out),
        };
    }
    let list = fetch_buckets(c).await?;
    let mut cache = c.inner.regions.lock();
    for b in list.iter().filter(|b| !b.region.is_empty()) {
        cache.insert(b.name.clone(), b.region.clone());
    }
    drop(cache);
    let fallback = c.s3_region();
    Ok(list
        .into_iter()
        .map(|mut b| {
            if b.region.is_empty() && !c.provider().is_regional() {
                b.region = fallback.clone();
            }
            b
        })
        .collect())
}

/// 列举全部空间；平台没有返回区域时 `region` 为空。
async fn fetch_buckets(c: &Client) -> Result<Vec<BucketInfo>> {
    #[derive(Deserialize)]
    struct R {
        #[serde(rename = "Buckets", default)]
        buckets: Option<Bs>,
        #[serde(rename = "ContinuationToken", default)]
        token: Option<String>,
        #[serde(rename = "NextMarker", default)]
        next: Option<String>,
        #[serde(rename = "IsTruncated", default)]
        truncated: Option<String>,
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
        #[serde(rename = "Location", default)]
        location: Option<String>,
        #[serde(rename = "BucketRegion", default)]
        region: Option<String>,
        #[serde(rename = "CreationDate", default)]
        created: String,
    }
    let p = c.provider();
    let region = c.s3_region();
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut r = req(Method::GET, "", "");
        match p {
            Provider::Aws => r.query.push(("max-buckets".into(), "1000".into())),
            Provider::Aliyun => r.query.push(("max-keys".into(), "1000".into())),
            _ => {}
        }
        if let Some(m) = &cursor {
            let k = if p == Provider::Aws {
                "continuation-token"
            } else {
                "marker"
            };
            r.query.push((k.into(), m.clone()));
        }
        let text = check(send_to(c, &region, &r).await?).await?.text().await?;
        let page: R = xml(&text)?;
        for b in page.buckets.map(|b| b.bucket).unwrap_or_default() {
            // 谷歌等平台的 Location 不是签名用的区域
            let loc = b.region.or(b.location).filter(|_| p.is_regional());
            out.push(BucketInfo {
                region: loc.map(|l| p.normalize_region(&l)).unwrap_or_default(),
                name: b.name,
                created_at: parse_rfc3339(&b.created) / 1000,
                remark: String::new(),
                perm: 0,
                private: true,
            });
        }
        let next = match p {
            Provider::Aws => page.token,
            Provider::Aliyun | Provider::Tencent if page.truncated.as_deref() == Some("true") => {
                page.next
            }
            _ => None,
        }
        .filter(|n| !n.is_empty());
        if next.is_none() || next == cursor {
            return Ok(out);
        }
        cursor = next;
    }
}

pub async fn create_bucket(c: &Client, name: &str, region: &str) -> Result<()> {
    let p = c.provider();
    let region = if region.is_empty() {
        c.s3_region()
    } else {
        region.to_string()
    };
    let mut name = name.to_string();
    // 腾讯云的空间名必须以 -APPID 结尾，从已有空间推断
    if p == Provider::Tencent && appid(&name).is_none() {
        let known = fetch_buckets(c).await.unwrap_or_default();
        match known.iter().find_map(|b| appid(&b.name)) {
            Some(id) => name = format!("{name}-{id}"),
            None => {
                return Err(ClientError::Invalid(
                    "腾讯云的空间名需要以 -APPID 结尾，例如 photos-1250000000".into(),
                ))
            }
        }
    }
    let mut r = req(Method::PUT, &name, "");
    if p.needs_location_constraint(&region) {
        r.body = Bytes::from(format!(
            "<CreateBucketConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
             <LocationConstraint>{region}</LocationConstraint></CreateBucketConfiguration>"
        ));
    }
    check(send_to(c, &region, &r).await?).await?;
    c.inner.regions.lock().insert(name, region);
    Ok(())
}

fn appid(bucket: &str) -> Option<&str> {
    let id = bucket.rsplit_once('-')?.1;
    (id.len() >= 8 && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

pub async fn delete_bucket(c: &Client, name: &str) -> Result<()> {
    let mut r = req(Method::DELETE, name, "");
    r.manage = true;
    send(c, r).await?;
    c.inner.regions.lock().remove(name);
    Ok(())
}

/// 空间绑定的自定义域名。没有查询权限时返回空列表。
pub async fn domains(c: &Client, bucket: &str) -> Result<Vec<String>> {
    let sub = match c.provider() {
        Provider::Aliyun => "cname",
        Provider::Tencent => "domain",
        _ => return Ok(vec![]),
    };
    #[derive(Deserialize)]
    struct R {
        #[serde(rename = "Cname", default)]
        cname: Vec<D>,
        #[serde(rename = "DomainRule", default)]
        rule: Vec<D>,
    }
    #[derive(Deserialize)]
    struct D {
        #[serde(alias = "Domain", alias = "Name")]
        domain: String,
        #[serde(rename = "Status", default)]
        status: String,
    }
    let mut r = req(Method::GET, bucket, "");
    r.manage = true;
    r.query.push((sub.into(), String::new()));
    let text = match send(c, r).await {
        Ok(r) => r.text().await?,
        Err(ClientError::Auth(_) | ClientError::NotFound) => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let r: R = xml(&text)?;
    Ok(r.cname
        .into_iter()
        .chain(r.rule)
        .filter(|d| !d.status.eq_ignore_ascii_case("disabled"))
        .map(|d| d.domain)
        .collect())
}

// ---------------------------------------------------------------- 对象

/// 从 `key` 之后（不含）开始列举的游标。
pub fn marker_after(c: &Client, key: &str) -> String {
    if c.provider().list_v1() {
        key.to_string()
    } else {
        format!("{AFTER}{key}")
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
    let p = c.provider();
    let v1 = p.list_v1();
    let encoded = p.url_encoded_listing();
    let mut r = req(Method::GET, bucket, "");
    let mut q = |k: &str, v: &str| r.query.push((k.into(), v.into()));
    if !v1 {
        q("list-type", "2");
    }
    q("prefix", prefix);
    q("max-keys", &limit.clamp(1, 1000).to_string());
    if delimiter {
        q("delimiter", "/");
    }
    if encoded {
        q("encoding-type", "url");
    }
    if let Some(m) = marker.filter(|m| !m.is_empty()) {
        if v1 {
            q("marker", m);
        } else if let Some(after) = m.strip_prefix(AFTER) {
            q("start-after", after);
        } else {
            q("continuation-token", m);
        }
    }
    let text = send(c, r).await?.text().await?;
    #[derive(Deserialize)]
    struct R {
        #[serde(rename = "Contents", default)]
        contents: Vec<Obj>,
        #[serde(rename = "CommonPrefixes", default)]
        prefixes: Vec<P>,
        #[serde(rename = "NextContinuationToken", default)]
        token: Option<String>,
        #[serde(rename = "NextMarker", default)]
        next: Option<String>,
        #[serde(rename = "IsTruncated", default)]
        truncated: Option<String>,
        #[serde(rename = "EncodingType", default)]
        encoding: Option<String>,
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
    let encoded = encoded && r.encoding.as_deref() == Some("url");
    let decode = |s: String| -> String {
        if !encoded {
            return s;
        }
        // AWS 把空格编码成 +，加号本身是 %2B
        let s = if p == Provider::Aws {
            s.replace('+', "%20")
        } else {
            s
        };
        percent_encoding::percent_decode_str(&s)
            .decode_utf8_lossy()
            .into_owned()
    };
    let objects: Vec<RemoteObject> = r
        .contents
        .into_iter()
        .map(|o| RemoteObject {
            key: decode(o.key),
            size: o.size,
            etag: o.etag.trim_matches('"').to_string(),
            mtime_ms: parse_rfc3339(&o.last_modified),
            mime: None,
            storage_class: p.storage_class_code(&o.storage_class),
        })
        .collect();
    let common_prefixes: Vec<String> = r.prefixes.into_iter().map(|p| decode(p.prefix)).collect();
    let next_marker = if r.truncated.as_deref() != Some("true") {
        None
    } else if v1 {
        // 旧版接口只在带 delimiter 时保证返回 NextMarker，缺失时用本页最后一项
        let last = objects.last().map(|o| o.key.clone());
        r.next
            .map(decode)
            .filter(|n| !n.is_empty())
            .or(last.max(common_prefixes.last().cloned()))
    } else {
        r.token
    };
    Ok(ListPage {
        objects,
        common_prefixes,
        next_marker,
    })
}

fn parse_rfc3339(s: &str) -> i64 {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
        .unwrap_or(0)
}

struct Head {
    obj: RemoteObject,
    /// 平台原始的存储类型名
    class: String,
    /// 分片复制、改写自身时需要重新带上的头（内容类型、缓存策略、自定义元数据）
    meta: Vec<(String, String)>,
}

async fn head_full(c: &Client, bucket: &str, key: &str) -> Result<Head> {
    let resp = send(c, req(Method::HEAD, bucket, key)).await?;
    let get = |k: &str| header(&resp, k).unwrap_or_default();
    let prefix = c.provider().dialect().header_prefix();
    let class = get(&format!("{prefix}storage-class"));
    let user = format!("{prefix}meta-");
    let meta = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| {
            let k = k.as_str();
            let v = v.to_str().ok()?.to_string();
            if let Some(name) = k.strip_prefix(&user) {
                return Some((format!("x-amz-meta-{name}"), v));
            }
            matches!(
                k,
                "content-type"
                    | "cache-control"
                    | "content-disposition"
                    | "content-encoding"
                    | "content-language"
                    | "expires"
            )
            .then(|| (k.to_string(), v))
        })
        .collect();
    Ok(Head {
        obj: RemoteObject {
            key: key.to_string(),
            size: get("content-length").parse().unwrap_or(0),
            etag: get("etag").trim_matches('"').to_string(),
            mtime_ms: time::OffsetDateTime::parse(
                &get("last-modified"),
                &time::format_description::well_known::Rfc2822,
            )
            .map(|t| t.unix_timestamp() * 1000)
            .unwrap_or(0),
            mime: header(&resp, "content-type"),
            storage_class: c.provider().storage_class_code(&class),
        },
        class,
        meta,
    })
}

pub async fn head(c: &Client, bucket: &str, key: &str) -> Result<RemoteObject> {
    head_full(c, bucket, key).await.map(|h| h.obj)
}

pub async fn put_object(
    c: &Client,
    bucket: &str,
    key: &str,
    data: Bytes,
    class: Option<u8>,
) -> Result<String> {
    let mut r = req(Method::PUT, bucket, key);
    r.headers = upload_headers(c, key, class)?;
    r.body = data;
    r.sign_body = false;
    r.data = true;
    let resp = send(c, r).await?;
    Ok(etag(&resp).trim_matches('"').to_string())
}

pub async fn mp_init(c: &Client, bucket: &str, key: &str, class: Option<u8>) -> Result<String> {
    let headers = upload_headers(c, key, class)?;
    mp_init_with(c, bucket, key, headers).await
}

async fn mp_init_with(
    c: &Client,
    bucket: &str,
    key: &str,
    headers: Vec<(String, String)>,
) -> Result<String> {
    let mut r = req(Method::POST, bucket, key);
    r.query.push(("uploads".into(), String::new()));
    r.headers = headers;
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
    r.data = true;
    Ok(etag(&send(c, r).await?))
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
    r.headers
        .push(("content-type".into(), "application/xml".into()));
    r.body = Bytes::from(body);
    let text = xml_or_error(send(c, r).await?).await?;
    Ok(etag_of(&text))
}

fn etag_of(text: &str) -> String {
    #[derive(Deserialize)]
    struct R {
        #[serde(rename = "ETag", default)]
        etag: String,
    }
    xml::<R>(text)
        .map(|r| r.etag.trim_matches('"').to_string())
        .unwrap_or_default()
}

pub async fn mp_abort(c: &Client, bucket: &str, key: &str, upload_id: &str) -> Result<()> {
    let mut r = req(Method::DELETE, bucket, key);
    r.query.push(("uploadId".into(), upload_id.into()));
    send(c, r).await.map(|_| ())
}

// ---------------------------------------------------------------- 复制、删除、存储类型

async fn copy_source(c: &Client, bucket: &str, key: &str) -> Result<String> {
    // 腾讯云要求写源空间的完整域名
    if c.provider() == Provider::Tencent {
        let region = bucket_region(c, bucket).await?;
        return Ok(format!(
            "{bucket}.cos.{region}.myqcloud.com/{}",
            encode_path(key)
        ));
    }
    Ok(format!("/{bucket}/{}", encode_path(key)))
}

async fn copy_simple(
    c: &Client,
    bucket: &str,
    from: &str,
    to: &str,
    headers: Vec<(String, String)>,
) -> Result<()> {
    let mut r = req(Method::PUT, bucket, to);
    r.headers = headers;
    r.headers.push((
        "x-amz-copy-source".into(),
        copy_source(c, bucket, from).await?,
    ));
    xml_or_error(send(c, r).await?).await.map(|_| ())
}

async fn copy_multipart(
    c: &Client,
    bucket: &str,
    to: &str,
    src: &Head,
    class: Option<&str>,
) -> Result<()> {
    use futures::stream::{self, StreamExt, TryStreamExt};
    let mut headers = src.meta.clone();
    if let Some(cl) = class.or(Some(src.class.as_str()).filter(|s| !s.is_empty())) {
        headers.push(("x-amz-storage-class".into(), cl.to_string()));
    }
    let id = mp_init_with(c, bucket, to, headers).await?;
    let source = copy_source(c, bucket, &src.obj.key).await?;
    let size = src.obj.size;
    let (id_ref, source) = (&id, &source);
    let parts: Result<Vec<MultipartPart>> = stream::iter(0..size.div_ceil(COPY_PART))
        .map(|i| async move {
            let a = i * COPY_PART;
            let b = (a + COPY_PART).min(size) - 1;
            let mut attempt = 0;
            loop {
                let mut r = req(Method::PUT, bucket, to);
                r.query.push(("partNumber".into(), (i + 1).to_string()));
                r.query.push(("uploadId".into(), id_ref.clone()));
                r.headers.push(("x-amz-copy-source".into(), source.clone()));
                r.headers
                    .push(("x-amz-copy-source-range".into(), format!("bytes={a}-{b}")));
                let res = match send(c, r).await {
                    Ok(resp) => xml_or_error(resp).await,
                    Err(e) => Err(e),
                };
                match res {
                    Ok(text) => {
                        return Ok(MultipartPart {
                            number: i as u32 + 1,
                            etag: format!("\"{}\"", etag_of(&text)),
                        })
                    }
                    Err(e) if e.is_retryable() && attempt < 4 => {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(500 << attempt)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        })
        .buffered(4)
        .try_collect()
        .await;
    let done = match parts {
        Ok(p) => mp_complete(c, bucket, to, &id, &p).await.map(|_| ()),
        Err(e) => Err(e),
    };
    if done.is_err() {
        let _ = mp_abort(c, bucket, to, &id).await;
    }
    done
}

/// 复制到新 key。目标已存在时报错，不覆盖（与七牛模式一致）。
async fn copy(c: &Client, bucket: &str, from: &str, to: &str) -> Result<()> {
    match head(c, bucket, to).await {
        Ok(_) => return Err(ClientError::Invalid(format!("目标已存在: {to}"))),
        Err(ClientError::NotFound) => {}
        Err(e) => return Err(e),
    }
    match copy_simple(c, bucket, from, to, vec![]).await {
        // 超过单次复制上限的大文件改用分片复制
        Err(e @ ClientError::Http { status: 400, .. }) => {
            let src = head_full(c, bucket, from).await?;
            if src.obj.size < COPY_MULTIPART {
                return Err(e);
            }
            copy_multipart(c, bucket, to, &src, None).await
        }
        r => r,
    }
}

async fn change_type(c: &Client, bucket: &str, key: &str, code: u8) -> Result<()> {
    let name = class_name(c, code)?;
    let src = head_full(c, bucket, key).await?;
    // 腾讯云多 AZ 空间只能用 MAZ_ 开头的类型
    let name = if c.provider() == Provider::Tencent && src.class.starts_with("MAZ_") {
        format!("MAZ_{name}")
    } else {
        name.to_string()
    };
    if src.class.eq_ignore_ascii_case(&name) || (code == 0 && src.class.is_empty()) {
        return Ok(());
    }
    if src.obj.size > COPY_MULTIPART {
        return copy_multipart(c, bucket, key, &src, Some(&name)).await;
    }
    let mut headers = vec![("x-amz-storage-class".to_string(), name)];
    if c.provider() == Provider::Tencent {
        // 腾讯云复制到自身时必须用 Replaced，元数据要重新带上
        headers.extend(src.meta);
        headers.push(("x-amz-metadata-directive".into(), "Replaced".into()));
    }
    copy_simple(c, bucket, key, key, headers).await
}

async fn restore(c: &Client, bucket: &str, key: &str, days: u32) -> Result<()> {
    let tier = match c.provider() {
        Provider::Aws => "<GlacierJobParameters><Tier>Standard</Tier></GlacierJobParameters>",
        Provider::Tencent => "<CASJobParameters><Tier>Standard</Tier></CASJobParameters>",
        _ => "",
    };
    let mut r = req(Method::POST, bucket, key);
    r.query.push(("restore".into(), String::new()));
    r.headers
        .push(("content-type".into(), "application/xml".into()));
    r.body = Bytes::from(format!(
        "<RestoreRequest><Days>{days}</Days>{tier}</RestoreRequest>"
    ));
    match send(c, r).await {
        Ok(_) => Ok(()),
        // 已经在解冻中
        Err(ClientError::Http { status: 409, .. }) => Ok(()),
        Err(e) => Err(e),
    }
}

async fn delete(c: &Client, bucket: &str, key: &str) -> Result<()> {
    match send(c, req(Method::DELETE, bucket, key)).await {
        Ok(_) | Err(ClientError::NotFound) => Ok(()),
        Err(e) => Err(e),
    }
}

/// 一次删除最多 1000 个，返回与输入一一对应的结果。
async fn delete_many(c: &Client, bucket: &str, keys: &[&str]) -> Result<Vec<Result<()>>> {
    let mut body = String::from("<Delete><Quiet>true</Quiet>");
    for k in keys {
        body.push_str("<Object><Key>");
        body.push_str(&quick_xml::escape::escape(*k));
        body.push_str("</Key></Object>");
    }
    body.push_str("</Delete>");
    let mut r = req(Method::POST, bucket, "");
    r.query.push(("delete".into(), String::new()));
    r.headers
        .push(("content-type".into(), "application/xml".into()));
    r.headers.push((
        "content-md5".into(),
        base64::engine::general_purpose::STANDARD.encode(Md5::digest(body.as_bytes())),
    ));
    r.body = Bytes::from(body);
    let text = send(c, r).await?.text().await?;
    #[derive(Deserialize, Default)]
    struct R {
        #[serde(rename = "Error", default)]
        errors: Vec<E>,
    }
    #[derive(Deserialize)]
    struct E {
        #[serde(rename = "Key", default)]
        key: String,
        #[serde(rename = "Code", default)]
        code: String,
        #[serde(rename = "Message", default)]
        message: String,
    }
    // 全部成功时有的平台返回空响应体
    let res: R = if text.trim().is_empty() {
        R::default()
    } else {
        xml(&text)?
    };
    Ok(keys
        .iter()
        .map(|k| match res.errors.iter().find(|e| e.key == **k) {
            Some(e) if e.code != "NoSuchKey" => {
                Err(ClientError::Invalid(format!("{}: {}", e.code, e.message)))
            }
            _ => Ok(()),
        })
        .collect())
}

pub async fn batch(c: &Client, bucket: &str, ops: &[BatchOp]) -> Result<Vec<Result<()>>> {
    use futures::stream::{self, StreamExt};
    if c.provider().multi_delete() {
        let keys: Option<Vec<&str>> = ops
            .iter()
            .map(|o| match o {
                // 首尾空白和控制字符在 XML 里不可靠，这类 key 走逐个删除
                BatchOp::Delete { key }
                    if key.trim() == key && !key.chars().any(char::is_control) =>
                {
                    Some(key.as_str())
                }
                _ => None,
            })
            .collect();
        if let Some(keys) = keys {
            let mut out = Vec::with_capacity(keys.len());
            for chunk in keys.chunks(1000) {
                out.extend(delete_many(c, bucket, chunk).await?);
            }
            return Ok(out);
        }
    }
    Ok(stream::iter(ops.iter().cloned())
        .map(|op| async move {
            match op {
                BatchOp::Delete { key } => delete(c, bucket, &key).await,
                BatchOp::Copy { from, to } => copy(c, bucket, &from, &to).await,
                // 移到自身时什么都不做，避免复制后把自己删掉
                BatchOp::Move { from, to } if from == to => Ok(()),
                BatchOp::Move { from, to } => {
                    copy(c, bucket, &from, &to).await?;
                    delete(c, bucket, &from).await
                }
                BatchOp::ChangeType { key, storage_class } => {
                    change_type(c, bucket, &key, storage_class).await
                }
                BatchOp::Restore { key, days } => restore(c, bucket, &key, days).await,
            }
        })
        .buffered(32)
        .collect()
        .await)
}
