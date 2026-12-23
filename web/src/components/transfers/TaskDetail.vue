<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import Icon from "../Icon.vue";
import Modal from "../Modal.vue";
import SaveModeField from "../SaveModeField.vue";
import ManifestTable from "./ManifestTable.vue";
import DiagnoseDialog from "./DiagnoseDialog.vue";
import { call, openPath, pickSaveFile, type ErrorGroup, type ItemState, type TaskSummary, type TransferOptions } from "../../lib/api";
import { errText, forgetTask, refreshTasks, tabMemory, toast } from "../../lib/store";
import { bytes, date, duration, num, pct } from "../../lib/format";

const props = defineProps<{ task: TaskSummary }>();
const emit = defineEmits<{ back: [] }>();
const { t } = useI18n();

type Tab = "manifest" | "failed" | "deleted" | "options";
// 选中的选项卡按任务记住：列表刷新导致组件重建时不会跳回第一个选项卡
const tab = ref<Tab>(tabMemory.get(props.task.meta.id) ?? "manifest");
watch(tab, (v) => tabMemory.set(props.task.meta.id, v));
const stateFilter = ref<ItemState | null>(null);
const search = ref("");
const errors = ref<ErrorGroup[]>([]);
const busy = ref(false);
const confirm = ref<null | "remove" | "deleteLocal">(null);
const diagOpen = ref(false);
const typed = ref("");
const deletedTable = ref<InstanceType<typeof ManifestTable>>();
const manifestTable = ref<InstanceType<typeof ManifestTable>>();

const m = computed(() => props.task.meta);
const c = computed(() => props.task.counts);
const p = computed(() => props.task.progress);
const running = computed(() => m.value.status === "running");
const live = computed(() => running.value || props.task.queued);
const finished = computed(() => c.value.done + c.value.skipped);
const remain = computed(() => c.value.pending + c.value.running);
const eta = computed(() => {
  if (!p.value || !running.value) return Infinity;
  const byBytes = p.value.bytes_per_sec > 0 ? (c.value.bytes_total - c.value.bytes_done) / p.value.bytes_per_sec : Infinity;
  const byFiles = p.value.files_per_sec > 0 ? remain.value / p.value.files_per_sec : Infinity;
  return p.value.listing ? Infinity : Math.max(isFinite(byBytes) ? byBytes : 0, isFinite(byFiles) ? byFiles : 0) || Infinity;
});
// 磁盘跟不上网络：已下载完、排队等写盘的文件占在途数的三成以上
const diskBound = computed(() => !!p.value && running.value && (p.value.disk_waiting ?? 0) > Math.max(4, p.value.active * 0.3));
const from = computed(() => (m.value.kind === "download" ? `${m.value.bucket}/${m.value.remote_prefixes.join(", ") || ""}` : m.value.local_paths.join(", ")));
const to = computed(() => (m.value.kind === "download" ? m.value.local_paths[0] : `${m.value.bucket}/${m.value.remote_base}`));

const chips = computed(() => ([
  { s: null, n: c.value.total },
  { s: "pending", n: c.value.pending },
  { s: "running", n: c.value.running },
  { s: "done", n: c.value.done },
  { s: "skipped", n: c.value.skipped },
  { s: "failed", n: c.value.failed },
  { s: "need_restore", n: c.value.need_restore },
  { s: "remote_deleted", n: c.value.remote_deleted },
] as { s: ItemState | null; n: number }[]).filter((x) => x.s === null || x.n > 0 || x.s === stateFilter.value));

async function act(fn: () => Promise<unknown>, ok?: (r: any) => string) {
  busy.value = true;
  try {
    const r = await fn();
    if (ok) toast(ok(r));
    await refreshTasks();
  } catch (e) {
    toast(errText(e), "danger");
  } finally {
    busy.value = false;
  }
}

