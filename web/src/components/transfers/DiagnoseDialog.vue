<script setup lang="ts">
import { onMounted, ref } from "vue";
import { useI18n } from "vue-i18n";
import Icon from "../Icon.vue";
import Modal from "../Modal.vue";
import { call, type DiagReport } from "../../lib/api";
import { errText } from "../../lib/store";
import { bytes } from "../../lib/format";

const props = defineProps<{ taskId: string; running: boolean }>();
const emit = defineEmits<{ close: [] }>();
const { t } = useI18n();

const report = ref<DiagReport | null>(null);
const error = ref("");
const loading = ref(false);

async function run() {
  loading.value = true;
  error.value = "";
  report.value = null;
  try {
    report.value = await call<DiagReport>("task_diagnose", { id: props.taskId });
  } catch (e) {
    error.value = errText(e);
  } finally {
    loading.value = false;
  }
}
onMounted(run);

const yesNo = (v?: boolean | null, yes = "common.yes", no = "common.no") => (v == null ? "—" : t(v ? yes : no));
</script>

<template>
  <Modal :title="t('diag.title')" :width="620" :locked="loading" @close="emit('close')">
    <p class="muted p">{{ t("diag.intro") }}</p>
    <div v-if="running" class="banner warn"><Icon name="alert" :size="16" /><span>{{ t("diag.runningWarn") }}</span></div>

    <div v-if="loading" class="loading card"><span class="spin" /> {{ t("diag.running") }}</div>
    <div v-else-if="error" class="banner danger"><Icon name="alert" :size="16" /><span class="selectable">{{ error }}</span></div>

    <template v-if="report">
      <div class="verdict card" :class="report.bottleneck">
        <Icon :name="report.bottleneck === 'disk' ? 'layers' : report.bottleneck === 'network' ? 'cloud' : 'bolt'" :size="18" />
        <div>
          <b>{{ t(`diag.bottleneck.${report.bottleneck}`) }}</b>
          <div class="selectable">{{ report.verdict }}</div>
        </div>
      </div>
      <ul v-if="report.tips.length" class="tips">
        <li v-for="(tip, i) in report.tips" :key="i" class="selectable">{{ tip }}</li>
      </ul>

      <section>
        <h3>{{ t("diag.disk") }}</h3>
        <div class="kv card">
          <span>{{ t("diag.path") }}</span><b class="mono ellipsis" :title="report.disk.path">{{ report.disk.path }}</b>
          <span>{{ t("diag.model") }}</span><b>{{ report.disk.model || "—" }}</b>
          <span>{{ t("diag.fs") }}</span><b>{{ report.disk.filesystem || "—" }}</b>
          <span>{{ t("diag.bus") }}</span><b>{{ report.disk.bus || "—" }}</b>
          <span>{{ t("diag.external") }}</span><b>{{ yesNo(report.disk.external, "diag.externalYes", "diag.externalNo") }}</b>
          <span>{{ t("diag.ssd") }}</span><b>{{ yesNo(report.disk.solid_state, "diag.ssdYes", "diag.ssdNo") }}</b>
          <template v-if="report.disk.external">
            <span>{{ t("diag.usb") }}</span>
            <b>{{ report.disk.usb_version || report.disk.usb_speed_raw || "—" }}<template v-if="report.disk.link_limit_mb"> · {{ t("diag.linkLimit", { n: report.disk.link_limit_mb }) }}</template></b>
          </template>
          <span>{{ t("diag.free") }}</span><b>{{ report.disk.free_bytes != null ? bytes(report.disk.free_bytes) : "—" }}<template v-if="report.disk.total_bytes"> / {{ bytes(report.disk.total_bytes) }}</template></b>
        </div>
        <p v-for="(n, i) in report.disk.notes" :key="i" class="muted small">{{ n }}</p>
      </section>

      <section>
        <h3>{{ t("diag.diskBench") }}</h3>
        <div v-if="report.disk_bench" class="nums">
          <div class="tile"><span>{{ t("diag.smallWrite", { kb: report.disk_bench.small_file_kb }) }}</span><b class="num">{{ report.disk_bench.small_files_per_sec }} {{ t("diag.perSecFiles") }}</b></div>
          <div class="tile"><span>{{ t("diag.seqWrite") }}</span><b class="num">{{ report.disk_bench.seq_mb_per_sec }} MB/s</b></div>
        </div>
        <div v-else class="banner danger"><Icon name="alert" :size="16" /><span>{{ report.disk_error }}</span></div>
      </section>

      <section>
        <h3>{{ t("diag.netBench", { n: report.sample_files, kb: report.sample_avg_kb }) }}</h3>
        <div v-for="n in report.net" :key="n.host" class="net card">
          <div class="row"><b class="ellipsis" :title="n.host">{{ n.label }}</b><span class="spacer" /><span class="muted mono small ellipsis">{{ n.host }}</span></div>
          <div class="row nums3">
            <span><b class="num">{{ n.files_per_sec }}</b> {{ t("diag.perSecFiles") }}</span>
            <span><b class="num">{{ n.mb_per_sec }}</b> MB/s</span>
            <span><b class="num">{{ n.avg_ms }}</b> {{ t("diag.msPerFile") }}</span>
            <span v-if="n.errors" class="danger-t">{{ t("diag.errors", { n: n.errors }) }}</span>
          </div>
          <div v-if="n.first_error && !n.files" class="muted small selectable">{{ n.first_error }}</div>
        </div>
        <p v-if="!report.net.length" class="muted">{{ t("diag.noSamples") }}</p>
      </section>
    </template>

    <template #footer>
      <button class="btn ghost" :disabled="loading" @click="emit('close')">{{ t("common.close") }}</button>
      <button class="btn primary" :disabled="loading" @click="run"><Icon name="refresh" /> {{ t("diag.again") }}</button>
    </template>
  </Modal>
