// 浏览器预览用的演示后端（不含任何真实数据）。
import type {
  BucketInfo, Item, ItemState, ListPage, Page, PageQuery, Profile, Settings, StateCounts, TaskSummary, TransferOptions,
} from "./api";

const now = Date.now();
const opts: TransferOptions = {
  concurrency: 64, max_concurrency: 512, list_concurrency: 16, multipart_threshold: 16 << 20, part_size: 8 << 20,
  part_concurrency: 6, large_file_slots: 4, speed_limit: 0, overwrite: "skip_same", verify_hash: false, max_attempts: 5,
  skip_empty_dirs: true, domain: null, storage_class: null, save_mode: "direct", staging_dir: null, staging_limit_mb: 20480, archive_volume_mb: 4000,
};

let profiles: Profile[] = [
  {
    id: "demo", name: "演示账号", mode: "kodo", uc_url: "https://uc.qiniuapi.com", s3_path_style: false,
    access_key: "DEMO-AK-xxxxxxxxxxxx", created_at: now, remark: "", bucket_domains: { "media-assets": "https://cdn.example.com" },
  },
  ...([["aliyun", "阿里云生产", "cn-hangzhou"], ["tencent", "腾讯云备份", "ap-guangzhou"], ["aws", "AWS 海外站", "us-west-2"]] as const).map(([provider, name, region]) => ({
    id: provider, name, mode: "s3" as const, provider, uc_url: "", s3_region: region, s3_path_style: false,
    access_key: "DEMO-AK-xxxxxxxxxxxx", created_at: now, remark: "", bucket_domains: {},
  })),
];
let active: string | null = new URLSearchParams(location.search).has("setup") ? null : "demo";
if (active === null) profiles = [];

let settings: Settings = {
  language: "system", theme: "system", accent: "cangl", download_dir: "/Users/demo/Downloads", max_running_tasks: 2,
  download_limit_kb: 0, upload_limit_kb: 0, download: { ...opts }, upload: { ...opts, overwrite: "always", concurrency: 16 },
  resume_on_start: true, page_size: 500, check_update: true,
};

const buckets: BucketInfo[] = [
  { name: "media-assets", region: "z0", created_at: 1700000000, remark: "图片与视频素材", perm: 0, private: true },
  { name: "logs-archive", region: "z1", created_at: 1690000000, remark: "", perm: 0, private: true },
  { name: "release-builds", region: "z2", created_at: 1710000000, remark: "安装包", perm: 0, private: false },
  { name: "shared-docs", region: "z0", created_at: 1720000000, remark: "", perm: 1, private: true },
];

function objectsFor(prefix: string): ListPage {
  if (prefix === "") {
    return {
      common_prefixes: ["photos/", "videos/", "backup/", "2024-campaign/", "thumbnails/"],
      objects: [
        { key: "README.md", size: 2481, etag: "Fq1", mtime_ms: now - 864e5, storage_class: 0 },
        { key: "catalog.csv", size: 9_812_331, etag: "Fq2", mtime_ms: now - 3 * 864e5, storage_class: 1 },
        { key: "brand-guide.pdf", size: 48_211_002, etag: "Fq3", mtime_ms: now - 30 * 864e5, storage_class: 0 },
        { key: "old-site.tar.gz", size: 2_311_000_000, etag: "Fq4", mtime_ms: now - 400 * 864e5, storage_class: 2 },
      ],
    };
  }
  const objects = Array.from({ length: 60 }, (_, i) => ({
    key: `${prefix}IMG_${String(2000 + i).padStart(5, "0")}.jpg`,
    size: 180_000 + ((i * 7919) % 3_000_000),
    etag: `Fh${i}`,
    mtime_ms: now - i * 36e5,
    storage_class: i % 9 === 0 ? 1 : 0,
  }));
  return { common_prefixes: [`${prefix}2023/`, `${prefix}2024/`, `${prefix}raw/`], objects, next_marker: prefix + "more" };
}

function counts(p: Partial<StateCounts>): StateCounts {
  const c: StateCounts = {
    pending: 0, running: 0, done: 0, failed: 0, skipped: 0, remote_deleted: 0, need_restore: 0, total: 0, bytes_total: 0, bytes_done: 0, ...p,
  };
  c.total = c.pending + c.running + c.done + c.failed + c.skipped + c.remote_deleted + c.need_restore;
  return c;
}