const start = () => act(() => call("task_start", { id: m.value.id }));
// 点下去立刻显示"正在暂停"，等后台把进行中的文件收尾；任务停下后自动恢复
const pauseClicked = ref("");
const pausing = computed(() => running.value && (!!p.value?.pausing || pauseClicked.value === m.value.id));
watch(running, (r) => { if (!r) pauseClicked.value = ""; });
const pause = () => { pauseClicked.value = m.value.id; return act(() => call("task_pause", { id: m.value.id })); };
const sync = () => act(() => call("task_sync", { id: m.value.id }), () => t("transfers.syncStarted"));
const verify = (strict: boolean) =>
  act(() => call<number>("task_verify", { id: m.value.id, strict }), (n: number) => (n ? t("transfers.verifyResult", { n }) : t("transfers.noVerifyIssue")));
const retryFailed = () => act(() => call<number>("task_retry_failed", { id: m.value.id }), (n: number) => t("transfers.retryResult", { n }));
async function exportCsv(state: ItemState | null) {
  const path = await pickSaveFile(`${m.value.name}${state ? "-" + state : ""}.csv`);
  if (!path) return;
  act(() => call<number>("task_export", { id: m.value.id, path, state }), (n: number) => t("transfers.exportDone", { n: num(n) }));
}
async function remove() {
  confirm.value = null;
  const id = m.value.id;
  await act(async () => { await call("task_remove", { id }); forgetTask(id); });
  emit("back");
}
async function deleteLocal() {
  const n = c.value.remote_deleted;
  confirm.value = null;
  typed.value = "";
  await act(() => call<number>("task_delete_remote_deleted", { id: m.value.id, expected: n }), (r: number) => t("transfers.deleteDone", { n: num(r) }));
  deletedTable.value?.reset();
}

async function loadErrors() {
  try {
    errors.value = await call<ErrorGroup[]>("task_errors", { id: m.value.id });
  } catch {
    errors.value = [];
  }
}
watch(() => [tab.value, c.value.failed], () => tab.value === "failed" && loadErrors());
onMounted(() => {
  if (!tabMemory.has(m.value.id) && c.value.failed && !running.value) tab.value = "failed";
});

// 任务选项
// 列表每秒刷新一次，只有服务端的选项真的变了、且用户没有未保存的修改时才同步，避免选中的保存方式被刷回去
const o = reactive<TransferOptions>({ ...m.value.options });
const serverOpts = computed(() => JSON.stringify(m.value.options));
let synced = serverOpts.value;
const dirty = computed(() => JSON.stringify(o) !== synced);
watch(serverOpts, (v) => {
  if (!dirty.value) Object.assign(o, JSON.parse(v));
  synced = v;
});
const saveOptions = () => act(async () => {
  await call("task_update_options", { id: m.value.id, options: { ...o } });
  synced = JSON.stringify(o);
}, () => t("settings.saved"));

const statusKey = computed(() => (props.task.queued && !running.value ? "queued" : pausing.value ? "pausing" : m.value.status === "completed" && c.value.failed + c.value.need_restore > 0 ? "partial" : m.value.status));
const version = computed(() => `${m.value.status}:${c.value.done}:${c.value.failed}:${c.value.pending}:${c.value.remote_deleted}`);
const pill = computed(() => ({ running: "info", pausing: "warn", queued: "neutral", created: "neutral", paused: "warn", completed: "ok", partial: "warn", error: "danger" } as Record<string, string>)[statusKey.value]);
const canDeleteLocal = computed(() => m.value.kind === "download" && m.value.list_done && c.value.remote_deleted > 0 && !running.value);
</script>

