<script setup lang="ts">
import { ref } from "vue";
import { useI18n } from "vue-i18n";
import Modal from "./Modal.vue";
import Icon from "./Icon.vue";
import { isTauri, openUrl, type UpdateStatus } from "../lib/api";
import { errText } from "../lib/store";
import { bytes } from "../lib/format";

// 必需升级：不可关闭（无关闭按钮，Escape/背景点击无效），只能升级或前往下载页面。
const props = defineProps<{ status: UpdateStatus }>();
const emit = defineEmits<{ close: [] }>();
const { t } = useI18n();
const required = props.status.state === "required";
const phase = ref<"idle" | "downloading" | "installing" | "error">("idle");
const total = ref<number | null>(null);
const got = ref(0);
const error = ref("");

type Ev = { event: "started"; total: number | null } | { event: "progress"; downloaded: number } | { event: "finished" };

async function upgrade() {
  if (!isTauri) return openUrl(props.status.download_page);
  phase.value = "downloading";
  error.value = "";
  try {
    const { Channel, invoke } = await import("@tauri-apps/api/core");
    const ch = new Channel<Ev>();
    ch.onmessage = (m) => {
      if (m.event === "started") total.value = m.total;
      else if (m.event === "progress") got.value = m.downloaded;
      else phase.value = "installing";
    };
    // 后端会先暂停所有任务并等待清单落库，再下载、验签、安装、重启
    await invoke("update_install", { onEvent: ch });
  } catch (e) {
    phase.value = "error";
    error.value = errText(e);
  }
}

function later() {
  if (props.status.latest) localStorage.setItem("update-dismissed", props.status.latest);
  emit("close");
}
</script>

<template>
  <Modal :title="required ? t('update.requiredTitle') : t('update.optionalTitle', { v: status.latest })" :width="480" :locked="required || phase === 'downloading' || phase === 'installing'" @close="later">
    <p v-if="required" class="p">{{ t("update.requiredBody", { cur: status.current, v: status.latest }) }}</p>
    <div v-if="status.notes" class="field">
      <label>{{ t("update.notes") }}</label>
      <div class="notes scroll selectable">{{ status.notes }}</div>
    </div>
    <div v-if="phase === 'downloading' || phase === 'installing'" class="col">
      <span class="num muted">{{ phase === "installing" ? t("update.installing") : t("update.downloading", { p: total ? Math.floor((got / total) * 100) + "%" : bytes(got) }) }}</span>
      <div class="bar"><i :style="{ width: total ? ((got / total) * 100).toFixed(1) + '%' : phase === 'installing' ? '100%' : '6%' }" /></div>
    </div>
    <div v-if="phase === 'error'" class="err"><Icon name="alert" :size="15" />{{ error }}</div>
    <template #footer>
      <button class="btn ghost" @click="openUrl(status.download_page)">{{ t("update.openPage") }}</button>
      <button v-if="!required" class="btn" :disabled="phase === 'downloading' || phase === 'installing'" @click="later">{{ t("update.later") }}</button>
      <button class="btn primary" :disabled="phase === 'downloading' || phase === 'installing'" @click="upgrade"><Icon name="download" /> {{ t("update.upgrade") }}</button>
    </template>
  </Modal>
</template>

<style scoped>
.p { margin: 0; }
.notes { max-height: 180px; white-space: pre-wrap; background: var(--inset); border-radius: var(--radius-sm); padding: 8px 10px; font-size: 12px; overflow-wrap: anywhere; }
.bar { height: 6px; border-radius: 3px; background: var(--inset); overflow: hidden; }
.bar i { display: block; height: 100%; background: var(--accent); transition: width .2s; }
.err { display: flex; gap: 6px; align-items: center; color: var(--danger); font-size: 12px; overflow-wrap: anywhere; }
</style>
