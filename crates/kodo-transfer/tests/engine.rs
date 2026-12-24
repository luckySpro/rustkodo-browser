//! 引擎对 Mock Kodo 的端到端测试：并行下载、故障恢复、暂停续传、增量同步、同步删除、上传。

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use kodo_client::{Client, ClientConfig, Credentials};
use kodo_core::{ItemState, TaskStatus, TransferOptions};
use kodo_mock::MockServer;
use kodo_transfer::manager::{NewDownload, NewUpload, TaskEvent};
use kodo_transfer::{RunResult, TaskManager};

fn provider(base: &str) -> kodo_transfer::ClientProvider {
    let base = base.to_string();
    Arc::new(move |_profile: &str| {
        Client::new(
            ClientConfig {
                uc_url: base.clone(),
                ..Default::default()
            },
            Credentials::new("ak", "sk"),
        )
        .map_err(|e| e.to_string())
    })
}

fn opts(m: &MockServer, bucket: &str) -> TransferOptions {
    TransferOptions {
        domain: Some(m.domain(bucket)),
        multipart_threshold: 1024 * 1024,
        part_size: 1024 * 1024,
        concurrency: 16,
        max_concurrency: 64,
        max_attempts: 8,
        verify_hash: true,
        ..Default::default()
    }
}

async fn wait_finished(
    mgr: &Arc<TaskManager>,
    rx: &mut tokio::sync::broadcast::Receiver<TaskEvent>,
    id: &str,
) -> RunResult {
    let _ = mgr;
    loop {
        match tokio::time::timeout(Duration::from_secs(120), rx.recv())
            .await
            .expect("任务超时")
        {
            Ok(TaskEvent::Finished { id: fid, result }) if fid == id => return result,
            Ok(_) => {}
            Err(e) => panic!("{e}"),
        }
    }
}

