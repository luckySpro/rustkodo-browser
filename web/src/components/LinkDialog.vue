<script setup lang="ts">
import { onMounted, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import Modal from "./Modal.vue";
import Icon from "./Icon.vue";
import { call, copyText, openUrl } from "../lib/api";
import { activeProfile, errText, toast } from "../lib/store";
import { baseName } from "../lib/format";

const props = defineProps<{ bucket: string; objectKey: string }>();
const emit = defineEmits<{ close: [] }>();
const { t } = useI18n();

const expires = ref(3600);
const url = ref("");
const loading = ref(false);
const choices = [
  { v: 3600, label: () => t("ops.hours", { n: 1 }) },
  { v: 24 * 3600, label: () => t("ops.hours", { n: 24 }) },
  { v: 7 * 24 * 3600, label: () => t("ops.days", { n: 7 }) },
];

async function load() {
  loading.value = true;
  try {
    url.value = await call<string>("object_url", {
      profile: activeProfile.value!.id, bucket: props.bucket, key: props.objectKey, domain: null, expiresSecs: expires.value,
    });
  } catch (e) {
    url.value = "";
    toast(errText(e), "danger");
  } finally {
    loading.value = false;
  }
}
onMounted(load);
watch(expires, load);

async function copy() {
  await copyText(url.value);
  toast(t("common.copied"));
}
</script>

<template>
  <Modal :title="t('ops.linkTitle')" :width="560" @close="emit('close')">
    <div class="row"><Icon name="file" :size="15" /><span class="ellipsis">{{ baseName(objectKey) }}</span></div>
    <div class="field">
      <label>{{ t("ops.expires") }}</label>
      <div class="seg">
        <button v-for="c in choices" :key="c.v" :class="{ on: expires === c.v }" @click="expires = c.v">{{ c.label() }}</button>
      </div>
    </div>
    <textarea class="input mono url" rows="4" readonly :value="loading ? t('common.loading') : url" />
    <span class="muted hint">{{ t("ops.linkHint") }}</span>
    <template #footer>
      <button class="btn ghost" :disabled="!url" @click="openUrl(url)"><Icon name="eye" /> {{ t("common.open") }}</button>
      <button class="btn primary" :disabled="!url" @click="copy"><Icon name="copy" /> {{ t("common.copy") }}</button>
    </template>
  </Modal>
</template>

<style scoped>
.url { word-break: break-all; }
.hint { font-size: 12px; }
</style>
