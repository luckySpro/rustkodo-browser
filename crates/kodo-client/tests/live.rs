//! 对真实账号（或本地 S3 服务）的契约测试，默认不运行。
//!
//! 只会在指定空间的 `bucketferry-live-test/` 目录下写入，结束时删除自己写的文件。
//!
//! ```sh
//! LIVE_PROVIDER=aliyun LIVE_AK=... LIVE_SK=... LIVE_REGION=cn-hangzhou LIVE_BUCKET=my-test \
//!   cargo test -p kodo-client --test live -- --ignored --nocapture
//! ```

use bytes::Bytes;
use kodo_client::{
    BatchOp, Client, ClientConfig, ClientError, Credentials, Mode, MultipartPart, Provider,
};

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

async fn list_all(c: &Client, b: &str, prefix: &str, page: u32) -> Vec<String> {
    let (mut out, mut marker) = (Vec::new(), None::<String>);
    loop {
        let p = c
            .list(b, prefix, false, marker.as_deref(), page)
            .await
            .unwrap();
        out.extend(p.objects.into_iter().map(|o| o.key));
        match p.next_marker {
            Some(m) => marker = Some(m),
            None => return out,
        }
    }
}

async fn fetch(c: &Client, b: &str, key: &str, range: Option<(u64, u64)>) -> Bytes {
    let url = c.download_url(b, key, None, 600).await.unwrap();
    c.get(&url, range).await.unwrap().bytes().await.unwrap()
}