<template>
  <div class="td">
    <header class="dh">
      <button class="btn ghost sm icon back" :aria-label="t('common.back')" @click="emit('back')"><Icon name="chevron" :size="14" style="transform: rotate(180deg)" /></button>
      <div class="grow">
        <div class="where muted"><span>{{ t("nav.transfers") }}</span><Icon name="chevron" :size="11" /><span>{{ m.kind === "download" ? t("transfers.downloads") : t("transfers.uploads") }}</span><Icon name="chevron" :size="11" /><b class="ellipsis">{{ m.name }}</b><template v-if="tab"><Icon name="chevron" :size="11" /><span>{{ t(`transfers.tab.${tab}`) }}</span></template></div>
        <div class="row"><h2 class="ellipsis">{{ m.name }}</h2><span class="pill" :class="pill">{{ t(`transfers.status.${statusKey}`) }}</span>
          <span v-if="m.list_generation > 1" class="pill neutral">{{ t("transfers.generation", { n: m.list_generation }) }}</span></div>
        <div class="path row muted"><span class="ellipsis mono" :title="from">{{ from }}</span><Icon name="chevron" :size="12" /><span class="ellipsis mono" :title="to">{{ to }}</span></div>
      </div>
      <div class="acts">
        <button v-if="pausing" class="btn" disabled><span class="spin" aria-hidden="true" /> {{ t("transfers.act.pausing") }}</button>
        <button v-else-if="running || task.queued" class="btn" :disabled="busy" @click="pause"><Icon name="pause" /> {{ t("transfers.act.pause") }}</button>
        <button v-else-if="m.status === 'completed' && c.failed + c.need_restore" class="btn primary" :disabled="busy" @click="retryFailed"><Icon name="refresh" /> {{ t("transfers.act.retry") }}</button>
        <button v-else-if="m.status !== 'completed'" class="btn primary" :disabled="busy" @click="start"><Icon name="play" /> {{ m.status === "created" ? t("transfers.act.start") : t("transfers.act.resume") }}</button>
        <button class="btn" :class="{ primary: m.status === 'completed' && !(c.failed + c.need_restore) }" :disabled="busy || running" :title="t('transfers.syncHint')" @click="sync"><Icon name="sync" /> {{ t("transfers.act.sync") }}</button>
        <button v-if="m.kind === 'download'" class="btn" :disabled="busy" @click="diagOpen = true"><Icon name="bolt" /> {{ t("diag.button") }}</button>
        <button v-if="m.kind === 'download'" class="btn icon" :title="t('transfers.act.reveal')" @click="openPath(m.local_paths[0])"><Icon name="folder" /></button>
        <div class="more">
          <button class="btn icon" :title="t('common.more')"><Icon name="more" /></button>
          <div class="menu card">
            <button v-if="m.kind === 'download'" :disabled="busy || running" @click="verify(false)"><Icon name="shield" :size="14" /> {{ t("transfers.act.verify") }}</button>
            <button v-if="m.kind === 'download'" :disabled="busy || running" @click="verify(true)"><Icon name="shield" :size="14" /> {{ t("transfers.act.verifyStrict") }}</button>
            <button :disabled="busy" @click="exportCsv(null)"><Icon name="export" :size="14" /> {{ t("transfers.act.export") }}</button>
            <hr />
            <button class="danger" :disabled="busy" @click="confirm = 'remove'"><Icon name="trash" :size="14" /> {{ t("transfers.act.remove") }}</button>
          </div>
        </div>
      </div>
    </header>

    <div v-if="m.last_error && m.status === 'error'" class="banner danger"><Icon name="alert" :size="16" /><span class="selectable">{{ t("transfers.lastError") }}: {{ m.last_error }}</span></div>

    <section class="overview card">
      <div class="big">
        <div class="row">
          <span class="pctv num">{{ pct(finished, c.total).toFixed(c.total > 10000 ? 2 : 1) }}%</span>
          <span class="muted num">{{ num(finished) }} / {{ num(c.total) }}<template v-if="p?.listing"> · {{ t("transfers.status.listing") }}</template></span>
          <span class="spacer" />
          <span class="muted num">{{ bytes(c.bytes_done) }} / {{ bytes(c.bytes_total) }}</span>
        </div>
        <div class="bar"><i class="done" :style="{ width: pct(c.done, c.total) + '%' }" /><i class="skip" :style="{ width: pct(c.skipped, c.total) + '%' }" /><i class="fail" :style="{ width: pct(c.failed + c.need_restore, c.total) + '%' }" /></div>
      </div>
      <div class="tiles">
        <div class="tile"><span>{{ t("transfers.stat.speed") }}</span><b class="num">{{ running && p ? bytes(p.bytes_per_sec) + t("units.perSec") : "—" }}</b></div>
        <div class="tile"><span>{{ t("transfers.stat.fps") }}</span><b class="num">{{ running && p ? num(Math.round(p.files_per_sec)) : "—" }}</b></div>
        <div class="tile"><span>{{ t("transfers.stat.eta") }}</span><b class="num">{{ duration(eta, t) }}</b></div>
        <div class="tile"><span>{{ t("transfers.stat.concurrency") }}</span><b class="num">{{ running && p ? `${p.active} / ${p.concurrency}` : m.options.concurrency }}</b></div>
        <div class="tile"><span>{{ t("transfers.stat.remain") }}</span><b class="num">{{ num(remain) }}</b></div>
        <div class="tile" :class="{ bad: c.failed }"><span>{{ t("transfers.stat.failed") }}</span><b class="num">{{ num(c.failed + c.need_restore) }}</b></div>
        <div class="tile"><span>{{ t("transfers.stat.skipped") }}</span><b class="num">{{ num(c.skipped) }}</b></div>
        <div class="tile" :class="{ warn: c.remote_deleted }"><span>{{ t("transfers.stat.remoteDeleted") }}</span><b class="num">{{ num(c.remote_deleted) }}</b></div>
      </div>
      <div v-if="running && p && (p.disk_stall_secs ?? 0) > 0" class="stall">
        <Icon name="alert" :size="15" />
        <span>{{ t("diag.stall", { n: p.disk_stall_secs }) }}</span>
      </div>
      <!-- 运行时这一行始终占位，数值没有时显示 0，避免整块区域随刷新忽高忽低 -->
      <div v-if="running && p" class="split" :class="{ warn: diskBound }">
        <Icon :name="diskBound ? 'alert' : 'clock'" :size="14" />
        <span>{{ t("diag.live", { net: p.avg_net_ms ?? 0, disk: p.avg_disk_ms ?? 0, wait: p.disk_waiting ?? 0 }) }}</span>
        <b v-if="diskBound">{{ t("diag.liveDiskBound") }}</b>
      </div>
      <div v-if="p && ((p.move_pending ?? 0) > 0 || (p.moved_files ?? 0) > 0 || (p.move_failed ?? 0) > 0)" class="split" :class="{ warn: (p.move_failed ?? 0) > 0 }">
        <Icon name="move" :size="14" />
        <span>{{ t("save.live", { pending: (p.move_pending ?? 0).toLocaleString(), moved: (p.moved_files ?? 0).toLocaleString(), ms: p.avg_move_ms ?? 0 }) }}</span>
        <b v-if="(p.move_failed ?? 0) > 0" :title="p.move_error ?? ''">{{ t("save.liveFailed", { n: p.move_failed }) }}</b>
      </div>
      <!-- 正在传输的文件固定 4 行：小文件一闪而过，行数随刷新变化会让下面的内容上下跳 -->
      <div v-if="running && p" class="current">
        <div v-for="[k, done, size] in p.current.slice(0, 4)" :key="k" class="cur">
          <span class="ellipsis mono">{{ k }}</span>
          <div class="mini"><i :style="{ width: pct(done, size) + '%' }" /></div>
          <span class="num muted">{{ bytes(done) }} / {{ bytes(size) }}</span>
        </div>
        <div v-for="i in 4 - Math.min(4, p.current.length)" :key="'blank' + i" class="cur blank" aria-hidden="true"><span>&nbsp;</span></div>
      </div>
    </section>

    <nav class="tabs">
      <button :class="{ on: tab === 'manifest' }" @click="tab = 'manifest'">{{ t("transfers.tab.manifest") }}</button>
      <button :class="{ on: tab === 'failed' }" @click="tab = 'failed'">{{ t("transfers.tab.failed") }}<span v-if="c.failed + c.need_restore" class="tc bad">{{ num(c.failed + c.need_restore) }}</span></button>
      <button v-if="m.kind === 'download'" :class="{ on: tab === 'deleted' }" @click="tab = 'deleted'">{{ t("transfers.tab.deleted") }}<span v-if="c.remote_deleted" class="tc warn">{{ num(c.remote_deleted) }}</span></button>
      <button :class="{ on: tab === 'options' }" @click="tab = 'options'">{{ t("transfers.tab.options") }}</button>
    </nav>

    <section v-if="tab === 'manifest'" class="tabbody">
      <div class="row wrap">
        <button v-for="x in chips" :key="x.s ?? 'all'" class="chip" :class="{ active: stateFilter === x.s }" @click="stateFilter = x.s">
          {{ x.s ? t(`transfers.st.${x.s}`) : t("transfers.allStates") }} <span class="count">{{ num(x.n) }}</span>
        </button>
        <span class="spacer" />
        <div class="search"><Icon name="search" :size="14" /><input v-model="search" :placeholder="t('transfers.searchKey')" /></div>
      </div>
      <ManifestTable ref="manifestTable" :task-id="m.id" :state="stateFilter" :search="search" :live="live" :version="version" retryable />
    </section>

    <section v-else-if="tab === 'failed'" class="tabbody">
      <div class="row wrap">
        <button class="btn primary" :disabled="busy || !(c.failed + c.need_restore)" @click="retryFailed"><Icon name="refresh" /> {{ t("transfers.act.retry") }}</button>
        <button class="btn" :disabled="busy || !c.failed" @click="exportCsv('failed')"><Icon name="export" /> {{ t("transfers.exportFailed") }}</button>
      </div>
      <div v-if="errors.length" class="groups">
        <div v-for="g in errors" :key="g.code" class="group card">
          <div class="row"><Icon name="alert" :size="15" class="danger-t" /><b>{{ t(`transfers.errors.${g.code}`) }}</b><span class="pill danger num">{{ num(g.count) }}</span></div>
          <div class="muted mono sample ellipsis" :title="g.sample">{{ g.sample }}</div>
          <div v-if="t(`transfers.errorHints.${g.code}`) !== `transfers.errorHints.${g.code}`" class="hint">{{ t(`transfers.errorHints.${g.code}`) }}</div>
        </div>
      </div>
      <ManifestTable :task-id="m.id" state="failed" search="" :live="live" :version="version" retryable />
    </section>

    <section v-else-if="tab === 'deleted'" class="tabbody">
      <div class="banner warn"><Icon name="alert" :size="16" /><span>{{ t("transfers.deletedIntro") }}</span></div>
      <div class="row wrap">
        <button class="btn danger" :disabled="busy || !canDeleteLocal" @click="confirm = 'deleteLocal'"><Icon name="trash" /> {{ t("transfers.deleteLocal") }}</button>
        <button class="btn" :disabled="busy || !c.remote_deleted" @click="exportCsv('remote_deleted')"><Icon name="export" /> {{ t("transfers.act.export") }}</button>
        <span v-if="c.remote_deleted && !m.list_done" class="muted small">{{ t("transfers.deleteNeedsList") }}</span>
      </div>
      <ManifestTable ref="deletedTable" :task-id="m.id" state="remote_deleted" search="" :live="false" :version="version" />
    </section>

    <section v-else class="tabbody opts">
      <p class="muted small">{{ t("transfers.optionsHint") }}</p>
      <div class="grid">
        <div class="field"><label>{{ t("download.concurrency") }}: {{ o.concurrency }}</label><input v-model.number="o.concurrency" type="range" min="1" max="256" /></div>
        <div class="field"><label>{{ t("download.maxConcurrency") }}: {{ o.max_concurrency }}</label><input v-model.number="o.max_concurrency" type="range" :min="o.concurrency" max="512" /></div>
        <div class="field"><label>{{ t("settings.partConcurrency") }}: {{ o.part_concurrency }}</label><input v-model.number="o.part_concurrency" type="range" min="1" max="16" /></div>
        <div class="field"><label>{{ t("settings.maxAttempts") }}</label><input v-model.number="o.max_attempts" class="input" type="number" min="1" max="20" /></div>
        <div class="field"><label>{{ t("download.conflict") }}</label>
          <select v-model="o.overwrite" class="input">
            <option value="skip_same">{{ t("download.skipSame") }}</option><option value="always">{{ t("download.always") }}</option><option value="never">{{ t("download.never") }}</option>
          </select>
        </div>
        <label v-if="m.kind === 'download'" class="row check"><input v-model="o.verify_hash" type="checkbox" /> {{ t("download.verify") }}</label>
      </div>
      <SaveModeField v-if="m.kind === 'download'" :o="o" />
      <div class="row"><button class="btn primary" :disabled="busy" @click="saveOptions">{{ t("common.save") }}</button></div>
      <dl class="meta-list">
        <dt>{{ t("transfers.from") }}</dt><dd class="mono selectable">{{ from }}</dd>
        <dt>{{ t("transfers.to") }}</dt><dd class="mono selectable">{{ to }}</dd>
        <dt>{{ t("transfers.created") }}</dt><dd class="num">{{ date(m.created_at) }}</dd>
        <dt>{{ t("transfers.lastListed") }}</dt><dd class="num">{{ date(m.last_listed_at) }}</dd>
        <dt>ID</dt><dd class="mono selectable">{{ m.id }}</dd>
      </dl>
    </section>

    <DiagnoseDialog v-if="diagOpen" :task-id="m.id" :running="running" @close="diagOpen = false" />
    <Modal v-if="confirm === 'remove'" :title="t('transfers.act.remove')" :width="440" @close="confirm = null">
      <p class="p">{{ t("transfers.removeConfirm", { name: m.name }) }}</p>
      <template #footer>
        <button class="btn ghost" @click="confirm = null">{{ t("common.cancel") }}</button>
        <button class="btn danger solid" @click="remove">{{ t("common.delete") }}</button>
      </template>
    </Modal>
    <Modal v-if="confirm === 'deleteLocal'" :title="t('transfers.deleteConfirmTitle', { n: num(c.remote_deleted) })" :width="480" @close="confirm = null; typed = ''">
      <div class="banner danger"><Icon name="alert" :size="16" /><span>{{ t("transfers.deleteConfirmBody", { n: c.remote_deleted, dir: m.local_paths[0] }) }}</span></div>
      <input v-model="typed" class="input mono" :placeholder="t('transfers.deleteConfirmPh', { n: c.remote_deleted })" @keydown.enter="typed.trim() === String(c.remote_deleted) && deleteLocal()" />
      <template #footer>
        <button class="btn ghost" @click="confirm = null; typed = ''">{{ t("common.cancel") }}</button>
        <button class="btn danger solid" :disabled="typed.trim() !== String(c.remote_deleted)" @click="deleteLocal"><Icon name="trash" /> {{ t("transfers.deleteLocal") }}</button>
      </template>
    </Modal>
  </div>