let tick = 0;
// 演示"正在暂停"：点暂停后保持几秒
let pausingUntil = 0;
const t0 = now - 6 * 60_000;
function meta(id: string, name: string, kind: "download" | "upload", status: TaskSummary["meta"]["status"], extra: Partial<TaskSummary["meta"]> = {}) {
  return {
    id, kind, name, profile_id: "demo", bucket: "media-assets", region: "z0", remote_prefixes: ["photos/"], remote_base: "",
    local_paths: ["/Users/demo/Downloads"], options: opts, status, created_at: t0, updated_at: now, list_generation: 1,
    list_done: true, last_listed_at: now, last_error: null, ...extra,
  };
}

function tasks(): TaskSummary[] {
  tick++;
  const done = Math.min(1_000_000, 612_400 + tick * 6_300);
  const running = done < 1_000_000;
  return [
    {
      meta: meta("t1", "photos", "download", running ? "running" : "completed", { list_done: done > 700_000, options: { ...opts, save_mode: "staging", staging_limit_mb: 20480 } }),
      counts: counts({ done, running: running ? 128 : 0, pending: running ? 1_000_000 - done - 128 - 37 : 0, failed: 37, skipped: 1204, bytes_total: 512e9, bytes_done: done * 512_000 }),
      progress: running ? {
        bytes_per_sec: 86_500_000 + (tick % 5) * 3_000_000, files_per_sec: 1320 + (tick % 7) * 40, session_bytes: 38e9,
        session_files: done - 400_000, listing: done <= 700_000, listed_objects: Math.min(1_000_000, 800_000 + tick * 9000), active: 412, concurrency: 512, avg_net_ms: 186.4, avg_disk_ms: 3.2, disk_waiting: 0, move_pending: 18_420 + (tick % 9) * 35, moved_files: done - 430_000, move_failed: 0, avg_move_ms: 24.6, pausing: Date.now() < pausingUntil,
        current: [
          ["photos/2024/raw/DSC_08812.NEF", 21_000_000, 48_000_000],
          ["photos/2024/IMG_20240611_093012.jpg", 1_200_000, 2_400_000],
          ["photos/2023/IMG_20231201_181502.jpg", 900_000, 3_100_000],
        ],
      } : null,
      queued: false,
    },
    {
      meta: meta("t2", "logs-2024", "download", "completed", { bucket: "logs-archive", remote_prefixes: ["2024/"], list_generation: 3 }),
      counts: counts({ done: 84_210, skipped: 320, remote_deleted: 46, bytes_total: 31e9, bytes_done: 31e9 }),
      progress: null, queued: false,
    },
    {
      meta: meta("t3", "release-builds 等 3 项", "download", "paused", { bucket: "release-builds" }),
      counts: counts({ done: 12, pending: 30, failed: 2, need_restore: 1, bytes_total: 18e9, bytes_done: 5.2e9 }),
      progress: null, queued: false,
    },
    {
      meta: meta("t4", "Pictures", "upload", "created", { remote_prefixes: ["backup/"], local_paths: ["/Users/demo/Pictures"] }),
      counts: counts({ pending: 5200, bytes_total: 9e9 }), progress: null, queued: true,
    },
  ];
}

const errorSamples: [string, string][] = [
  ["not_found", "对象不存在"],
  ["timeout", "请求超时"],
  ["disk_full", "本地文件错误: No space left on device"],
];

function page(q: PageQuery): Page {
  const total = q.state === "failed" ? 37 : q.state === "remote_deleted" ? 46 : q.state ? 5000 : 1_000_000;
  const items: Item[] = [];
  for (let i = q.offset; i < Math.min(total, q.offset + q.limit); i++) {
    let state: ItemState = q.state ?? (i % 97 === 0 ? "failed" : i % 13 === 0 ? "skipped" : i < 612_000 ? "done" : "pending");
    if (!q.state && i >= 612_000 && i < 612_128) state = "running";
    const err = state === "failed" ? errorSamples[i % 3] : null;
    items.push({
      id: i + 1, key: `photos/${2023 + (i % 2)}/IMG_${String(i).padStart(7, "0")}.jpg`, size: 120_000 + ((i * 7919) % 4_000_000),
      etag: "", mtime_ms: now - i * 1000, storage_class: 0, state, attempts: state === "failed" ? 5 : 0,
      error_code: err?.[0] ?? null, error_message: err?.[1] ?? null, local_rel_path: null, bytes_done: 0, updated_at: now,
    });
  }
  return { items, total };
}