#[tokio::test]
#[ignore = "需要真实账号，见文件头"]
async fn full_contract() {
    let provider: Provider = env("LIVE_PROVIDER")
        .expect("LIVE_PROVIDER")
        .parse()
        .unwrap();
    let c = Client::new(
        ClientConfig {
            mode: Mode::S3,
            provider,
            s3_endpoint: env("LIVE_ENDPOINT"),
            s3_region: env("LIVE_REGION"),
            s3_path_style: env("LIVE_PATH_STYLE").is_some(),
            ..Default::default()
        },
        Credentials::new(env("LIVE_AK").unwrap(), env("LIVE_SK").unwrap()),
    )
    .unwrap();
    let b = env("LIVE_BUCKET").expect("LIVE_BUCKET");
    let b = b.as_str();
    if env("LIVE_CREATE_BUCKET").is_some() {
        c.create_bucket(b, "").await.unwrap();
    }
    let found = c.list_buckets().await.unwrap();
    println!("空间 {} 个", found.len());
    assert!(found.iter().any(|x| x.name == b));

    let root = "bucketferry-live-test/";
    let k = |s: &str| format!("{root}{s}");

    // 上传与列举：中文、空格、加号、&、尾部空格、表情
    let mut keys: Vec<String> = [
        "目录/中 文.txt",
        "a b+c&d.txt",
        "百分%20号.txt",
        "尾部空格 ",
        "emoji😀.txt",
        "sub/1.txt",
        "sub/2.txt",
        "zz.json",
    ]
    .iter()
    .map(|s| k(s))
    .collect();
    for key in &keys {
        c.put_object(b, key, Bytes::from(key.clone()), None)
            .await
            .unwrap();
    }
    keys.sort();
    for page in [1000, 3, 1] {
        assert_eq!(list_all(&c, b, root, page).await, keys, "每页 {page}");
    }
    let mut dirs = Vec::new();
    let mut marker = None::<String>;
    loop {
        let p = c.list(b, root, true, marker.as_deref(), 2).await.unwrap();
        dirs.extend(p.common_prefixes);
        match p.next_marker {
            Some(m) => marker = Some(m),
            None => break,
        }
    }
    assert_eq!(dirs, vec![k("sub/"), k("目录/")]);

    // 从任意位置开始列举
    if c.can_split_listing() {
        let m = c.marker_before(&k("y"));
        let p = c.list(b, root, false, Some(&m), 1000).await.unwrap();
        let got: Vec<_> = p.objects.into_iter().map(|o| o.key).collect();
        let want: Vec<_> = keys.iter().filter(|x| **x > k("z")).cloned().collect();
        assert_eq!(got, want);
    }

    // 下载与分段下载
    for key in &keys {
        assert_eq!(fetch(&c, b, key, None).await, key.as_bytes());
    }
    assert_eq!(fetch(&c, b, &keys[0], Some((0, 3))).await, &keys[0][..4]);
    let st = c.stat(b, &k("zz.json")).await.unwrap();
    assert_eq!(st.size, k("zz.json").len() as u64);
    assert_eq!(st.mime.as_deref(), Some("application/json"));
    assert!(st.mtime_ms > 0);
    assert!(matches!(
        c.stat(b, &k("none")).await,
        Err(ClientError::NotFound)
    ));

    // 分片上传
    let big = k("big.bin");
    let part = Bytes::from(vec![7u8; 5 * 1024 * 1024]);
    let id = c.multipart_init(b, &big, None).await.unwrap();
    let mut parts = Vec::new();
    for (n, d) in [(1, part.clone()), (2, Bytes::from_static(b"tail"))] {
        let etag = c.multipart_upload_part(b, &big, &id, n, d).await.unwrap();
        parts.push(MultipartPart { number: n, etag });
    }
    c.multipart_complete(b, &big, &id, &parts).await.unwrap();
    assert_eq!(c.stat(b, &big).await.unwrap().size, part.len() as u64 + 4);
    let id = c.multipart_init(b, &big, None).await.unwrap();
    c.multipart_abort(b, &big, &id).await.unwrap();

    // 复制、移动：不覆盖已有文件
    let op = |v: Vec<BatchOp>| {
        let c = c.clone();
        async move { c.batch(b, &v).await.unwrap() }
    };
    let (src, dst) = (k("目录/中 文.txt"), k("移动/中 文+1.txt"));
    let copy = |from: &str, to: &str| BatchOp::Copy {
        from: from.into(),
        to: to.into(),
    };
    let mv = |from: &str, to: &str| BatchOp::Move {
        from: from.into(),
        to: to.into(),
    };
    op(vec![copy(&src, &dst)]).await.remove(0).unwrap();
    assert_eq!(fetch(&c, b, &dst, None).await, src.as_bytes());
    assert!(op(vec![copy(&src, &dst)]).await.remove(0).is_err());
    assert!(op(vec![mv(&src, &dst)]).await.remove(0).is_err());
    op(vec![mv(&src, &src)]).await.remove(0).unwrap();
    assert_eq!(fetch(&c, b, &src, None).await, src.as_bytes());
    let dst2 = k("移动/2.txt");
    op(vec![mv(&dst, &dst2)]).await.remove(0).unwrap();
    assert!(matches!(c.stat(b, &dst).await, Err(ClientError::NotFound)));

    // 存储类型
    if provider.storage_class_name(1).is_some() {
        op(vec![BatchOp::ChangeType {
            key: k("zz.json"),
            storage_class: 1,
        }])
        .await
        .remove(0)
        .unwrap();
        let st = c.stat(b, &k("zz.json")).await.unwrap();
        assert_eq!(st.storage_class, 1);
        assert_eq!(st.mime.as_deref(), Some("application/json"));
    }
    if provider.storage_class_name(2).is_some() && env("LIVE_ARCHIVE").is_some() {
        let key = k("archive.txt");
        c.put_object(b, &key, Bytes::from_static(b"x"), Some(2))
            .await
            .unwrap();
        assert_eq!(c.stat(b, &key).await.unwrap().storage_class, 2);
        let url = c.download_url(b, &key, None, 600).await.unwrap();
        assert!(matches!(
            c.get(&url, None).await,
            Err(ClientError::NeedRestore)
        ));
        op(vec![BatchOp::Restore { key, days: 1 }])
            .await
            .remove(0)
            .unwrap();
    }

    // 清理：批量删除
    let all = list_all(&c, b, root, 1000).await;
    let res = op(all
        .iter()
        .map(|key| BatchOp::Delete { key: key.clone() })
        .collect())
    .await;
    assert!(res.iter().all(|r| r.is_ok()), "{res:?}");
    assert!(list_all(&c, b, root, 1000).await.is_empty());
}
