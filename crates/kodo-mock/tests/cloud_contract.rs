//! S3 系平台的行为测试：自定义域名兜底、区域识别、复制不覆盖。

use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use kodo_client::{BatchOp, Client, ClientConfig, ClientError, Credentials, Mode, Provider};

type Log = Arc<Mutex<Vec<String>>>;
type Handler = fn(&Method, &str, &str) -> Response;

/// 启动一个只会按 `h` 应答的服务，记录收到的请求。
async fn serve(h: Handler) -> (String, Log) {
    let log: Log = Default::default();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let app = Router::new()
        .fallback(
            |State((h, log)): State<(Handler, Log)>, r: Request| async move {
                let (path, q) = (r.uri().path(), r.uri().query().unwrap_or(""));
                log.lock().unwrap().push(format!("{} {path}", r.method()));
                h(r.method(), path, q)
            },
        )
        .with_state((h, log.clone()));
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, log)
}

fn client(provider: Provider, endpoint: &str, f: impl FnOnce(&mut ClientConfig)) -> Client {
    let mut cfg = ClientConfig {
        mode: Mode::S3,
        provider,
        s3_endpoint: Some(endpoint.into()),
        s3_path_style: true,
        transfer_connections: 1,
        ..Default::default()
    };
    f(&mut cfg);
    Client::new(cfg, Credentials::new("ak", "sk")).unwrap()
}

const LISTING: &str =
    "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>a.txt</Key>\
    <Size>1</Size></Contents></ListBucketResult>";

fn forbidden(_: &Method, _: &str, _: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        "<Error><Code>PublicEndpointForbidden</Code><Message>use cname</Message></Error>",
    )
        .into_response()
}

#[tokio::test]
async fn aliyun_falls_back_to_custom_domain() {
    let (ep, public) = serve(forbidden).await;
    let (domain, custom) = serve(|_, _, _| LISTING.into_response()).await;

    // 没有绑定域名：给出处理办法
    let c = client(Provider::Aliyun, &ep, |_| {});
    let e = c.list("b", "", true, None, 10).await.unwrap_err();
    assert!(e.to_string().contains("绑定自定义域名"), "{e}");

    let c = client(Provider::Aliyun, &ep, |cfg| {
        cfg.bucket_domains.insert("b".into(), domain.clone());
    });
    for _ in 0..2 {
        let p = c.list("b", "", true, None, 10).await.unwrap();
        assert_eq!(p.objects[0].key, "a.txt");
    }
    // 域名地址里没有空间名；记住结果后不再试默认域名
    assert_eq!(*custom.lock().unwrap(), ["GET /", "GET /"]);
    assert_eq!(public.lock().unwrap().len(), 2);
    let url = c.download_url("b", "a.txt", None, 60).await.unwrap();
    assert!(url.starts_with(&format!("{domain}/a.txt?")), "{url}");
}

/// HEAD 的错误没有响应体，阿里云把同样的 XML 用 Base64 放在 x-oss-err 头里。
fn forbidden_head(m: &Method, p: &str, q: &str) -> Response {
    if m != Method::HEAD {
        return forbidden(m, p, q);
    }
    let xml = "<Error><Code>PublicEndpointForbidden</Code><Message>use cname</Message></Error>";
    let err = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, xml);
    (StatusCode::FORBIDDEN, [("x-oss-err", err)]).into_response()
}

