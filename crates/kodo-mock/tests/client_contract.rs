//! kodo-client 对 Mock Kodo 的契约测试。

use bytes::Bytes;
use kodo_client::{BatchOp, Client, ClientConfig, ClientError, Credentials, MultipartPart};
use kodo_mock::MockServer;

async fn setup() -> (MockServer, Client) {
    let m = MockServer::start("ak", "sk").await.unwrap();
    let cfg = ClientConfig {
        uc_url: m.base_url.clone(),
        ..Default::default()
    };
    let c = Client::new(cfg, Credentials::new("ak", "sk")).unwrap();
    (m, c)
}

#[tokio::test]
async fn buckets_and_auth() {
    let (m, c) = setup().await;
    m.state.create_bucket("b1");
    c.create_bucket("b2", "z0").await.unwrap();
    let names: Vec<String> = c
        .list_buckets()
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.name)
        .collect();
    assert_eq!(names, vec!["b1", "b2"]);
    c.update_bucket_remark("b2", "备注").await.unwrap();
    c.delete_bucket("b2").await.unwrap();
    assert_eq!(c.list_buckets().await.unwrap().len(), 1);
    assert!(!c.list_regions().await.unwrap().is_empty());

    let bad = Client::new(
        ClientConfig {
            uc_url: m.base_url.clone(),
            ..Default::default()
        },
        Credentials::new("ak", "wrong"),
    )
    .unwrap();
    assert!(matches!(bad.verify().await, Err(ClientError::Auth(_))));
}

#[tokio::test]
async fn list_with_delimiter_and_paging() {
    let (m, c) = setup().await;
    m.state.generate(
        "b",
        (0..25)
            .map(|i| (format!("p/d{}/f{i:02}", i % 3), 10))
            .chain([("p/top.txt".to_string(), 5)]),
    );
    let page = c.list("b", "p/", true, None, 1000).await.unwrap();
    assert_eq!(page.common_prefixes, vec!["p/d0/", "p/d1/", "p/d2/"]);
    assert_eq!(page.objects.len(), 1);
    assert!(page.next_marker.is_none());

    let mut marker = None;
    let mut total = 0;
    loop {
        let p = c
            .list("b", "p/d1/", false, marker.as_deref(), 3)
            .await
            .unwrap();
        total += p.objects.len();
        match p.next_marker {
            Some(n) => marker = Some(n),
            None => break,
        }
    }
    assert_eq!(total, 8);
}

#[tokio::test]
async fn download_with_range_and_stat() {
    let (m, c) = setup().await;
    m.state.put(
        "b",
        "目录/中文 文件.txt",
        Bytes::from_static(b"hello world"),
    );
    let st = c.stat("b", "目录/中文 文件.txt").await.unwrap();
    assert_eq!(st.size, 11);
    assert_eq!(st.etag, kodo_core::qetag::of_bytes(b"hello world"));
    let domain = c.bucket_domains("b").await.unwrap().remove(0);
    let url = c
        .download_url("b", "目录/中文 文件.txt", Some(&domain), 3600)
        .await
        .unwrap();
    let body = c.get(&url, None).await.unwrap().bytes().await.unwrap();
    assert_eq!(&body[..], b"hello world");
    let part = c
        .get(&url, Some((6, 10)))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&part[..], b"world");
    assert!(matches!(
        c.stat("b", "nope").await,
        Err(ClientError::NotFound)
    ));
}

#[tokio::test]
async fn uploads() {
    let (m, c) = setup().await;
    m.state.create_bucket("b");
    let h = c
        .put_object("b", "a/small.txt", Bytes::from_static(b"abc"), None)
        .await
        .unwrap();
    assert_eq!(h, kodo_core::qetag::of_bytes(b"abc"));

    let id = c.multipart_init("b", "a/big.bin", None).await.unwrap();
    let p1 = c
        .multipart_upload_part("b", "a/big.bin", &id, 1, Bytes::from(vec![1u8; 100]))
        .await
        .unwrap();
    let p2 = c
        .multipart_upload_part("b", "a/big.bin", &id, 2, Bytes::from(vec![2u8; 50]))
        .await
        .unwrap();
    c.multipart_complete(
        "b",
        "a/big.bin",
        &id,
        &[
            MultipartPart {
                number: 1,
                etag: p1,
            },
            MultipartPart {
                number: 2,
                etag: p2,
            },
        ],
    )
    .await
    .unwrap();
    let data = m.state.content("b", "a/big.bin").unwrap();
    assert_eq!(data.len(), 150);
    assert_eq!(data[120], 2);
}

#[tokio::test]
async fn batch_ops() {
    let (m, c) = setup().await;
    m.state.generate("b", (0..5).map(|i| (format!("k{i}"), 3)));
    let res = c
        .batch(
            "b",
            &[
                BatchOp::Delete { key: "k0".into() },
                BatchOp::Delete {
                    key: "missing".into(),
                },
                BatchOp::Move {
                    from: "k1".into(),
                    to: "moved/k1".into(),
                },
                BatchOp::Copy {
                    from: "k2".into(),
                    to: "copy/k2".into(),
                },
                BatchOp::ChangeType {
                    key: "k3".into(),
                    storage_class: 1,
                },
            ],
        )
        .await
        .unwrap();
    assert!(res[0].is_ok());
    assert!(matches!(res[1], Err(ClientError::NotFound)));
    assert!(res[2].is_ok() && res[3].is_ok() && res[4].is_ok());
    assert_eq!(m.state.object_count("b"), 5); // 5 - 1 删除 + 1 复制
    assert_eq!(c.stat("b", "k3").await.unwrap().storage_class, 1);
}
