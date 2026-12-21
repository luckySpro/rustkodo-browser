<script setup lang="ts">
// 清单分页表：按可见区块向 SQLite 取页，百万条目也只读当前屏。
import { onUnmounted, reactive, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import Icon from "../Icon.vue";
import VirtualList from "../VirtualList.vue";
import { call, type Item, type ItemState, type Page } from "../../lib/api";
import { bytes } from "../../lib/format";
import { errText, toast } from "../../lib/store";

const props = defineProps<{ taskId: string; state: ItemState | null; search: string; live: boolean; retryable?: boolean; version?: string }>();
const emit = defineEmits<{ total: [n: number] }>();
const { t } = useI18n();

const BLOCK = 200;
const cache = reactive(new Map<number, Item[]>());
const inflight = new Set<number>();
const total = ref(0);
let range: [number, number] = [0, 60];
let gen = 0;

async function fetchBlock(b: number, g: number) {
  if (inflight.has(b)) return;
  inflight.add(b);
  try {
    const p = await call<Page>("task_page", {
      id: props.taskId,
      query: { state: props.state, search: props.search.trim() || null, offset: b * BLOCK, limit: BLOCK },
    });
    if (g !== gen) return;
    cache.set(b, p.items);
    total.value = p.total;
    emit("total", p.total);
  } catch (e) {
    if (g === gen) toast(errText(e), "danger");
  } finally {
    inflight.delete(b);
  }
}

function ensure(force = false) {
  const [s, e] = range;
  const first = Math.floor(s / BLOCK);
  const last = Math.floor(Math.max(s, e - 1) / BLOCK);
  for (let b = first; b <= last; b++) if (force || !cache.has(b)) fetchBlock(b, gen);
}

function reset() {
  gen++;
  cache.clear();
  inflight.clear();
  ensure(true);
}

function getItem(i: number): Item | undefined {
  return cache.get(Math.floor(i / BLOCK))?.[i % BLOCK];
}

function onRange(s: number, e: number) {
  range = [s, e];
  ensure();
}

let searchTimer: number | undefined;
watch(() => [props.taskId, props.state], reset, { immediate: true });
watch(() => props.search, () => {
  clearTimeout(searchTimer);
  searchTimer = window.setTimeout(reset, 300);
});
// 任务状态或计数变化（如完成、重试）时刷新当前屏
watch(() => props.version, () => ensure(true));
// 运行中每 2 秒刷新可见区块
const timer = window.setInterval(() => props.live && ensure(true), 2000);
onUnmounted(() => clearInterval(timer));

const pillOf: Record<ItemState, string> = {
  pending: "neutral", running: "info", done: "ok", failed: "danger", skipped: "neutral", remote_deleted: "warn", need_restore: "warn",
};

async function retry(it: Item) {
  try {
    await call<number>("task_retry_items", { id: props.taskId, ids: [it.id] });
    toast(t("transfers.retryResult", { n: 1 }));
    reset();
  } catch (e) {
    toast(errText(e), "danger");
  }
}
defineExpose({ reset });
</script>

<template>
  <div class="mt">
    <div class="thead"><span>{{ t("transfers.key") }}</span><span class="r">{{ t("files.size") }}</span><span>{{ t("transfers.state") }}</span><span>{{ t("transfers.reason") }}</span><span /></div>
    <VirtualList class="tbody" :count="total" :row-height="34" :get-item="getItem" @range="onRange">
      <template #default="{ item, index }">
        <div v-if="item" class="tr">
          <span class="ellipsis mono selectable" :title="item.key">{{ item.key }}</span>
          <span class="r num muted">{{ bytes(item.size) }}</span>
          <span><span class="pill" :class="pillOf[item.state as ItemState]">{{ t(`transfers.st.${item.state}`) }}</span></span>
          <span class="ellipsis muted reason" :title="item.error_message ?? ''">
            <template v-if="item.error_code">{{ t(`transfers.errors.${item.error_code}`) }} · {{ item.error_message }}</template>
            <template v-else-if="item.attempts">{{ t("transfers.attempts") }} {{ item.attempts }}</template>
          </span>
          <span class="r">
            <button v-if="retryable && (item.state === 'failed' || item.state === 'need_restore')" class="btn ghost sm icon" :title="t('common.retry')" @click="retry(item)"><Icon name="refresh" :size="13" /></button>
          </span>
        </div>
        <div v-else class="tr skeleton"><span class="muted num">#{{ index + 1 }}</span></div>
      </template>
    </VirtualList>
    <div v-if="!total" class="empty"><Icon name="list" :size="28" />{{ t("transfers.noItems") }}</div>
  </div>
</template>

<style scoped>
.mt { display: flex; flex-direction: column; min-height: 0; flex: 1; position: relative; border: 1px solid var(--line); border-radius: var(--radius); background: var(--surface); overflow: hidden; }
.thead, .tr { display: grid; grid-template-columns: minmax(0, 3fr) 84px 92px minmax(0, 2fr) 36px; gap: 10px; align-items: center; padding: 0 12px; }
.thead { height: 32px; font-size: 12px; color: var(--text-3); background: var(--inset); border-bottom: 1px solid var(--line); }
.tbody { flex: 1; }
.tr { height: 34px; border-bottom: 1px solid color-mix(in srgb, var(--line) 50%, transparent); }
.tr:hover { background: var(--inset); }
.r { text-align: right; justify-self: end; }
.reason { font-size: 12px; }
.empty { position: absolute; inset: 80px 0 auto 0; pointer-events: none; }
@media (max-width: 900px) {
  .thead, .tr { grid-template-columns: minmax(0, 1fr) 72px 84px 32px; }
  .thead > :nth-child(4), .tr > :nth-child(4) { display: none; }
}
</style>
