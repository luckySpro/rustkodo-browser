use super::*;
use kodo_core::OverwritePolicy;

fn meta() -> TaskMeta {
    TaskMeta {
        id: "t1".into(),
        kind: TaskKind::Download,
        name: "test".into(),
        profile_id: "p".into(),
        bucket: "b".into(),
        region: "z0".into(),
        remote_prefixes: vec!["a/".into()],
        remote_base: "".into(),
        local_paths: vec!["/tmp/x".into()],
        options: TransferOptions {
            overwrite: OverwritePolicy::SkipSame,
            ..Default::default()
        },
        status: TaskStatus::Created,
        created_at: 0,
        updated_at: 0,
        list_generation: 0,
        list_done: false,
        last_listed_at: 0,
        last_error: None,
    }
}

fn obj(key: &str, size: u64, etag: &str) -> RemoteObject {
    RemoteObject {
        key: key.into(),
        size,
        etag: etag.into(),
        mtime_ms: 1,
        mime: None,
        storage_class: 0,
    }
}

fn new_manifest() -> (tempfile::TempDir, Manifest) {
    let d = tempfile::tempdir().unwrap();
    let m = Manifest::create(&d.path().join("t.sqlite"), &meta()).unwrap();
    (d, m)
}

#[test]
fn list_claim_record_counts() {
    let (_d, m) = new_manifest();
    let g = m.begin_generation(&["a/".into()]).unwrap();
    assert_eq!(m.open_cursors().unwrap(), vec![("a/".to_string(), None)]);
    m.apply_list_page(
        g,
        "a/",
        &[
            obj("a/1", 10, "e1"),
            obj("a/2", 20, "e2"),
            obj("a/dir/", 0, ""),
        ],
        &["a/sub/".into()],
        Some("a/2"),
        false,
    )
    .unwrap();
    assert_eq!(
        m.open_cursors().unwrap(),
        vec![
            ("a/".to_string(), Some("a/2".to_string())),
            ("a/sub/".to_string(), None)
        ]
    );
    m.apply_list_page(g, "a/", &[obj("a/3", 5_000, "e3")], &[], None, false)
        .unwrap();
    m.apply_list_page(g, "a/sub/", &[obj("a/sub/4", 1, "e4")], &[], None, false)
        .unwrap();
    assert!(m.open_cursors().unwrap().is_empty());

    let c = m.counts().unwrap();
    assert_eq!((c.total, c.pending, c.bytes_total), (4, 4, 5_031));

    // 小文件池只领 < 100 字节
    let small = m.claim(10, 0, 100).unwrap();
    assert_eq!(small.len(), 3);
    assert_eq!(m.counts().unwrap().running, 3);
    let big = m.claim(10, 100, u64::MAX).unwrap();
    assert_eq!(big.len(), 1);

    m.record(
        &[
            Outcome::Done {
                id: small[0].id,
                bytes: 10,
                local_rel_path: Some("1".into()),
            },
            Outcome::Failed {
                id: small[1].id,
                code: "network".into(),
                message: "x".into(),
                retry: true,
            },
            Outcome::Failed {
                id: small[2].id,
                code: "auth".into(),
                message: "denied".into(),
                retry: false,
            },
            Outcome::Skipped {
                id: big[0].id,
                reason: "same",
            },
        ],
        3,
    )
    .unwrap();
    let c = m.counts().unwrap();
    assert_eq!(
        (c.done, c.pending, c.failed, c.skipped, c.running),
        (1, 1, 1, 1, 0)
    );
    assert_eq!(c.bytes_done, 10 + 5_000);
    let groups = m.error_groups().unwrap();
    assert_eq!(
        groups,
        vec![ErrorGroup {
            code: "auth".into(),
            count: 1,
            sample: "denied".into()
        }]
    );

    // 重试次数耗尽后进入 failed
    for _ in 0..2 {
        let it = m.claim(10, 0, u64::MAX).unwrap();
        assert_eq!(it.len(), 1);
        m.record(
            &[Outcome::Failed {
                id: it[0].id,
                code: "network".into(),
                message: "x".into(),
                retry: true,
            }],
            3,
        )
        .unwrap();
    }
    assert_eq!(m.counts().unwrap().failed, 2);
    assert_eq!(m.retry_failed(false).unwrap(), 2);
    assert_eq!(m.counts().unwrap().pending, 2);
}