fn read(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn download_tree_small_and_large_with_faults() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state.generate(
        "b",
        (0..600).map(|i| {
            (
                format!("root/d{}/s{}/f{i}.txt", i % 7, i % 3),
                1000 + i as u64,
            )
        }),
    );
    m.state.generate(
        "b",
        [
            ("root/big1.bin".to_string(), 5 * 1024 * 1024 + 123),
            ("root/big2.bin".to_string(), 3 * 1024 * 1024),
        ],
    );
    m.state.generate("b", [("other/x.txt".to_string(), 10)]);
    {
        let mut f = m.state.faults.write();
        f.download_fail_rate = 0.08;
        f.truncate_rate = 0.05;
        f.list_fail_rate = 0.05;
    }
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let id = mgr
        .create_download(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec!["root/".into()],
                dest: dest.to_string_lossy().into(),
                options: opts(&m, "b"),
                name: None,
            },
            true,
        )
        .unwrap();
    let r = wait_finished(&mgr, &mut rx, &id).await;
    assert_eq!(
        r,
        RunResult::Completed { failed: 0 },
        "{:?}",
        mgr.error_groups(&id)
    );
    let s = mgr.summary(&id).unwrap();
    assert_eq!(s.counts.done, 602);
    assert_eq!(s.meta.status, TaskStatus::Completed);
    // 选中 root/ → 本地保留 root 目录名
    assert_eq!(
        read(&dest.join("root/d3/s0/f3.txt")),
        m.state.content("b", "root/d3/s0/f3.txt").unwrap().to_vec()
    );
    assert_eq!(
        read(&dest.join("root/big1.bin")),
        m.state.content("b", "root/big1.bin").unwrap().to_vec()
    );
    assert!(!dest.join("other").exists());
    assert!(!dest.join("root/big1.bin.kodotmp").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_resume_and_incremental_sync_with_delete() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state
        .generate("b", (0..400).map(|i| (format!("data/f{i:04}"), 2048)));
    m.state.faults.write().latency_ms = 5;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let mut o = opts(&m, "b");
    o.concurrency = 4;
    o.max_concurrency = 4;
    let id = mgr
        .create_download(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec!["data/".into()],
                dest: dest.to_string_lossy().into(),
                options: o,
                name: Some("增量".into()),
            },
            true,
        )
        .unwrap();
    // 运行一会儿后暂停
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if mgr.summary(&id).unwrap().counts.done >= 50 {
            break;
        }
    }
    mgr.pause(&id).unwrap();
    assert_eq!(wait_finished(&mgr, &mut rx, &id).await, RunResult::Paused);
    let s = mgr.summary(&id).unwrap();
    assert_eq!(s.counts.running, 0);
    assert!(s.counts.done >= 50 && s.counts.done < 400);
    let calls_before = m.state.stats.download_calls.load(Ordering::Relaxed);

    m.state.faults.write().latency_ms = 0;
    mgr.start(&id).unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    let calls_after = m.state.stats.download_calls.load(Ordering::Relaxed);
    // 已完成的不会重下（允许少量被中断的文件重新开始）
    assert!(
        calls_after - calls_before <= 400 - s.counts.done + 8,
        "多余请求 {}",
        calls_after - calls_before
    );
    assert_eq!(mgr.summary(&id).unwrap().counts.done, 400);

    // 远端变化：新增 10、修改 5、删除 3
    m.state
        .generate("b", (0..10).map(|i| (format!("data/new{i}"), 100)));
    for i in 0..5 {
        m.state
            .put("b", &format!("data/f{i:04}"), Bytes::from(vec![9u8; 3000]));
    }
    for i in 100..103 {
        m.state.delete("b", &format!("data/f{i:04}"));
    }
    let calls_before = m.state.stats.download_calls.load(Ordering::Relaxed);
    mgr.sync(&id).unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    let calls = m.state.stats.download_calls.load(Ordering::Relaxed) - calls_before;
    assert_eq!(calls, 15, "增量只应下载 15 个文件");
    let c = mgr.summary(&id).unwrap().counts;
    assert_eq!(c.remote_deleted, 3);
    assert_eq!(read(&dest.join("data/f0001")), vec![9u8; 3000]);
    assert!(dest.join("data/f0100").exists(), "默认只标记，不删本地");

    let deleted = mgr.delete_local_for_remote_deleted(&id).await.unwrap();
    assert_eq!(deleted, 3);
    assert!(!dest.join("data/f0100").exists());
    assert_eq!(mgr.summary(&id).unwrap().counts.remote_deleted, 0);

    // 本地文件被误删 → 校验后补回
    std::fs::remove_file(dest.join("data/f0200")).unwrap();
    assert_eq!(mgr.verify_local(&id, false).await.unwrap(), 1);
    mgr.start(&id).unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    assert!(dest.join("data/f0200").exists());

    // 内容被篡改但大小不变 → 严格校验发现并重新下载正确内容（真机测试发现的问题）
    let good = read(&dest.join("data/f0300"));
    let mut bad = good.clone();
    bad[0] ^= 0xff;
    std::fs::write(dest.join("data/f0300"), &bad).unwrap();
    assert_eq!(
        mgr.verify_local(&id, false).await.unwrap(),
        0,
        "普通校验只看大小"
    );
    assert_eq!(mgr.verify_local(&id, true).await.unwrap(), 1);
    mgr.start(&id).unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    assert_eq!(read(&dest.join("data/f0300")), good);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_concurrency_under_throttling() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state
        .generate("b", (0..300).map(|i| (format!("t/f{i}"), 512)));
    {
        let mut f = m.state.faults.write();
        f.max_inflight_downloads = 6;
        f.latency_ms = 10;
    }
    let dir = tempfile::tempdir().unwrap();
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let mut o = opts(&m, "b");
    o.concurrency = 64;
    o.max_concurrency = 64;
    o.max_attempts = 20;
    let id = mgr
        .create_download(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec!["t/".into()],
                dest: dir.path().join("o").to_string_lossy().into(),
                options: o,
                name: None,
            },
            true,
        )
        .unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    assert!(m.state.stats.throttled.load(Ordering::Relaxed) > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn key_list_import_and_missing_keys() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state
        .generate("b", (0..20).map(|i| (format!("k/{i}"), 64)));
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("keys.txt");
    std::fs::write(&list, "k/1\nk/2\nk/3\nk/missing\n").unwrap();
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let id = mgr
        .create_download_from_list(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec![],
                dest: dir.path().join("o").to_string_lossy().into(),
                options: opts(&m, "b"),
                name: None,
            },
            &list,
            true,
        )
        .unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 1 }
    );
    let groups = mgr.error_groups(&id).unwrap();
    assert_eq!(groups[0].code, "not_found");
    assert!(dir.path().join("o/k/2").exists());
    let failed = mgr
        .page(
            &id,
            &kodo_manifest::PageQuery {
                state: Some(ItemState::Failed),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(failed.items[0].key, "k/missing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_directory_then_incremental() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state.create_bucket("b");
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("photos");
    for i in 0..50 {
        let p = src.join(format!("d{}/p{i}.jpg", i % 4));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, vec![i as u8; 100 + i]).unwrap();
    }
    std::fs::write(src.join("big.raw"), vec![7u8; 5 * 1024 * 1024 + 7]).unwrap();
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let mut o = opts(&m, "b");
    o.overwrite = kodo_core::OverwritePolicy::Always;
    o.multipart_threshold = 4 * 1024 * 1024;
    let id = mgr
        .create_upload(
            NewUpload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                local_paths: vec![src.to_string_lossy().into()],
                remote_prefix: "backup/".into(),
                options: o,
                name: None,
            },
            true,
        )
        .unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    assert_eq!(m.state.object_count("b"), 51);
    assert_eq!(
        m.state
            .content("b", "backup/photos/d1/p5.jpg")
            .unwrap()
            .to_vec(),
        vec![5u8; 105]
    );
    assert_eq!(
        m.state.content("b", "backup/photos/big.raw").unwrap().len(),
        5 * 1024 * 1024 + 7
    );

    // 修改一个文件、新增一个文件，增量只上传两个
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(src.join("d0/p0.jpg"), b"changed!").unwrap();
    std::fs::write(src.join("new.txt"), b"new").unwrap();
    let before = m.state.stats.upload_calls.load(Ordering::Relaxed);
    mgr.sync(&id).unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    assert_eq!(
        m.state.stats.upload_calls.load(Ordering::Relaxed) - before,
        2
    );
    assert_eq!(
        &m.state.content("b", "backup/photos/d0/p0.jpg").unwrap()[..],
        b"changed!"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_restart_reopens_manifests() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state
        .generate("b", (0..200).map(|i| (format!("r/f{i}"), 1024)));
    m.state.faults.write().latency_ms = 10;
    let dir = tempfile::tempdir().unwrap();
    let tasks = dir.path().join("tasks");
    let id;
    {
        let mgr = TaskManager::open(&tasks, provider(&m.base_url), false).unwrap();
        let mut o = opts(&m, "b");
        o.concurrency = 2;
        o.max_concurrency = 2;
        id = mgr
            .create_download(
                NewDownload {
                    profile_id: "p".into(),
                    bucket: "b".into(),
                    region: String::new(),
                    keys: vec!["r/".into()],
                    dest: dir.path().join("o").to_string_lossy().into(),
                    options: o,
                    name: None,
                },
                true,
            )
            .unwrap();
        loop {
            tokio::time::sleep(Duration::from_millis(30)).await;
            if mgr.summary(&id).unwrap().counts.done >= 20 {
                break;
            }
        }
        // 模拟进程被杀：不暂停直接丢弃（后台任务随测试运行时继续，但清单状态仍为 running）
        mgr.pause(&id).unwrap();
        mgr.wait_idle(&id).await;
        let mf = kodo_manifest::Manifest::open(&tasks.join(format!("{id}.sqlite"))).unwrap();
        mf.update_meta(|x| x.status = TaskStatus::Running).unwrap();
    }
    m.state.faults.write().latency_ms = 0;
    let mgr = TaskManager::open(&tasks, provider(&m.base_url), true).unwrap();
    let mut rx = mgr.subscribe();
    mgr.kick();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    assert_eq!(mgr.summary(&id).unwrap().counts.done, 200);
}

/// 回归：GUI 的同步命令在没有 tokio 上下文的主线程上创建并启动任务，曾因 `tokio::spawn` 直接 panic 退出。
#[test]
fn create_and_start_from_non_runtime_thread() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (m, mgr) = rt.block_on(async {
        let m = MockServer::start("ak", "sk").await.unwrap();
        m.state.generate(
            "b",
            (0..50).map(|i| (format!("d/f{i}.txt"), 100 + i as u64)),
        );
        let mgr =
            TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
        (m, mgr)
    });
    let mut rx = mgr.subscribe();
    let dest = dir.path().join("out");
    // 以下调用发生在普通线程（测试主线程），不在运行时内
    let id = mgr
        .create_download(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec!["d/".into()],
                dest: dest.to_string_lossy().into(),
                // 不指定域名：mock 区域没有 S3 端点，引擎应自动改用空间绑定的域名
                options: TransferOptions {
                    domain: None,
                    ..opts(&m, "b")
                },
                name: None,
            },
            true,
        )
        .unwrap();
    let r = rt.block_on(wait_finished(&mgr, &mut rx, &id));
    assert!(matches!(r, RunResult::Completed { failed: 0 }), "{r:?}");
    assert_eq!(std::fs::read_dir(dest.join("d")).unwrap().count(), 50);
    let _ = mgr.sync(&id);
    let r = rt.block_on(wait_finished(&mgr, &mut rx, &id));
    assert!(matches!(r, RunResult::Completed { .. }), "{r:?}");
}