#[tokio::test]
async fn aliyun_fallback_covers_head_download_and_domains() {
    let (ep, public) = serve(|m, p, q| match q {
        _ if p == "/" => "<ListAllMyBucketsResult><Buckets><Bucket><Name>b</Name>\
            <Location>oss-cn-hangzhou</Location><Region>cn-hangzhou</Region>\
            <CreationDate>2026-01-01T00:00:00.000Z</CreationDate></Bucket></Buckets>\
            </ListAllMyBucketsResult>"
            .into_response(),
        "cname=" | "cname" => "<ListCnameResult><Cname><Domain>a.example.com</Domain>\
            <Status>Enabled</Status></Cname></ListCnameResult>"
            .into_response(),
        _ => forbidden_head(m, p, q),
    })
    .await;
    let (domain, custom) = serve(|m, _, q| match *m {
        Method::HEAD => ([("content-length", "1")], "").into_response(),
        _ if q.starts_with("cname") => StatusCode::BAD_REQUEST.into_response(),
        _ => LISTING.into_response(),
    })
    .await;
    let new = || {
        client(Provider::Aliyun, &ep, |cfg| {
            cfg.bucket_domains.insert("b".into(), domain.clone());
        })
    };

    // 第一个请求就是 HEAD，也能改走自定义域名
    let c = new();
    c.stat("b", "a.txt").await.unwrap();
    assert_eq!(*custom.lock().unwrap(), ["HEAD /a.txt"]);
    // 查询绑定的域名是空间管理接口，仍走默认域名
    assert_eq!(c.bucket_domains("b").await.unwrap(), ["a.example.com"]);
    assert_eq!(public.lock().unwrap().last().unwrap(), "GET /b/");

    // 列举空间会缓存区域，但不能说明默认域名可用
    let c = new();
    c.list_buckets().await.unwrap();
    let url = c.download_url("b", "a.txt", None, 60).await.unwrap();
    assert!(url.starts_with(&format!("{domain}/a.txt?")), "{url}");

    // 重启后继续下载：没有列举过，第一个下载链接也要用自定义域名
    let url = new().download_url("b", "a.txt", None, 60).await.unwrap();
    assert!(url.starts_with(&format!("{domain}/a.txt?")), "{url}");
}

#[tokio::test]
async fn region_lookup_does_not_follow_redirects() {
    let (ep, log) = serve(|_, p, _| {
        if p == "/elsewhere" {
            return StatusCode::FORBIDDEN.into_response();
        }
        let h = [
            ("x-amz-bucket-region", "eu-west-1"),
            ("location", "/elsewhere"),
        ];
        (StatusCode::MOVED_PERMANENTLY, h).into_response()
    })
    .await;
    let c = client(Provider::Aws, &format!("{ep}/?{{region}}"), |_| {});
    let url = c.download_url("b", "k", None, 60).await.unwrap();
    assert!(url.contains("%2Feu-west-1%2Fs3%2F"), "{url}");
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn detects_bucket_region() {
    let (ep, _) = serve(|m, _, _| {
        assert_eq!(m, Method::HEAD);
        // 区域不对时 AWS 返回 301，但仍会给出真实区域
        (
            StatusCode::MOVED_PERMANENTLY,
            [("x-amz-bucket-region", "eu-west-1")],
        )
            .into_response()
    })
    .await;
    let c = client(Provider::Aws, &format!("{ep}/?{{region}}"), |_| {});
    let url = c.download_url("b", "k", None, 60).await.unwrap();
    assert!(url.contains("%2Feu-west-1%2Fs3%2F"), "{url}");
}

#[tokio::test]
async fn move_never_overwrites_or_loses_source() {
    // 目标存在：HEAD 返回 200
    let (ep, log) = serve(|_, _, _| StatusCode::OK.into_response()).await;
    let c = client(Provider::Aws, &ep, |_| {});
    let mv = BatchOp::Move {
        from: "a".into(),
        to: "b".into(),
    };
    let r = c.batch("bk", std::slice::from_ref(&mv)).await.unwrap();
    assert!(matches!(&r[0], Err(ClientError::Invalid(m)) if m.contains("目标已存在")));
    assert_eq!(*log.lock().unwrap(), ["HEAD /bk/b"]);

    // 复制返回 200 但响应体是错误：不能删除源文件
    let (ep, log) = serve(|m, _, _| match *m {
        Method::HEAD => StatusCode::NOT_FOUND.into_response(),
        _ => "<Error><Code>InternalError</Code><Message>x</Message></Error>".into_response(),
    })
    .await;
    let c = client(Provider::Aws, &ep, |_| {});
    assert!(c.batch("bk", &[mv]).await.unwrap()[0].is_err());
    assert_eq!(*log.lock().unwrap(), ["HEAD /bk/b", "PUT /bk/b"]);
}
