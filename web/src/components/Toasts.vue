<script setup lang="ts">
import { store } from "../lib/store";
import Icon from "./Icon.vue";
</script>

<template>
  <div class="toasts" aria-live="polite">
    <div v-for="t in store.toasts" :key="t.id" class="toast" :class="t.kind">
      <Icon :name="t.kind === 'danger' ? 'alert' : t.kind === 'info' ? 'clock' : 'check'" />
      <span class="selectable">{{ t.text }}</span>
    </div>
  </div>
</template>

<style scoped>
.toasts { position: fixed; right: 20px; bottom: 20px; display: flex; flex-direction: column; gap: 8px; z-index: 100; max-width: 420px; }
.toast { display: flex; gap: 8px; align-items: flex-start; padding: 10px 14px; border-radius: var(--radius); background: var(--surface); border: 1px solid var(--line); box-shadow: var(--shadow); overflow-wrap: anywhere; }
.toast.ok { color: var(--ok); }
.toast.danger { color: var(--danger); background: var(--danger-bg); border-color: var(--danger); }
.toast.info { color: var(--info); }
.toast span { color: var(--text); }
.toast.danger span { color: var(--danger); }
</style>