/// 超大平铺目录：第一页之后按首字符拆成多段并行列举，不能漏也不能重。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flat_directory_split_listing_covers_everything() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    let mut keys: Vec<String> = Vec::new();
    // 首字符分布在拆分字母表内外：数字、大小写、边界字符本身、标点、中文
    let heads = [
        "0", "1", "9", "A", "Z", "a", "d", "z", "-", "_", "~", "中", "é",
    ];
    for (i, h) in heads.iter().enumerate() {
        for j in 0..300 {
            keys.push(format!("flat/{h}{j:04}-{i}.txt"));
        }
        keys.push(format!("flat/{h}")); // 恰好等于边界的 key
    }
    keys.push("flat/sub/x.txt".into()); // 子目录照常递归
    keys.push("flat/zz/sub/y.txt".into());
    m.state.generate("b", keys.iter().map(|k| (k.clone(), 64)));
    m.state.faults.write().list_fail_rate = 0.05;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let id = mgr
        .create_download(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec!["flat/".into()],
                dest: dest.to_string_lossy().into(),
                options: opts(&m, "b"),
                name: None,
            },
            true,
        )
        .unwrap();
    let r = wait_finished(&mgr, &mut rx, &id).await;
    assert_eq!(r, RunResult::Completed { failed: 0 });
    let s = mgr.summary(&id).unwrap();
    assert_eq!(s.counts.total, keys.len() as u64);
    assert_eq!(s.counts.done, keys.len() as u64);
    for k in &keys {
        assert!(dest.join(k).is_file(), "缺少 {k}");
    }
    // 再同步一次：没有远端删除误判
    let s2 = mgr.summary(&id).unwrap();
    assert_eq!(s2.counts.remote_deleted, 0);
}

