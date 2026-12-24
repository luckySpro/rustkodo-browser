<script setup lang="ts">
import { computed, onMounted, reactive, ref } from "vue";
import { useI18n } from "vue-i18n";
import { useRouter } from "vue-router";
import Modal from "./Modal.vue";
import Icon from "./Icon.vue";
import SaveModeField from "./SaveModeField.vue";
import { call, pickDirectory, pickOpenFile, type TransferOptions } from "../lib/api";
import { isQiniu } from "../lib/providers";
import { activeProfile, errText, refreshTasks, store, toast } from "../lib/store";
import { baseName } from "../lib/format";

const props = defineProps<{ keys: string[]; bucket: string; region: string; fromList?: boolean }>();
const emit = defineEmits<{ close: [] }>();
const { t } = useI18n();
const router = useRouter();

const o = reactive<TransferOptions>({ ...(store.settings!.download) });
const dest = ref(localStorage.getItem("last-download-dir") || store.settings?.download_dir || "");
const listFile = ref("");
const bucket = ref(props.bucket);
const advanced = ref(false);
const busy = ref(false);
const domains = ref<string[]>([]);
const domain = ref<string>(activeProfile.value?.bucket_domains[props.bucket] ?? "");
const dirs = computed(() => props.keys.filter((k) => k.endsWith("/")).length);

onMounted(async () => {
  try {
    domains.value = await call<string[]>("bucket_domains", { profile: activeProfile.value!.id, bucket: bucket.value });
  } catch { domains.value = []; }
});

async function choose() {
  const d = await pickDirectory(dest.value);
  if (d) dest.value = d;
}
async function chooseList() {
  const f = await pickOpenFile([{ name: "CSV / TXT", extensions: ["csv", "txt"] }]);
  if (f) listFile.value = f;
}

async function start() {
  busy.value = true;
  try {
    localStorage.setItem("last-download-dir", dest.value);
    const id = await call<string>("task_create_download", {
      spec: {
        profile_id: activeProfile.value!.id, bucket: bucket.value, region: props.region,
        keys: props.fromList ? [] : props.keys, dest: dest.value,
        options: { ...o, domain: domain.value || null, staging_dir: o.staging_dir || null }, name: null,
      },
      listFile: props.fromList ? listFile.value : null,
    });
    await refreshTasks();
    emit("close");
    router.push(`/transfers/${id}`);
  } catch (e) {
    toast(errText(e), "danger");
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <Modal :title="fromList ? t('download.importTitle') : t('download.title')" :width="560" @close="emit('close')">
    <template v-if="!fromList">
      <div class="col">
        <span class="muted">{{ t("download.items", { n: keys.length }) }}</span>
        <div class="sel scroll">
          <div v-for="k in keys.slice(0, 50)" :key="k" class="row"><Icon :name="k.endsWith('/') ? 'folder' : 'file'" :size="14" /><span class="ellipsis selectable">{{ baseName(k) }}{{ k.endsWith("/") ? "/" : "" }}</span></div>
          <div v-if="keys.length > 50" class="muted">… {{ t("common.items", { n: keys.length - 50 }) }}</div>
        </div>
        <span v-if="dirs" class="hint muted">{{ t("download.dirNote") }}</span>
      </div>
    </template>
    <template v-else>
      <p class="muted" style="margin:0">{{ t("download.importHint") }}</p>
      <div class="field"><label>{{ t("download.bucket") }}</label><input v-model="bucket" class="input mono" /></div>
      <div class="field"><label>{{ t("download.listFile") }}</label>
        <div class="row"><input v-model="listFile" class="input mono" readonly /><button class="btn" @click="chooseList">{{ t("common.browse") }}</button></div>
      </div>
    </template>
    <div class="field">
      <label>{{ t("download.dest") }}</label>
      <div class="row"><input v-model="dest" class="input mono" /><button class="btn" @click="choose"><Icon name="folder" /> {{ t("common.browse") }}</button></div>
    </div>
    <div class="field">
      <label>{{ t("download.conflict") }}</label>
      <div class="seg">
        <button :class="{ on: o.overwrite === 'skip_same' }" @click="o.overwrite = 'skip_same'">{{ t("download.skipSame") }}</button>
        <button :class="{ on: o.overwrite === 'always' }" @click="o.overwrite = 'always'">{{ t("download.always") }}</button>
        <button :class="{ on: o.overwrite === 'never' }" @click="o.overwrite = 'never'">{{ t("download.never") }}</button>
      </div>
    </div>
    <SaveModeField :o="o" />
    <button class="btn ghost sm adv" @click="advanced = !advanced"><Icon :name="advanced ? 'chevronDown' : 'chevron'" :size="13" /> {{ t("download.advanced") }}</button>
    <div v-if="advanced" class="grid">
      <div class="field"><label>{{ t("download.concurrency") }}: {{ o.concurrency }}</label><input v-model.number="o.concurrency" type="range" min="1" max="256" /></div>
      <div class="field"><label>{{ t("download.maxConcurrency") }}: {{ o.max_concurrency }}</label><input v-model.number="o.max_concurrency" type="range" :min="o.concurrency" max="512" /></div>
      <div class="field"><label>{{ t("files.domain") }}</label>
        <select v-model="domain" class="input">
          <option value="">{{ t("files.domainAuto") }}</option>
          <option v-for="d in domains" :key="d" :value="d.startsWith('http') ? d : 'http://' + d">{{ d }}</option>
          <option v-if="domain && !domains.some((d) => domain.endsWith(d))" :value="domain">{{ domain }}</option>
        </select>
      </div>
      <label v-if="isQiniu(activeProfile)" class="row check"><input v-model="o.verify_hash" type="checkbox" /> <span>{{ t("download.verify") }}<br /><span class="muted small">{{ t("download.verifyHint") }}</span></span></label>
    </div>
    <div class="note"><Icon name="shield" :size="16" /><span>{{ t("download.manifestNote") }}</span></div>
    <template #footer>
      <button class="btn ghost" @click="emit('close')">{{ t("common.cancel") }}</button>
      <button class="btn primary" :disabled="busy || !dest || (fromList && !listFile)" @click="start"><Icon name="download" /> {{ t("download.start") }}</button>
    </template>
  </Modal>
</template>

<style scoped>
.sel { max-height: 132px; border: 1px solid var(--line); border-radius: var(--radius-sm); padding: 6px 10px; display: flex; flex-direction: column; gap: 4px; background: var(--inset); }
.hint { font-size: 12px; }
.adv { align-self: flex-start; }
.grid { display: grid; grid-template-columns: 1fr 1fr; gap: 12px 16px; }
.check { align-items: flex-start; gap: 8px; font-size: 12px; }
.small { font-size: 11px; }
.note { display: flex; gap: 8px; padding: 10px 12px; border-radius: var(--radius-sm); background: var(--accent-soft); color: var(--accent); font-size: 12px; }
.note span { color: var(--text-2); }
input[type="range"] { accent-color: var(--accent); }
</style>
