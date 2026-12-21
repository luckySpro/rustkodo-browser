<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import Icon from "./Icon.vue";

const props = defineProps<{ title: string; width?: number; locked?: boolean }>();
const emit = defineEmits<{ close: [] }>();
const box = ref<HTMLElement>();

function onKey(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    if (!props.locked) emit("close");
  }
}
onMounted(() => {
  window.addEventListener("keydown", onKey, true);
  (box.value?.querySelector("input,select,textarea,button.primary") as HTMLElement | null)?.focus();
});
onUnmounted(() => window.removeEventListener("keydown", onKey, true));
</script>

<template>
  <div class="overlay" @mousedown.self="!locked && emit('close')">
    <div ref="box" class="modal" role="dialog" aria-modal="true" :style="{ width: (width ?? 520) + 'px' }">
      <header>
        <h2>{{ title }}</h2>
        <button v-if="!locked" class="btn ghost sm icon" :aria-label="$t('common.close')" @click="emit('close')"><Icon name="x" /></button>
      </header>
      <div class="body"><slot /></div>
      <footer v-if="$slots.footer"><slot name="footer" /></footer>
    </div>
  </div>
</template>

<style scoped>
.overlay { position: fixed; inset: 0; background: rgba(26, 26, 26, .36); display: grid; place-items: center; z-index: 50; padding: 24px; }
.modal { background: var(--surface); border: 1px solid var(--line); border-radius: 14px; box-shadow: var(--shadow); max-width: 100%; max-height: calc(100vh - 48px); display: flex; flex-direction: column; }
header { display: flex; align-items: center; justify-content: space-between; padding: 16px 18px 8px; }
.body { padding: 8px 18px 16px; overflow: auto; display: flex; flex-direction: column; gap: 14px; }
footer { display: flex; justify-content: flex-end; gap: 8px; padding: 12px 18px 16px; border-top: 1px solid var(--line); }
</style>