</template>

<style scoped>
.p { margin: 0; }
.banner { display: flex; gap: 8px; align-items: flex-start; padding: 10px 12px; border-radius: var(--radius-sm); font-size: 12px; overflow-wrap: anywhere; }
.banner.danger { background: var(--danger-bg); color: var(--danger); }
.banner.warn { background: var(--warn-bg); color: var(--warn); }
h3 { font-size: 13px; margin: 0 0 8px; color: var(--text-2); }
.loading { display: flex; align-items: center; gap: 10px; padding: 16px; }
.spin { width: 16px; height: 16px; border: 2px solid var(--line); border-top-color: var(--accent); border-radius: 50%; animation: sp 0.8s linear infinite; }
@keyframes sp { to { transform: rotate(360deg); } }
.verdict { display: flex; gap: 12px; align-items: flex-start; padding: 12px 14px; border-left: 4px solid var(--info); background: var(--info-bg); }
.verdict.disk { border-left-color: var(--warn); background: var(--warn-bg); }
.verdict.network { border-left-color: var(--info); background: var(--info-bg); }
.verdict.balanced { border-left-color: var(--ok); background: var(--ok-bg); }
.verdict b { display: block; margin-bottom: 2px; }
.tips { margin: 0; padding-left: 20px; display: flex; flex-direction: column; gap: 6px; }
.kv { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: 6px 16px; padding: 12px 14px; }
.kv span { color: var(--text-3); }
.kv b { font-weight: 500; min-width: 0; overflow-wrap: anywhere; }
.nums { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 8px; }
.tile { background: var(--inset); border-radius: 10px; padding: 10px 12px; display: flex; flex-direction: column; gap: 4px; }
.tile span { color: var(--text-3); font-size: 12px; }
.net { padding: 10px 14px; display: flex; flex-direction: column; gap: 6px; margin-bottom: 8px; }
.nums3 { gap: 18px; flex-wrap: wrap; }
.small { font-size: 12px; }
.danger-t { color: var(--danger); }
</style>
