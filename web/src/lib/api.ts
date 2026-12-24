// 与 Rust 端命令一一对应。浏览器预览（无 Tauri）时使用演示数据，便于截图与界面开发。
import { demoInvoke } from "./demo";

export type Mode = "kodo" | "s3";
export type ItemState = "pending" | "running" | "done" | "failed" | "skipped" | "remote_deleted" | "need_restore";
export type TaskStatus = "created" | "running" | "paused" | "completed" | "error";
export type Overwrite = "skip_same" | "always" | "never";

export interface Profile {
  id: string;
  name: string;
  mode: Mode;
  uc_url: string;
  s3_endpoint?: string | null;
  s3_region?: string | null;
  s3_path_style: boolean;
  /** S3 模式的平台；旧账号没有此字段，按“其它 S3 兼容”处理 */
  provider?: string;
  /** 只使用这些空间（子账号没有列出全部空间的权限时填写） */
  buckets?: string[];
  access_key: string;
  created_at: number;
  remark: string;
  bucket_domains: Record<string, string>;
}

export interface BucketInfo {
  name: string;
  region: string;
  created_at: number;
  remark: string;
  perm: number;
  private: boolean;
}

export interface RegionInfo { id: string; s3_id: string; label: string }

export interface RemoteObject {
  key: string;
  size: number;
  etag: string;
  mtime_ms: number;
  mime?: string | null;
  storage_class: number;
}

export interface ListPage { objects: RemoteObject[]; common_prefixes: string[]; next_marker?: string | null }

export interface TransferOptions {
  concurrency: number;
  max_concurrency: number;
  list_concurrency: number;
  multipart_threshold: number;
  part_size: number;
  part_concurrency: number;
  large_file_slots: number;
  speed_limit: number;
  overwrite: Overwrite;
  verify_hash: boolean;
  max_attempts: number;
  skip_empty_dirs: boolean;
  domain?: string | null;
  storage_class?: number | null;
  save_mode?: SaveMode;
  staging_dir?: string | null;
  staging_limit_mb?: number;
  archive_volume_mb?: number;
}

export type SaveMode = "direct" | "staging" | "archive";

export interface TaskMeta {
  id: string;
  kind: "download" | "upload";
  name: string;
  profile_id: string;
  bucket: string;
  region: string;
  remote_prefixes: string[];
  remote_base: string;
  local_paths: string[];
  options: TransferOptions;
  status: TaskStatus;
  created_at: number;
  updated_at: number;
  list_generation: number;
  list_done: boolean;
  last_listed_at: number;
  last_error?: string | null;
}

export interface StateCounts {
  pending: number; running: number; done: number; failed: number; skipped: number;
  remote_deleted: number; need_restore: number; total: number; bytes_total: number; bytes_done: number;
}

export interface ProgressSnapshot {
  bytes_per_sec: number;
  files_per_sec: number;
  session_bytes: number;
  session_files: number;
  listing: boolean;
  listed_objects: number;
  active: number;
  concurrency: number;
  avg_net_ms?: number;
  avg_disk_ms?: number;
  disk_waiting?: number;
  move_pending?: number;
  moved_files?: number;
  move_failed?: number;
  avg_move_ms?: number;
  move_error?: string | null;
  disk_stall_secs?: number;
  pausing?: boolean;
  current: [string, number, number][];
}

export interface DiskInfo {
  path: string; mount_point?: string | null; device?: string | null; model?: string | null;
  filesystem?: string | null; bus?: string | null; external?: boolean | null; solid_state?: boolean | null;
  usb_speed_raw?: string | null; usb_version?: string | null; link_limit_mb?: number | null;
  total_bytes?: number | null; free_bytes?: number | null; notes: string[];
}
export interface DiskBench { small_files: number; small_file_kb: number; small_files_per_sec: number; seq_mb: number; seq_mb_per_sec: number }
export interface NetBench {
  label: string; host: string; files: number; errors: number; bytes: number; secs: number;
  files_per_sec: number; mb_per_sec: number; avg_ms: number; first_error?: string | null;
}
export interface DiagReport {
  disk: DiskInfo; disk_bench?: DiskBench | null; disk_error?: string | null; net: NetBench[];
  bottleneck: "disk" | "network" | "balanced" | "unknown"; verdict: string; tips: string[];
  sample_files: number; sample_avg_kb: number;
}

