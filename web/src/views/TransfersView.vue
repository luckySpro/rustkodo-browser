<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import { useRoute, useRouter } from "vue-router";
import Icon from "../components/Icon.vue";
import DownloadDialog from "../components/DownloadDialog.vue";
import TaskDetail from "../components/transfers/TaskDetail.vue";
import { call, type TaskSummary } from "../lib/api";
import { errText, refreshTasks, store, toast } from "../lib/store";
import { bytes, num, pct } from "../lib/format";

const { t } = useI18n();
const route = useRoute();
const router = useRouter();
const kind = ref<"all" | "download" | "upload">("all");
const fromList = ref(false);

const shown = computed(() =>
  store.tasks
    .filter((x) => kind.value === "all" || x.meta.kind === kind.value)
    .slice()
    .sort((a, b) => rank(a) - rank(b) || b.meta.created_at - a.meta.created_at),
);
const selectedId = computed(() => (route.params.id as string) || "");
const selected = computed(() => store.tasks.find((x) => x.meta.id === selectedId.value) || null);

function rank(s: TaskSummary) {
  if (s.meta.status === "running") return 0;
  if (s.queued) return 1;
  if (s.meta.status === "error" || s.meta.status === "paused" || s.meta.status === "created") return 2;
  return 3;
}

// 宽屏下没有选中时自动打开第一个任务
watch(shown, (list) => {
  if (!selectedId.value && list.length && window.innerWidth > 900) router.replace(`/transfers/${list[0].meta.id}`);
}, { immediate: true });

function statusKey(s: TaskSummary) {
  if (s.queued && s.meta.status !== "running") return "queued";
  if (s.meta.status === "running" && s.progress?.pausing) return "pausing";
  if (s.meta.status === "running" && s.progress?.listing && !s.counts.total) return "listing";
  if (s.meta.status === "completed" && s.counts.failed + s.counts.need_restore > 0) return "partial";
  return s.meta.status;
}
function statusPill(s: TaskSummary) {
  return ({ running: "info", listing: "info", pausing: "warn", queued: "neutral", created: "neutral", paused: "warn", completed: "ok", partial: "warn", error: "danger" } as Record<string, string>)[statusKey(s)];
}

async function all(cmd: "tasks_start_all" | "tasks_pause_all") {
  try {
    await call(cmd);
    await refreshTasks();
  } catch (e) {
    toast(errText(e), "danger");
  }
}
const counts = computed(() => ({
  all: store.tasks.length,
  download: store.tasks.filter((x) => x.meta.kind === "download").length,
  upload: store.tasks.filter((x) => x.meta.kind === "upload").length,
}));
</script>

<template>
  <div class="tv" :class="{ detail: !!selectedId }">
    <section class="list">
      <header class="lh">
        <h1>{{ t("transfers.title") }}</h1>
        <span class="spacer" />
        <button class="btn ghost sm icon" :title="t('transfers.startAll')" @click="all('tasks_start_all')"><Icon name="play" :size="13" /></button>
        <button class="btn ghost sm icon" :title="t('transfers.pauseAll')" @click="all('tasks_pause_all')"><Icon name="pause" :size="13" /></button>
        <button class="btn sm icon" :title="t('transfers.newFromList')" @click="fromList = true"><Icon name="import" :size="13" /></button>
      </header>
      <div class="filters">
        <button v-for="k in (['all', 'download', 'upload'] as const)" :key="k" class="chip" :class="{ active: kind === k }" @click="kind = k">
          {{ k === "all" ? t("transfers.all") : k === "download" ? t("transfers.downloads") : t("transfers.uploads") }} <span class="count">{{ counts[k] }}</span>
        </button>
      </div>
      <div class="items scroll">
        <RouterLink v-for="s in shown" :key="s.meta.id" :to="`/transfers/${s.meta.id}`" class="task" :class="{ on: s.meta.id === selectedId }">
          <div class="row top">
            <Icon :name="s.meta.kind === 'download' ? 'arrowDown' : 'arrowUp'" :size="14" class="kind" />
            <span class="ellipsis tname">{{ s.meta.name }}</span>
            <span class="pill" :class="statusPill(s)">{{ t(`transfers.status.${statusKey(s)}`) }}</span>
          </div>
          <div class="bar"><i :class="{ err: s.counts.failed > 0 && s.meta.status !== 'running' }" :style="{ width: pct(s.counts.done + s.counts.skipped, s.counts.total) + '%' }" /></div>
          <div class="row meta num">
            <span>{{ num(s.counts.done + s.counts.skipped) }} / {{ num(s.counts.total) }}<template v-if="s.progress?.listing">+</template></span>
            <span v-if="s.counts.failed" class="danger-t">· {{ t("transfers.stat.failed") }} {{ num(s.counts.failed) }}</span>
            <span class="spacer" />
            <span v-if="s.progress && s.meta.status === 'running'">{{ bytes(s.progress.bytes_per_sec) }}{{ t("units.perSec") }}</span>
            <span v-else class="muted">{{ bytes(s.counts.bytes_total) }}</span>
          </div>
        </RouterLink>
        <div v-if="!shown.length" class="empty"><Icon name="layers" :size="30" /><b>{{ t("transfers.empty") }}</b><span>{{ t("transfers.emptyHint") }}</span>
          <RouterLink to="/files" class="btn primary sm">{{ t("nav.files") }}</RouterLink></div>
      </div>
    </section>
    <section class="pane">
      <TaskDetail v-if="selected" :key="selected.meta.id" :task="selected" @back="router.push('/transfers')" />
      <div v-else class="empty full"><Icon name="list" :size="34" />{{ t("transfers.pick") }}</div>
    </section>
    <DownloadDialog v-if="fromList" :keys="[]" :bucket="store.bucket" region="" from-list @close="fromList = false" />
  </div>
</template>

<style scoped>
.tv { display: grid; grid-template-columns: 320px minmax(0, 1fr); height: 100%; min-height: 0; }
.list { border-right: 1px solid var(--line); background: var(--surface); display: flex; flex-direction: column; min-height: 0; min-width: 0; }
.lh { display: flex; align-items: center; gap: 8px; padding: 16px 14px 10px; }
.filters { display: flex; align-items: center; gap: 6px; padding: 0 14px 10px; border-bottom: 1px solid var(--line); flex-wrap: wrap; }
.items { flex: 1; padding: 8px; display: flex; flex-direction: column; gap: 4px; min-height: 0; }
.task { display: flex; flex-direction: column; gap: 6px; padding: 10px; border-radius: var(--radius); text-decoration: none; color: var(--text); border: 1px solid transparent; }
.task:hover { background: var(--inset); }
.task.on { background: var(--accent-soft); border-color: color-mix(in srgb, var(--accent) 35%, transparent); box-shadow: inset 3px 0 0 var(--accent); }
.task.on .tname { color: var(--accent); }
.top { gap: 6px; }
.kind { color: var(--accent); }
.tname { flex: 1; font-weight: 600; }
.bar { height: 4px; border-radius: 2px; background: var(--inset); overflow: hidden; }
.task.on .bar { background: var(--surface); }
.bar i { display: block; height: 100%; background: var(--accent); transition: width .3s; }
.bar i.err { background: var(--warn); }
.meta { font-size: 11px; color: var(--text-2); gap: 4px; }
.danger-t { color: var(--danger); }
.pane { min-width: 0; min-height: 0; display: flex; flex-direction: column; }
.full { height: 100%; }
@media (max-width: 900px) {
  .tv { grid-template-columns: minmax(0, 1fr); }
  .tv.detail .list { display: none; }
  .tv:not(.detail) .pane { display: none; }
}
</style>