#[test]
fn incremental_generation() {
    let (_d, m) = new_manifest();
    let g1 = m.begin_generation(&["a/".into()]).unwrap();
    m.apply_list_page(
        g1,
        "a/",
        &[
            obj("a/keep", 1, "k"),
            obj("a/change", 2, "c1"),
            obj("a/gone", 3, "g"),
        ],
        &[],
        None,
        false,
    )
    .unwrap();
    assert_eq!(m.finish_generation(g1).unwrap(), 0);
    let all = m.claim(10, 0, u64::MAX).unwrap();
    m.record(
        &all.iter()
            .map(|i| Outcome::Done {
                id: i.id,
                bytes: i.size,
                local_rel_path: None,
            })
            .collect::<Vec<_>>(),
        3,
    )
    .unwrap();
    assert_eq!(m.counts().unwrap().done, 3);

    let g2 = m.begin_generation(&["a/".into()]).unwrap();
    assert_eq!(g2, 2);
    m.apply_list_page(
        g2,
        "a/",
        &[
            obj("a/keep", 1, "k"),
            obj("a/change", 2, "c2"),
            obj("a/new", 4, "n"),
        ],
        &[],
        None,
        false,
    )
    .unwrap();
    assert_eq!(m.finish_generation(g2).unwrap(), 1);
    let c = m.counts().unwrap();
    assert_eq!((c.done, c.pending, c.remote_deleted), (1, 2, 1));
    let pend: Vec<String> = m
        .page(&PageQuery {
            state: Some(ItemState::Pending),
            limit: 10,
            ..Default::default()
        })
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.key)
        .collect();
    assert_eq!(pend, vec!["a/change", "a/new"]);
    // 远端删除后又出现 → pending（引擎按本地文件决定是否跳过）
    let g3 = m.begin_generation(&["a/".into()]).unwrap();
    m.apply_list_page(g3, "a/", &[obj("a/gone", 3, "g")], &[], None, false)
        .unwrap();
    let gone = m
        .page(&PageQuery {
            search: Some("gone".into()),
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(gone.items[0].state, ItemState::Pending);
    assert_eq!(gone.total, 1);
}

#[test]
fn crash_recovery_and_parts() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.sqlite");
    {
        let m = Manifest::create(&p, &meta()).unwrap();
        m.upsert(1, &[obj("big", 100, "e")], false).unwrap();
        let it = m.claim(1, 0, u64::MAX).unwrap();
        m.mark_part(it[0].id, 0, None, 50).unwrap();
        assert_eq!(m.counts().unwrap().running, 1);
        // 模拟崩溃：直接丢弃句柄
    }
    let m = Manifest::open(&p).unwrap();
    let c = m.counts().unwrap();
    assert_eq!((c.running, c.pending), (0, 1));
    let it = m.claim(1, 0, u64::MAX).unwrap();
    assert_eq!(it[0].bytes_done, 50);
    assert_eq!(m.done_parts(it[0].id).unwrap(), vec![(0, None)]);
    m.record(
        &[Outcome::Done {
            id: it[0].id,
            bytes: 100,
            local_rel_path: None,
        }],
        3,
    )
    .unwrap();
    assert!(m.done_parts(it[0].id).unwrap().is_empty());
}

#[test]
fn export_import() {
    let (d, m) = new_manifest();
    m.upsert(1, &[obj("x,1", 1, "a"), obj("中文/2", 2, "b")], false)
        .unwrap();
    let out = d.path().join("e.csv");
    assert_eq!(m.export_csv(&out, None).unwrap(), 2);
    let back = Manifest::read_key_list(&out).unwrap();
    assert_eq!(back.len(), 2);
    assert_eq!(back[0].key, "x,1");
    assert_eq!(back[1].size, 2);

    let txt = d.path().join("k.txt");
    std::fs::write(&txt, "# comment\n\u{feff}a/b\n\nc/d\n").unwrap();
    let keys = Manifest::read_key_list(&txt).unwrap();
    assert_eq!(
        keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(),
        vec!["a/b", "c/d"]
    );
}

#[test]
fn bulk_insert_is_fast_and_counts_stay_consistent() {
    let (_d, m) = new_manifest();
    let start = std::time::Instant::now();
    for chunk in 0..100 {
        let objs: Vec<RemoteObject> = (0..1000)
            .map(|i| obj(&format!("k/{chunk}/{i}"), 1, "e"))
            .collect();
        m.upsert(1, &objs, false).unwrap();
    }
    let elapsed = start.elapsed();
    assert_eq!(m.counts().unwrap().total, 100_000);
    assert!(elapsed.as_secs() < 20, "100k 条写入耗时 {elapsed:?}");
    let page = m
        .page(&PageQuery {
            state: Some(ItemState::Pending),
            offset: 99_990,
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.items.len(), 10);
    assert_eq!(page.total, 100_000);
}

/// 大文件很少时，大文件池领取不能扫遍所有待下载条目。
#[test]
fn large_claim_does_not_scan_all_pending() {
    let (_d, m) = new_manifest();
    let g = m.begin_generation(&["a/".into()]).unwrap();
    let n = 200_000usize;
    for chunk in (0..n).collect::<Vec<_>>().chunks(5000) {
        let objs: Vec<_> = chunk
            .iter()
            .map(|i| obj(&format!("a/f{i:07}"), 1000, "e"))
            .collect();
        m.apply_list_page(g, "a/", &objs, &[], Some("x"), false)
            .unwrap();
    }
    m.apply_list_page(g, "a/", &[obj("a/zbig", 64 << 20, "e")], &[], None, false)
        .unwrap();
    let t = std::time::Instant::now();
    let big = m.claim(8, 16 << 20, u64::MAX).unwrap();
    let first = t.elapsed();
    assert_eq!(big.len(), 1);
    let t = std::time::Instant::now();
    for _ in 0..20 {
        assert!(m.claim(8, 16 << 20, u64::MAX).unwrap().is_empty());
    }
    let per = t.elapsed() / 20;
    // 走 (state, size) 索引时是微秒级；走 (state, id) 要把 20 万条全扫一遍
    assert!(
        per < std::time::Duration::from_millis(5),
        "每次领取 {per:?}（首次含建索引 {first:?}）"
    );
    let small = m.claim(256, 0, 16 << 20).unwrap();
    assert_eq!(small.len(), 256);
    assert_eq!(small[0].key, "a/f0000000");
}
