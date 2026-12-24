<script setup lang="ts">
import { useI18n } from "vue-i18n";
import AccountForm from "../components/AccountForm.vue";
import { store } from "../lib/store";
const { t } = useI18n();
</script>

<template>
  <div class="setup">
    <div class="card panel">
      <div class="head">
        <img src="/logo.svg" width="40" height="40" alt="" />
        <div>
          <h1>{{ t("setup.title") }}</h1>
          <p class="muted">{{ t("setup.subtitle") }}</p>
        </div>
      </div>
      <AccountForm @saved="(p) => (store.activeId = p.id)" />
    </div>
  </div>
</template>

<style scoped>
.setup { height: 100%; display: grid; place-items: safe center; overflow: auto; padding: 24px; background: radial-gradient(1200px 600px at 20% 0%, var(--accent-soft), transparent), var(--bg); }
.panel { width: 560px; max-width: 100%; padding: 28px; box-shadow: var(--shadow); }
.head { display: flex; gap: 14px; align-items: center; margin-bottom: 18px; }
.head p { margin: 4px 0 0; font-size: 12px; }
</style>