</template>

<style scoped>
.td { display: flex; flex-direction: column; gap: 12px; padding: 16px 20px; min-height: 0; height: 100%; overflow: auto; }
.dh { display: flex; align-items: flex-start; gap: 10px; }
.dh h2 { font-size: 18px; }
.back { display: none; margin-top: 2px; }
.path { font-size: 12px; gap: 4px; margin-top: 4px; }
.acts { display: flex; gap: 6px; align-items: center; flex-wrap: wrap; justify-content: flex-end; }
.more { position: relative; }
.more .menu { display: none; position: absolute; right: 0; top: 34px; z-index: 30; width: 200px; padding: 4px; box-shadow: var(--shadow); flex-direction: column; }
.more:focus-within .menu, .more:hover .menu { display: flex; }
.menu button { display: flex; gap: 8px; align-items: center; padding: 7px 10px; border: 0; background: none; border-radius: 6px; cursor: pointer; text-align: left; color: var(--text); }
.menu button:hover:not(:disabled) { background: var(--inset); }
.menu button:disabled { opacity: .45; cursor: not-allowed; }
.menu button.danger { color: var(--danger); }
.menu hr { border: 0; border-top: 1px solid var(--line); margin: 4px 0; width: 100%; }
.split { display: flex; align-items: center; gap: 8px; font-size: 12px; color: var(--text-3); flex-wrap: nowrap; }
.split > span { min-width: 0; }
.split > :first-child { flex: none; }
.split.warn { color: var(--warn); }
.stall { display: flex; gap: 8px; align-items: flex-start; padding: 8px 12px; border-radius: var(--radius-sm); background: var(--danger-bg); color: var(--danger); font-size: 12px; line-height: 1.5; overflow-wrap: anywhere; }
.banner { display: flex; gap: 8px; align-items: flex-start; padding: 10px 12px; border-radius: var(--radius-sm); font-size: 12px; overflow-wrap: anywhere; }
.banner.danger { background: var(--danger-bg); color: var(--danger); }
.banner.warn { background: var(--warn-bg); color: var(--warn); }
.overview { padding: 14px 16px; display: flex; flex-direction: column; gap: 14px; flex: none; }
.big { display: flex; flex-direction: column; gap: 8px; }
.pctv { font-family: var(--font-serif); font-size: 26px; font-weight: 700; color: var(--accent); line-height: 1; }
.big .row { align-items: baseline; flex-wrap: wrap; }
.bar { display: flex; height: 8px; border-radius: 4px; background: var(--inset); overflow: hidden; }
.bar i { display: block; position: static; height: 100%; border-radius: 0; transition: width .3s; }
.bar .done { background: var(--accent); }
.bar .skip { background: color-mix(in srgb, var(--accent) 45%, var(--inset)); }
.bar .fail { background: var(--danger); }
.tiles { display: grid; grid-template-columns: repeat(auto-fill, minmax(120px, 1fr)); gap: 8px; }
.tile { display: flex; flex-direction: column; gap: 2px; padding: 8px 10px; border-radius: var(--radius-sm); background: var(--inset); min-width: 0; }
.tile span { font-size: 11px; color: var(--text-3); }
.tile b { font-size: 15px; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.tile.bad b { color: var(--danger); }
.tile.warn b { color: var(--warn); }
.current { display: flex; flex-direction: column; gap: 6px; }
.cur { display: grid; grid-template-columns: minmax(0, 1fr) 120px 150px; gap: 10px; align-items: center; font-size: 12px; }
.cur .num { text-align: right; }
.cur { min-height: 18px; }
.cur.blank { visibility: hidden; }
.mini { height: 4px; border-radius: 2px; background: var(--inset); overflow: hidden; }
.mini i { display: block; height: 100%; background: var(--info); }
.tabs { flex: none; }
.tc { margin-left: 6px; font-size: 11px; padding: 0 6px; border-radius: 999px; font-variant-numeric: tabular-nums; }
.tc.bad { background: var(--danger-bg); color: var(--danger); }
.tc.warn { background: var(--warn-bg); color: var(--warn); }
.tabbody { display: flex; flex-direction: column; gap: 10px; min-height: 360px; flex: 1; }
.wrap { flex-wrap: wrap; gap: 6px; }
.search { display: flex; align-items: center; gap: 6px; border: 1px solid var(--line); border-radius: var(--radius-sm); padding: 0 8px; height: 28px; background: var(--surface); color: var(--text-3); width: 220px; }
.search input { border: 0; outline: 0; background: transparent; width: 100%; min-width: 0; color: var(--text); user-select: text; }
.groups { display: grid; grid-template-columns: repeat(auto-fill, minmax(240px, 1fr)); gap: 8px; }
.group { padding: 10px 12px; display: flex; flex-direction: column; gap: 4px; min-width: 0; }
.group .pill { margin-left: auto; }
.sample { font-size: 11px; }
.hint { font-size: 12px; color: var(--text-2); }
.danger-t { color: var(--danger); }
.small { font-size: 12px; margin: 0; }
.opts .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(240px, 1fr)); gap: 14px 20px; }
.check { gap: 8px; font-size: 12px; }
input[type="range"] { accent-color: var(--accent); }
.meta-list { display: grid; grid-template-columns: 100px minmax(0, 1fr); gap: 6px 12px; font-size: 12px; margin: 8px 0 0; }
.meta-list dt { color: var(--text-3); }
.meta-list dd { margin: 0; overflow-wrap: anywhere; }
.p { margin: 0; }
@media (max-width: 900px) {
  .back { display: inline-flex; }
  .dh { flex-wrap: wrap; }
  .acts { width: 100%; justify-content: flex-start; }
  .cur { grid-template-columns: minmax(0, 1fr) 90px; }
  .cur .num { display: none; }
  .search { width: 100%; }
}
.spin { display: inline-block; width: 13px; height: 13px; border: 2px solid var(--line); border-top-color: var(--accent); border-radius: 50%; animation: td-spin 0.8s linear infinite; }
@keyframes td-spin { to { transform: rotate(360deg); } }
.where { display: flex; align-items: center; gap: 4px; font-size: 11px; min-width: 0; margin-bottom: 2px; }
.where b { color: var(--text-2); font-weight: 600; max-width: 260px; }
</style>