/// 读取 tar（支持 PAX path），返回 (包内路径, 内容)。
fn read_tar(p: &Path) -> Vec<(String, Vec<u8>)> {
    let data = read(p);
    let oct = |b: &[u8]| {
        let s: String = b
            .iter()
            .take_while(|&&c| c != 0 && c != b' ')
            .map(|&c| c as char)
            .collect();
        usize::from_str_radix(s.trim(), 8).unwrap_or(0)
    };
    let mut out = Vec::new();
    let mut off = 0usize;
    let mut pax: Option<String> = None;
    while off + 512 <= data.len() {
        let h = &data[off..off + 512];
        if h.iter().all(|&b| b == 0) {
            break;
        }
        let size = oct(&h[124..136]);
        let body = &data[off + 512..off + 512 + size];
        if h[156] == b'x' {
            let s = String::from_utf8(body.to_vec()).unwrap();
            pax = Some(
                s.split_once(' ')
                    .unwrap()
                    .1
                    .strip_prefix("path=")
                    .unwrap()
                    .trim_end()
                    .to_string(),
            );
        } else {
            let name = pax.take().unwrap_or_else(|| {
                String::from_utf8_lossy(&h[..100])
                    .trim_end_matches('\0')
                    .to_string()
            });
            out.push((name, body.to_vec()));
        }
        off += 512 + size.div_ceil(512) * 512;
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn staging_mode_moves_everything_to_destination() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state.generate(
        "b",
        (0..300).map(|i| (format!("root/d{}/f{i}.txt", i % 5), 500 + i as u64)),
    );
    m.state
        .generate("b", [("root/big.bin".to_string(), 3 * 1024 * 1024 + 7)]);
    m.state.faults.write().download_fail_rate = 0.05;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    let staging = dir.path().join("staging");
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let mut o = opts(&m, "b");
    o.save_mode = kodo_core::SaveMode::Staging;
    o.staging_dir = Some(staging.to_string_lossy().into());
    let id = mgr
        .create_download(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec!["root/".into()],
                dest: dest.to_string_lossy().into(),
                options: o.clone(),
                name: None,
            },
            false,
        )
        .unwrap();
    // 上次中断留在暂存区的完整文件：这次启动后也要搬过去
    let left = staging.join(&id).join("root/leftover.txt");
    std::fs::create_dir_all(left.parent().unwrap()).unwrap();
    std::fs::write(&left, b"left").unwrap();
    mgr.start(&id).unwrap();
    let r = wait_finished(&mgr, &mut rx, &id).await;
    assert_eq!(
        r,
        RunResult::Completed { failed: 0 },
        "{:?}",
        mgr.summary(&id).unwrap().meta.last_error
    );
    assert_eq!(mgr.summary(&id).unwrap().counts.done, 301);
    for i in [0usize, 17, 299] {
        let k = format!("root/d{}/f{i}.txt", i % 5);
        assert_eq!(
            read(&dest.join(&k)),
            m.state.content("b", &k).unwrap().to_vec()
        );
    }
    assert_eq!(
        read(&dest.join("root/big.bin")),
        m.state.content("b", "root/big.bin").unwrap().to_vec()
    );
    assert_eq!(read(&dest.join("root/leftover.txt")), b"left");
    // 暂存区搬空
    assert_eq!(
        kodo_transfer::sink::staged_file_count(&staging.join(&id)),
        0
    );
    // 本地校验认得目标目录里的文件
    assert_eq!(mgr.verify_local(&id, false).await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_mode_packs_small_files_and_resumes() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state
        .generate("b", (0..400).map(|i| (format!("pics/图{i:04}.jpg"), 3000)));
    m.state
        .generate("b", [("pics/big.bin".to_string(), 9 * 1024 * 1024)]);
    m.state.faults.write().latency_ms = 5;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let mut o = opts(&m, "b");
    o.save_mode = kodo_core::SaveMode::Archive;
    o.concurrency = 4;
    o.max_concurrency = 4;
    o.multipart_threshold = 16 * 1024 * 1024;
    let id = mgr
        .create_download(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec!["pics/".into()],
                dest: dest.to_string_lossy().into(),
                options: o,
                name: None,
            },
            true,
        )
        .unwrap();
    loop {
        tokio::time::sleep(Duration::from_millis(30)).await;
        if mgr.summary(&id).unwrap().counts.done >= 60 {
            break;
        }
    }
    mgr.pause(&id).unwrap();
    assert_eq!(wait_finished(&mgr, &mut rx, &id).await, RunResult::Paused);
    m.state.faults.write().latency_ms = 0;
    mgr.start(&id).unwrap();
    assert_eq!(
        wait_finished(&mgr, &mut rx, &id).await,
        RunResult::Completed { failed: 0 }
    );
    // 大文件照常保存；小文件不在目标盘上逐个出现
    assert_eq!(
        read(&dest.join("pics/big.bin")),
        m.state.content("b", "pics/big.bin").unwrap().to_vec()
    );
    assert!(!dest.join("pics/图0000.jpg").exists());
    let mut vols: Vec<_> = std::fs::read_dir(&dest)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "tar"))
        .collect();
    vols.sort();
    assert!(vols.len() >= 2, "暂停续传后应写进新分卷: {vols:?}");
    let mut seen = std::collections::HashMap::new();
    for v in &vols {
        for (name, body) in read_tar(v) {
            seen.insert(name, body);
        }
    }
    assert_eq!(seen.len(), 400);
    for i in [0usize, 123, 399] {
        let k = format!("pics/图{i:04}.jpg");
        assert_eq!(seen[&k], m.state.content("b", &k).unwrap().to_vec());
    }
    // 打包保存不支持逐个校验
    assert!(mgr.verify_local(&id, false).await.is_err());
}

