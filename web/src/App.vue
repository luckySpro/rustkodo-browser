<script setup lang="ts">
import { onMounted, ref } from "vue";
import { useI18n } from "vue-i18n";
import Icon from "./components/Icon.vue";
import Toasts from "./components/Toasts.vue";
import AccountSetup from "./views/AccountSetup.vue";
import UpdateDialog from "./components/UpdateDialog.vue";
import { activeProfile, globalSpeed, init, runningCount, store } from "./lib/store";
import { call, type UpdateStatus } from "./lib/api";
import { bytes } from "./lib/format";

const { t } = useI18n();
const update = ref<UpdateStatus | null>(null);
const menu = ref(false);

async function checkUpdate() {
  try {
    const s = await call<UpdateStatus>("update_check");
    const dismissed = localStorage.getItem("update-dismissed");
    if (s.state === "required" || (s.state === "optional" && dismissed !== s.latest)) update.value = s;
  } catch { /* 网络失败不提示 */ }
}

onMounted(async () => {
  await init();
  if (store.settings?.check_update) {
    setTimeout(checkUpdate, 3000);
    setInterval(checkUpdate, 6 * 3600 * 1000);
  }
});

async function switchTo(id: string) {
  await call("profile_activate", { id });
  store.activeId = id;
  store.bucket = "";
  store.prefix = "";
  menu.value = false;
}
</script>

<template>
  <div v-if="!store.ready" class="boot"><span class="muted">{{ t("common.loading") }}</span></div>
  <AccountSetup v-else-if="!activeProfile" />
  <div v-else class="shell">
    <aside class="side">
      <div class="brand">
        <img src="/logo.svg" alt="" width="28" height="28" />
        <div><div class="name">{{ t("app.name") }}</div><div class="tag">{{ t("app.tagline") }}</div></div>
      </div>
      <nav>
        <RouterLink to="/files" class="nav"><Icon name="folder" /> {{ t("nav.files") }}</RouterLink>
        <RouterLink to="/transfers" class="nav" :class="{ 'router-link-active': $route.path.startsWith('/transfers') }">
          <Icon name="layers" /> {{ t("nav.transfers") }}
          <span v-if="runningCount" class="badge num">{{ runningCount }}</span>
        </RouterLink>
        <RouterLink to="/settings" class="nav" :class="{ 'router-link-active': $route.path.startsWith('/settings') }"><Icon name="settings" /> {{ t("nav.settings") }}</RouterLink>
      </nav>
      <div v-if="globalSpeed.down || globalSpeed.up" class="speed num">
        <div><Icon name="arrowDown" :size="13" /> {{ bytes(globalSpeed.down) }}{{ t("units.perSec") }}</div>
        <div><Icon name="arrowUp" :size="13" /> {{ bytes(globalSpeed.up) }}{{ t("units.perSec") }}</div>
      </div>
      <div class="spacer" />
      <div class="account" @click="menu = !menu" @keydown.enter="menu = !menu" tabindex="0" role="button">
        <div class="avatar"><Icon name="user" :size="14" /></div>
        <div class="grow">
          <div class="ellipsis acc-name">{{ activeProfile.name }}</div>
          <div class="ellipsis muted mono acc-ak">{{ activeProfile.access_key.slice(0, 10) }}…</div>
        </div>
        <Icon name="chevronDown" :size="14" />
        <div v-if="menu" class="menu card" @click.stop>
          <button v-for="p in store.profiles" :key="p.id" class="mi" @click="switchTo(p.id)">
            <Icon :name="p.id === store.activeId ? 'check' : 'user'" :size="14" /> <span class="ellipsis">{{ p.name }}</span>
          </button>
          <RouterLink class="mi" to="/settings/accounts?add=1" @click="menu = false"><Icon name="plus" :size="14" /> {{ t("settings.addAccount") }}</RouterLink>
        </div>
      </div>
    </aside>
    <main class="main"><RouterView /></main>
  </div>
  <UpdateDialog v-if="update" :status="update" @close="update = null" />
  <Toasts />
</template>

<style scoped>
.boot { height: 100%; display: grid; place-items: center; }
.shell { display: grid; grid-template-columns: 208px minmax(0, 1fr); height: 100%; }
.side { background: var(--inset); border-right: 1px solid var(--line); display: flex; flex-direction: column; padding: 14px 10px; gap: 6px; min-width: 0; }
.brand { display: flex; gap: 10px; align-items: center; padding: 4px 8px 14px; }
.brand .name { font-family: var(--font-serif); font-weight: 700; font-size: 16px; }
.brand .tag { font-size: 11px; color: var(--text-3); }
nav { display: flex; flex-direction: column; gap: 2px; }
.nav { display: flex; align-items: center; gap: 10px; padding: 8px 10px; border-radius: 8px; color: var(--text-2); text-decoration: none; }
.nav:hover { background: var(--surface); }
.nav.router-link-active { background: var(--accent); color: var(--on-accent); font-weight: 600; box-shadow: var(--shadow); }
.nav.router-link-active .badge { background: var(--on-accent); color: var(--accent); }
.badge { margin-left: auto; background: var(--accent); color: var(--on-accent); border-radius: 999px; font-size: 11px; padding: 0 7px; line-height: 18px; }
.speed { margin: 10px 8px 0; padding: 10px; border-radius: 8px; background: var(--surface); border: 1px solid var(--line); font-size: 12px; color: var(--text-2); display: flex; flex-direction: column; gap: 4px; }
.speed div { display: flex; align-items: center; gap: 6px; }
.account { position: relative; display: flex; align-items: center; gap: 8px; padding: 8px; border-radius: 8px; cursor: pointer; }
.account:hover { background: var(--surface); }
.avatar { width: 28px; height: 28px; border-radius: 50%; background: var(--accent-soft); color: var(--accent); display: grid; place-items: center; flex: none; }
.acc-name { font-weight: 600; }
.acc-ak { font-size: 11px; }
.menu { position: absolute; bottom: 48px; left: 0; right: 0; padding: 4px; box-shadow: var(--shadow); z-index: 20; display: flex; flex-direction: column; }
.mi { display: flex; gap: 8px; align-items: center; padding: 7px 8px; border: 0; background: none; border-radius: 6px; cursor: pointer; text-align: left; color: var(--text); text-decoration: none; min-width: 0; }
.mi:hover { background: var(--inset); }
.main { min-width: 0; min-height: 0; overflow: hidden; display: flex; flex-direction: column; }
@media (max-width: 760px) {
  .shell { grid-template-columns: minmax(0, 1fr); grid-template-rows: minmax(0, 1fr) auto; }
  .side { order: 2; flex-direction: row; padding: 6px 8px; border-right: 0; border-top: 1px solid var(--line); }
  .brand, .speed, .spacer, .account { display: none; }
  nav { flex-direction: row; flex: 1; justify-content: space-around; }
  .nav { flex-direction: column; gap: 2px; font-size: 11px; padding: 6px 12px; position: relative; }
  .nav.router-link-active { background: none; color: var(--accent); box-shadow: inset 0 3px 0 var(--accent); border-radius: 0; }
  .badge { position: absolute; top: 0; right: 2px; }
}
</style>