export async function demoInvoke(cmd: string, a: Record<string, any>): Promise<unknown> {
  await new Promise((r) => setTimeout(r, 60));
  switch (cmd) {
    case "profiles_list": return { profiles, active };
    case "profile_test": return 4;
    case "profile_save": {
      const p = { ...a.profile, id: a.profile.id || "p" + profiles.length };
      profiles = profiles.filter((x) => x.id !== p.id).concat(p);
      active = active ?? p.id;
      return p;
    }
    case "profile_delete": profiles = profiles.filter((p) => p.id !== a.id); return null;
    case "profile_activate": active = a.id; return null;
    case "profile_set_domain": return null;
    case "regions_list": return [{ id: "z0", s3_id: "cn-east-1", label: "华东-浙江" }, { id: "z1", s3_id: "cn-north-1", label: "华北-河北" }, { id: "z2", s3_id: "cn-south-1", label: "华南-广东" }];
    case "buckets_list": return buckets;
    case "bucket_domains": return ["https://cdn.example.com", "http://src.example.com"];
    case "objects_list": return objectsFor(a.prefix);
    case "object_url": return `https://cdn.example.com/${encodeURI(a.key)}?e=1800000000&token=DEMO`;
    case "object_text": return "# README\n\n这是演示文件内容。";
    case "objects_op": {
      const id = "job" + Date.now();
      let done = 0;
      const total = a.keys.length * 40;
      const timer = setInterval(() => {
        done = Math.min(total, done + 25);
        window.dispatchEvent(new CustomEvent("demo:op-progress", { detail: { job_id: id, total, done, failed: 0, listing: false, finished: done >= total, errors: [] } }));
        if (done >= total) clearInterval(timer);
      }, 120);
      return id;
    }
    case "tasks_list": return tasks();
    case "task_summary": return tasks().find((t) => t.meta.id === a.id);
    case "task_page": return page(a.query);
    case "task_errors": return [
      { code: "timeout", count: 21, sample: "请求超时" },
      { code: "not_found", count: 12, sample: "对象不存在" },
      { code: "disk_full", count: 4, sample: "本地文件错误: No space left on device" },
    ];
    case "task_verify": return 3;
    case "task_diagnose":
      await new Promise((r) => setTimeout(r, 400));
      return {
        disk: {
          path: "/Volumes/Backup/photos", mount_point: "/Volumes/Backup", device: "/dev/disk4s2", model: "Samsung Portable SSD T7",
          filesystem: "ExFAT", bus: "USB", external: true, solid_state: true, usb_speed_raw: "Up to 480 Mb/s",
          usb_version: "USB 2.0（480 Mb/s）", link_limit_mb: 35, total_bytes: 1_000_204_886_016, free_bytes: 612_400_000_000, notes: [],
        },
        disk_bench: { small_files: 312, small_file_kb: 48, small_files_per_sec: 38.6, seq_mb: 256, seq_mb_per_sec: 34.1 },
        net: [
          { label: "对象存储源站", host: "photos.s3.cn-east-1.qiniucs.com", files: 600, errors: 0, bytes: 29_491_200, secs: 1.9, files_per_sec: 315.8, mb_per_sec: 14.8, avg_ms: 162.3 },
          { label: "绑定域名 cdn.example.com", host: "cdn.example.com", files: 600, errors: 0, bytes: 29_491_200, secs: 1.4, files_per_sec: 428.6, mb_per_sec: 20.1, avg_ms: 118.9 },
        ],
        bottleneck: "disk",
        verdict: "瓶颈在磁盘：目标盘每秒只能写入约 39 个文件，网络每秒能下载约 429 个。",
        tips: [
          "目标盘接在 USB 2.0（480 Mb/s） 上，理论上限约 35 MB/s。换到 USB 3 接口（蓝色或标 SS 的口）并使用 USB 3 数据线。",
          "目标盘是 ExFAT，这类文件系统在同一个文件夹里放几万个文件时，每新建一个文件都要扫描目录，越下越慢。可以先下到内置硬盘再整体拷过去，或把移动硬盘格式化成 APFS（仅 Mac 使用时）。",
          "绑定域名 cdn.example.com 比源站快 36%：可在任务选项的“下载域名”里填它（走 CDN 可能产生 CDN 流量费用）。",
        ],
        sample_files: 600, sample_avg_kb: 48,
      };
    case "task_pause": pausingUntil = Date.now() + 4000; return null;
    case "task_retry_failed": return 37;
    case "task_export": return 1000;
    case "task_delete_remote_deleted": return a.expected;
    case "task_create_download":
    case "task_create_upload": return "t-new";
    case "settings_get": return settings;
    case "settings_save": settings = a.settings; return null;
    case "settings_reset": return settings;
    case "app_info": return { version: "0.1.0", data_dir: "~/Library/Application Support/RustKodo", os: "macos", arch: "aarch64" };
    case "update_check": return { state: "up_to_date", current: "0.1.0", latest: "0.1.0", minimum: "0.1.0", notes: "", download_page: "https://github.com/luckySpro/rustkodo-browser/releases/latest" };
    default: return null;
  }
}