export interface TaskSummary { meta: TaskMeta; counts: StateCounts; progress?: ProgressSnapshot | null; queued: boolean }

export interface Item {
  id: number; key: string; size: number; etag: string; mtime_ms: number; storage_class: number;
  state: ItemState; attempts: number; error_code?: string | null; error_message?: string | null;
  local_rel_path?: string | null; bytes_done: number; updated_at: number;
}

export interface Page { items: Item[]; total: number }
export interface PageQuery { state?: ItemState | null; search?: string | null; offset: number; limit: number }
export interface ErrorGroup { code: string; count: number; sample: string }

export interface Settings {
  language: string;
  theme: string;
  accent: string;
  download_dir: string;
  max_running_tasks: number;
  download_limit_kb: number;
  upload_limit_kb: number;
  download: TransferOptions;
  upload: TransferOptions;
  resume_on_start: boolean;
  page_size: number;
  check_update: boolean;
}

export interface AppInfo { version: string; data_dir: string; os: string; arch: string }
export interface UpdateStatus {
  state: "up_to_date" | "optional" | "required" | "unknown";
  current: string; latest?: string | null; minimum?: string | null; notes: string; download_page: string; error?: string | null;
}

export type OpKind =
  | { kind: "delete" }
  | { kind: "move"; to_prefix?: string | null; to_key?: string | null }
  | { kind: "copy"; to_prefix?: string | null; to_key?: string | null }
  | { kind: "rename"; to: string }
  | { kind: "change_type"; storage_class: number }
  | { kind: "restore"; days: number };

export interface OpProgress {
  job_id: string; total: number; done: number; failed: number; listing: boolean; finished: boolean; errors: [string, string][];
}

export const isTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export async function call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  if (isTauri) {
    const { invoke } = await import("@tauri-apps/api/core");
    return invoke<T>(cmd, args);
  }
  return demoInvoke(cmd, args) as Promise<T>;
}

export async function listen<T>(event: string, cb: (payload: T) => void): Promise<() => void> {
  if (isTauri) {
    const { listen } = await import("@tauri-apps/api/event");
    return listen<T>(event, (e) => cb(e.payload));
  }
  const handler = (e: Event) => cb((e as CustomEvent<T>).detail);
  window.addEventListener(`demo:${event}`, handler);
  return () => window.removeEventListener(`demo:${event}`, handler);
}

export async function pickDirectory(defaultPath?: string): Promise<string | null> {
  if (!isTauri) return defaultPath || "/Users/demo/Downloads";
  const { open } = await import("@tauri-apps/plugin-dialog");
  const r = await open({ directory: true, defaultPath });
  return typeof r === "string" ? r : null;
}

export async function pickFiles(directory: boolean): Promise<string[]> {
  if (!isTauri) return directory ? ["/Users/demo/Pictures/2024"] : ["/Users/demo/Desktop/report.pdf"];
  const { open } = await import("@tauri-apps/plugin-dialog");
  const r = await open({ directory, multiple: true });
  if (!r) return [];
  return Array.isArray(r) ? r : [r];
}

export async function pickOpenFile(filters?: { name: string; extensions: string[] }[]): Promise<string | null> {
  if (!isTauri) return "/Users/demo/keys.csv";
  const { open } = await import("@tauri-apps/plugin-dialog");
  const r = await open({ multiple: false, filters });
  return typeof r === "string" ? r : null;
}

export async function pickSaveFile(defaultPath: string): Promise<string | null> {
  if (!isTauri) return `/Users/demo/${defaultPath}`;
  const { save } = await import("@tauri-apps/plugin-dialog");
  return save({ defaultPath, filters: [{ name: "CSV", extensions: ["csv"] }] });
}

export async function openPath(path: string): Promise<void> {
  if (!isTauri) return;
  const { openPath } = await import("@tauri-apps/plugin-opener");
  await openPath(path);
}

export async function openUrl(url: string): Promise<void> {
  if (!isTauri) {
    window.open(url, "_blank");
    return;
  }
  const { openUrl } = await import("@tauri-apps/plugin-opener");
  await openUrl(url);
}

export async function copyText(text: string): Promise<void> {
  await navigator.clipboard.writeText(text);
}