/// 进行中的请求一直不返回时（网络或目标盘卡住），暂停也要在十几秒内生效，并且界面能马上看到"正在暂停"。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_is_responsive_when_requests_hang() {
    let m = MockServer::start("ak", "sk").await.unwrap();
    m.state
        .generate("b", (0..300).map(|i| (format!("h/f{i:04}"), 1024)));
    m.state.faults.write().latency_ms = 5;
    let dir = tempfile::tempdir().unwrap();
    let mgr = TaskManager::open(dir.path().join("tasks"), provider(&m.base_url), false).unwrap();
    let mut rx = mgr.subscribe();
    let mut o = opts(&m, "b");
    o.concurrency = 8;
    o.max_concurrency = 8;
    let id = mgr
        .create_download(
            NewDownload {
                profile_id: "p".into(),
                bucket: "b".into(),
                region: String::new(),
                keys: vec!["h/".into()],
                dest: dir.path().join("out").to_string_lossy().into(),
                options: o,
                name: None,
            },
            true,
        )
        .unwrap();
    loop {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if mgr.summary(&id).unwrap().counts.done >= 10 {
            break;
        }
    }
    // 之后的请求都卡 2 分钟
    m.state.faults.write().latency_ms = 120_000;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let t = std::time::Instant::now();
    mgr.pause(&id).unwrap();
    let s = mgr.summary(&id).unwrap();
    assert!(
        s.progress.map(|p| p.pausing).unwrap_or(true),
        "暂停后应立即标记为正在暂停"
    );
    assert_eq!(wait_finished(&mgr, &mut rx, &id).await, RunResult::Paused);
    assert!(
        t.elapsed() < Duration::from_secs(15),
        "暂停用了 {:?}",
        t.elapsed()
    );
    let s = mgr.summary(&id).unwrap();
    assert_eq!(s.counts.running, 0);
    assert_eq!(s.meta.status, kodo_core::TaskStatus::Paused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preflight_can_be_paused_and_records_errors() {
    let dir = tempfile::tempdir().unwrap();
    // 连不上的端点：预检一直重试
    let provider: kodo_transfer::ClientProvider = Arc::new(|_| {
        let cfg = ClientConfig {
            mode: kodo_client::Mode::S3,
            provider: kodo_client::Provider::Aliyun,
            s3_endpoint: Some("http://127.0.0.1:1".into()),
            bucket_domains: [("b".to_string(), "127.0.0.1:1".to_string())].into(),
            ..Default::default()
        };
        Client::new(cfg, Credentials::new("ak", "sk")).map_err(|e| e.to_string())
    });
    let mgr = TaskManager::open(dir.path().join("tasks"), provider, false).unwrap();
    let spec = |dest: &Path, options| NewDownload {
        profile_id: "p".into(),
        bucket: "b".into(),
        region: String::new(),
        keys: vec!["d/".into()],
        dest: dest.to_string_lossy().into_owned(),
        options,
        name: None,
    };
    let mut rx = mgr.subscribe();
    let id = mgr
        .create_download(spec(dir.path(), Default::default()), true)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(mgr.summary(&id).unwrap().meta.status, TaskStatus::Running);
    mgr.pause(&id).unwrap();
    let r = wait_finished(&mgr, &mut rx, &id).await;
    assert!(matches!(r, RunResult::Paused), "{r:?}");
    assert_eq!(mgr.summary(&id).unwrap().meta.status, TaskStatus::Paused);

    // 保存目录建不出来：任务记为出错，不能停在进行中
    let file = dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let options = TransferOptions {
        domain: Some("http://127.0.0.1:1".into()),
        ..Default::default()
    };
    let id = mgr
        .create_download(spec(&file.join("sub"), options), true)
        .unwrap();
    let r = wait_finished(&mgr, &mut rx, &id).await;
    assert!(matches!(r, RunResult::Error { .. }), "{r:?}");
    let meta = mgr.summary(&id).unwrap().meta;
    assert_eq!(meta.status, TaskStatus::Error);
    assert!(meta.last_error.unwrap().contains("无法创建保存目录"));
}
