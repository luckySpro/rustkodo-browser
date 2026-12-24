<script setup lang="ts">
import { reactive, ref } from "vue";
import { useI18n } from "vue-i18n";
import { useRouter } from "vue-router";
import Modal from "./Modal.vue";
import Icon from "./Icon.vue";
import { call, type TransferOptions } from "../lib/api";
import { storageClasses } from "../lib/providers";
import { activeProfile, errText, refreshTasks, store, toast } from "../lib/store";

const props = defineProps<{ paths: string[]; bucket: string; prefix: string; region: string }>();
const emit = defineEmits<{ close: [] }>();
const { t } = useI18n();
const router = useRouter();
const o = reactive<TransferOptions>({ ...(store.settings!.upload) });
const prefix = ref(props.prefix);
const busy = ref(false);
const sc = ref<number>(0);

async function start() {
  busy.value = true;
  try {
    let p = prefix.value.trim().replace(/^\/+/, "");
    if (p && !p.endsWith("/")) p += "/";
    const id = await call<string>("task_create_upload", {
      spec: {
        profile_id: activeProfile.value!.id, bucket: props.bucket, region: props.region, local_paths: props.paths,
        remote_prefix: p, options: { ...o, storage_class: sc.value || null }, name: null,
      },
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
  <Modal :title="t('upload.title')" :width="540" @close="emit('close')">
    <div class="field"><label>{{ t("upload.sources") }}</label>
      <div class="sel scroll"><div v-for="p in paths" :key="p" class="row"><Icon name="file" :size="14" /><span class="ellipsis mono selectable">{{ p }}</span></div></div>
    </div>
    <div class="field"><label>{{ t("upload.to") }}</label>
      <div class="row"><span class="mono muted">{{ bucket }}/</span><input v-model="prefix" class="input mono" placeholder="photos/2024/" /></div>
    </div>
    <div class="row wrap">
      <div class="field grow"><label>{{ t("upload.storageClass") }}</label>
        <select v-model.number="sc" class="input"><option v-for="i in storageClasses()" :key="i" :value="i">{{ t(`storage.${i}`) }}</option></select>
      </div>
      <div class="field grow"><label>{{ t("upload.conflict") }}</label>
        <select v-model="o.overwrite" class="input">
          <option value="always">{{ t("download.always") }}</option>
          <option value="skip_same">{{ t("download.skipSame") }}</option>
          <option value="never">{{ t("download.never") }}</option>
        </select>
      </div>
    </div>
    <label class="row check"><input v-model="o.skip_empty_dirs" type="checkbox" /> {{ t("upload.skipEmpty") }}</label>
    <div class="note"><Icon name="shield" :size="16" /><span>{{ t("download.manifestNote") }}</span></div>
    <template #footer>
      <button class="btn ghost" @click="emit('close')">{{ t("common.cancel") }}</button>
      <button class="btn primary" :disabled="busy" @click="start"><Icon name="upload" /> {{ t("upload.start") }}</button>
    </template>
  </Modal>
</template>

<style scoped>
.sel { max-height: 120px; border: 1px solid var(--line); border-radius: var(--radius-sm); padding: 6px 10px; display: flex; flex-direction: column; gap: 4px; background: var(--inset); }
.wrap { flex-wrap: wrap; align-items: flex-end; }
.check { gap: 8px; font-size: 12px; }
.note { display: flex; gap: 8px; padding: 10px 12px; border-radius: var(--radius-sm); background: var(--accent-soft); color: var(--accent); font-size: 12px; }
.note span { color: var(--text-2); }
</style>
