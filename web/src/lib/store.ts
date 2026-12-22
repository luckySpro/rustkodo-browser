// 全局状态（无第三方状态库）：账号、设置、任务轮询、提示。
import { computed, reactive } from "vue";
import { call, type Profile, type Settings, type TaskSummary } from "./api";
import { setLang } from "../i18n";

interface Toast { id: number; text: string; kind: "ok" | "danger" | "info" }

export const store = reactive({
  ready: false,
  profiles: [] as Profile[],
  activeId: null as string | null,
  settings: null as Settings | null,
  tasks: [] as TaskSummary[],
  toasts: [] as Toast[],
  bucket: "" as string,
  prefix: "" as string,
});

export const activeProfile = computed(() => store.profiles.find((p) => p.id === store.activeId) || null);
export const runningCount = computed(() => store.tasks.filter((t) => t.meta.status === "running").length);
export const globalSpeed = computed(() => {
  let down = 0;
  let up = 0;
  for (const t of store.tasks) {
    const s = t.progress?.bytes_per_sec ?? 0;
    if (t.meta.kind === "download") down += s;
    else up += s;
  }
  return { down, up };
});

let toastId = 0;
export function toast(text: string, kind: Toast["kind"] = "ok") {
  const id = ++toastId;
  store.toasts.push({ id, text, kind });
  setTimeout(() => {
    const i = store.toasts.findIndex((t) => t.id === id);
    if (i >= 0) store.toasts.splice(i, 1);
  }, kind === "danger" ? 6000 : 3000);
}

export function errText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
}

export async function loadProfiles() {
  const r = await call<{ profiles: Profile[]; active: string | null }>("profiles_list");
  store.profiles = r.profiles;
  store.activeId = r.active;
}

export function applyAppearance(s: Settings) {
  const root = document.documentElement;
  const dark = s.theme === "dark" || (s.theme === "system" && matchMedia("(prefers-color-scheme: dark)").matches);
  root.dataset.theme = dark ? "dark" : "light";
  root.dataset.accent = s.accent || "cangl";
  setLang(s.language);
}

export async function loadSettings() {
  store.settings = await call<Settings>("settings_get");
  applyAppearance(store.settings);
}

export async function saveSettings(s: Settings) {
  await call("settings_save", { settings: s });
  store.settings = JSON.parse(JSON.stringify(s));
  applyAppearance(s);
}

let pollTimer: number | undefined;
/** 任务详情里选中的选项卡，按任务 id 记住。 */
export const tabMemory = new Map<string, any>();
/** 任务连续几次没出现在列表里。清单库正忙时某次读取可能失败，偶尔缺一次不代表任务被删了。 */
const misses = new Map<string, number>();
/** 已确认删除的任务，不再保留。 */
export function forgetTask(id: string) {
  misses.delete(id);
  tabMemory.delete(id);
  store.tasks = store.tasks.filter((t) => t.meta.id !== id);
}
export async function refreshTasks() {
  try {
    const fresh = await call<TaskSummary[]>("tasks_list");
    const seen = new Set(fresh.map((t) => t.meta.id));
    for (const id of seen) misses.delete(id);
    // 刚才还在、这次缺席的任务先保留最多 3 次，避免详情页被关掉重建（选项卡跳回第一个、未保存的选项丢失）
    const kept = store.tasks.filter((t) => {
      if (seen.has(t.meta.id)) return false;
      const n = (misses.get(t.meta.id) ?? 0) + 1;
      misses.set(t.meta.id, n);
      return n <= 3;
    });
    store.tasks = kept.length ? [...fresh, ...kept].sort((a, b) => b.meta.created_at - a.meta.created_at) : fresh;
  } catch {
    /* 下次再试 */
  }
}

export function startPolling() {
  const loop = async () => {
    await refreshTasks();
    const busy = store.tasks.some((t) => t.meta.status === "running" || t.queued);
    pollTimer = window.setTimeout(loop, busy ? 700 : 2500);
  };
  clearTimeout(pollTimer);
  loop();
}

export async function init() {
  await Promise.all([loadProfiles(), loadSettings()]);
  matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => store.settings && applyAppearance(store.settings));
  startPolling();
  store.ready = true;
}
