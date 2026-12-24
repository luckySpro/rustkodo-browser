<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import { useRoute, useRouter } from "vue-router";
import Icon from "../components/Icon.vue";
import Modal from "../components/Modal.vue";
import AccountForm from "../components/AccountForm.vue";
import UpdateDialog from "../components/UpdateDialog.vue";
import SaveModeField from "../components/SaveModeField.vue";
import { LANGS } from "../i18n";
import { call, pickDirectory, type AppInfo, type Profile, type Settings, type UpdateStatus } from "../lib/api";
import { localName, providerOf } from "../lib/providers";
import { applyAppearance, errText, loadProfiles, saveSettings, store, toast } from "../lib/store";

const { t, locale } = useI18n();
const route = useRoute();
const router = useRouter();
const sections = ["accounts", "transfer", "appearance", "about"] as const;
type Section = (typeof sections)[number];
const section = computed<Section>(() => (sections.includes(route.params.section as Section) ? (route.params.section as Section) : "accounts"));
const icons: Record<Section, string> = { accounts: "user", transfer: "bolt", appearance: "eye", about: "shield" };

// ---- 账号 ----
const editing = ref<Profile | null | "new">(null);
const removing = ref<Profile | null>(null);
watch(() => route.params.section, () => (editing.value = route.params.section === "accounts" && route.query.add ? "new" : null));
async function activate(p: Profile) {
  await call("profile_activate", { id: p.id });
  store.activeId = p.id;
  store.bucket = "";
  store.prefix = "";
}
async function removeProfile() {
  const p = removing.value!;
  removing.value = null;
  try {
    await call("profile_delete", { id: p.id });
    await loadProfiles();
    toast(t("common.ok"));
  } catch (e) {
    toast(errText(e), "danger");
  }
}
function kindLabel(p: Profile) {
  const c = providerOf(p);
  if (c) return c.id === "custom" ? t("setup.s3") : localName(c, locale.value);
  return p.uc_url && p.uc_url !== "https://uc.qiniuapi.com" ? t("setup.private") : t("setup.public");
}

// ---- 设置草稿 ----
const draft = reactive<Settings>(JSON.parse(JSON.stringify(store.settings)));
const MB = 1024 * 1024;
const dirty = computed(() => JSON.stringify(draft) !== JSON.stringify(store.settings));
const thresholdMb = computed({ get: () => Math.round(draft.download.multipart_threshold / MB), set: (v) => (draft.download.multipart_threshold = Math.max(4, v) * MB) });
const partMb = computed({ get: () => Math.round(draft.download.part_size / MB), set: (v) => (draft.download.part_size = Math.max(1, v) * MB) });
async function save() {
  try {
    if (draft.download.max_concurrency < draft.download.concurrency) draft.download.max_concurrency = draft.download.concurrency;
    if (draft.upload.max_concurrency < draft.upload.concurrency) draft.upload.max_concurrency = draft.upload.concurrency;
    await saveSettings(draft);
    toast(t("settings.saved"));
  } catch (e) {
    toast(errText(e), "danger");
  }
}
function revert() {
  Object.assign(draft, JSON.parse(JSON.stringify(store.settings)));
  applyAppearance(draft);
}
async function reset() {
  try {
    const s = await call<Settings>("settings_reset");
    store.settings = s;
    Object.assign(draft, JSON.parse(JSON.stringify(s)));
    applyAppearance(s);
    toast(t("settings.saved"));
  } catch (e) {
    toast(errText(e), "danger");
  }
}
// 外观即时预览，离开前未保存则恢复
watch(() => [draft.theme, draft.accent, draft.language], () => applyAppearance(draft));
async function chooseDir() {
  const d = await pickDirectory(draft.download_dir);
  if (d) draft.download_dir = d;
}

onUnmounted(() => store.settings && applyAppearance(store.settings));

// ---- 关于 ----
const info = ref<AppInfo | null>(null);
const update = ref<UpdateStatus | null>(null);
const checking = ref(false);
const showUpdate = ref(false);
onMounted(async () => {
  info.value = await call<AppInfo>("app_info").catch(() => null);
  if (route.query.add) editing.value = "new";
});
async function checkUpdate() {
  checking.value = true;
  try {
    update.value = await call<UpdateStatus>("update_check");
    if (update.value.state === "optional" || update.value.state === "required") showUpdate.value = true;
  } catch (e) {
    toast(errText(e), "danger");
  } finally {
    checking.value = false;
  }
}
const accents = ["cangl", "zhuqiang", "daiqing", "dianqing", "jiangzi", "canghuang"];
const swatch: Record<string, string> = { cangl: "#2E5D4A", zhuqiang: "#C41E3A", daiqing: "#2A475F", dianqing: "#1661AB", jiangzi: "#8E354A", canghuang: "#806332" };
</script>

<template>
  <div class="sv">
    <nav class="snav">
      <h1>{{ t("settings.title") }}</h1>
      <button v-for="s in sections" :key="s" class="si" :class="{ on: section === s }" @click="router.push(`/settings/${s}`)">
        <Icon :name="icons[s]" :size="15" /> {{ t(`settings.${s}`) }}
      </button>
    </nav>

    <div class="sbody scroll">
      <!-- 账号 -->
      <section v-if="section === 'accounts'" class="sec">
        <header class="row"><h2>{{ t("settings.accounts") }}</h2><span class="spacer" />
          <button class="btn primary sm" @click="editing = 'new'"><Icon name="plus" :size="13" /> {{ t("settings.addAccount") }}</button></header>
        <div v-for="p in store.profiles" :key="p.id" class="acc card">
          <div class="avatar"><Icon name="user" :size="16" /></div>
          <div class="grow">
            <div class="row"><b class="ellipsis">{{ p.name }}</b><span class="pill neutral">{{ kindLabel(p) }}</span>
              <span v-if="p.id === store.activeId" class="pill ok"><Icon name="check" :size="11" /> {{ t("settings.activeAccount") }}</span></div>
            <div class="muted mono ellipsis small">{{ p.access_key }} · {{ p.mode === "s3" ? p.s3_endpoint || p.s3_region : p.uc_url }}</div>
          </div>
          <button v-if="p.id !== store.activeId" class="btn sm" @click="activate(p)">{{ t("settings.useAccount") }}</button>
          <button class="btn ghost sm icon" :title="t('common.edit')" @click="editing = p"><Icon name="edit" :size="14" /></button>
          <button class="btn ghost sm icon" :title="t('settings.deleteAccount')" @click="removing = p"><Icon name="trash" :size="14" /></button>
        </div>
        <p class="muted small">{{ t("setup.subtitle") }}</p>
      </section>

      <!-- 传输 -->
      <section v-else-if="section === 'transfer'" class="sec">
        <header class="row"><h2>{{ t("settings.transfer") }}</h2></header>
        <div class="banner"><Icon name="bolt" :size="15" /><span>{{ t("settings.perfHint") }}</span></div>
        <div class="group card">
          <div class="field"><label>{{ t("settings.downloadDir") }}</label>
            <div class="row"><input v-model="draft.download_dir" class="input mono" /><button class="btn" @click="chooseDir"><Icon name="folder" /> {{ t("common.browse") }}</button></div></div>
          <div class="grid">
            <div class="field"><label>{{ t("settings.maxRunning") }}</label><input v-model.number="draft.max_running_tasks" class="input" type="number" min="1" max="8" /></div>
            <div class="field"><label>{{ t("settings.overwrite") }}</label>
              <select v-model="draft.download.overwrite" class="input"><option value="skip_same">{{ t("download.skipSame") }}</option><option value="always">{{ t("download.always") }}</option><option value="never">{{ t("download.never") }}</option></select></div>
            <div class="field"><label>{{ t("settings.downloadLimit") }}</label><input v-model.number="draft.download_limit_kb" class="input" type="number" min="0" /></div>
            <div class="field"><label>{{ t("settings.uploadLimit") }}</label><input v-model.number="draft.upload_limit_kb" class="input" type="number" min="0" /></div>
          </div>
          <SaveModeField :o="draft.download" />
        </div>
        <h3>{{ t("transfers.downloads") }}</h3>
        <div class="group card grid">
          <div class="field"><label>{{ t("settings.concurrency") }}: {{ draft.download.concurrency }}</label><input v-model.number="draft.download.concurrency" type="range" min="1" max="256" /></div>
          <div class="field"><label>{{ t("settings.maxConcurrency") }}: {{ draft.download.max_concurrency }}</label><input v-model.number="draft.download.max_concurrency" type="range" :min="draft.download.concurrency" max="512" /></div>
          <div class="field"><label>{{ t("settings.listConcurrency") }}: {{ draft.download.list_concurrency }}</label><input v-model.number="draft.download.list_concurrency" type="range" min="1" max="32" /></div>
          <div class="field"><label>{{ t("settings.partConcurrency") }}: {{ draft.download.part_concurrency }}</label><input v-model.number="draft.download.part_concurrency" type="range" min="1" max="16" /></div>
          <div class="field"><label>{{ t("settings.threshold") }}</label><input v-model.number="thresholdMb" class="input" type="number" min="4" /></div>
          <div class="field"><label>{{ t("settings.partSize") }}</label><input v-model.number="partMb" class="input" type="number" min="1" max="64" /></div>
          <div class="field"><label>{{ t("settings.maxAttempts") }}</label><input v-model.number="draft.download.max_attempts" class="input" type="number" min="1" max="20" /></div>
          <label class="row check"><input v-model="draft.download.verify_hash" type="checkbox" /> {{ t("settings.verify") }}</label>
        </div>
        <h3>{{ t("transfers.uploads") }}</h3>
        <div class="group card grid">
          <div class="field"><label>{{ t("settings.uploadConcurrency") }}: {{ draft.upload.concurrency }}</label><input v-model.number="draft.upload.concurrency" type="range" min="1" max="128" /></div>
          <div class="field"><label>{{ t("upload.conflict") }}</label>
            <select v-model="draft.upload.overwrite" class="input"><option value="skip_same">{{ t("download.skipSame") }}</option><option value="always">{{ t("download.always") }}</option><option value="never">{{ t("download.never") }}</option></select></div>
          <label class="row check"><input v-model="draft.upload.skip_empty_dirs" type="checkbox" /> {{ t("upload.skipEmpty") }}</label>
        </div>
        <div class="group card">
          <label class="row check"><input v-model="draft.resume_on_start" type="checkbox" /> {{ t("settings.resumeOnStart") }}</label>
          <label class="row check"><input v-model="draft.check_update" type="checkbox" /> {{ t("settings.autoCheckUpdate") }}</label>
        </div>
      </section>

      <!-- 外观 -->
      <section v-else-if="section === 'appearance'" class="sec">
        <header class="row"><h2>{{ t("settings.appearance") }}</h2></header>
        <div class="group card">
          <div class="field"><label>{{ t("settings.theme") }}</label>
            <div class="seg"><button v-for="m in ['light', 'dark', 'system']" :key="m" :class="{ on: draft.theme === m }" @click="draft.theme = m">{{ t(`settings.${m}`) }}</button></div></div>
          <div class="field"><label>{{ t("settings.accent") }}</label>
            <div class="accents">
              <button v-for="a in accents" :key="a" class="acc-btn" :class="{ on: draft.accent === a }" @click="draft.accent = a">
                <i :style="{ background: swatch[a] }" />{{ t(`settings.accents.${a}`) }}
              </button>
            </div></div>
          <div class="field"><label>{{ t("settings.language") }}</label>
            <select v-model="draft.language" class="input lang"><option value="system">{{ t("settings.system") }}</option><option v-for="l in LANGS" :key="l.id" :value="l.id">{{ l.label }}</option></select></div>
        </div>
      </section>

      <!-- 关于 -->
      <section v-else class="sec">
        <header class="row"><h2>{{ t("settings.about") }}</h2></header>
        <div class="group card about">
          <img src="/logo.svg" width="48" height="48" alt="" />
          <div class="grow">
            <div class="row"><b class="serif">{{ t("app.name") }}</b><span class="pill neutral num">v{{ info?.version }}</span></div>
            <div class="muted small">M&amp;J Group · 473276@qq.com</div>
            <div class="muted small">{{ t("settings.license") }}</div>
          </div>
          <button class="btn" :disabled="checking" @click="checkUpdate"><Icon name="refresh" :size="14" /> {{ t("settings.checkUpdate") }}</button>
        </div>
        <div v-if="update" class="banner" :class="{ warnb: update.state === 'unknown' }">
          <Icon :name="update.state === 'up_to_date' ? 'check' : 'alert'" :size="15" />
          <span>{{ update.state === "up_to_date" ? t("settings.upToDate") : update.state === "unknown" ? t("settings.updateUnknown") + (update.error ? ` (${update.error})` : "") : t("settings.updateAvailable", { v: update.latest }) }}</span>
        </div>
        <dl class="meta-list card">
          <dt>{{ t("settings.version") }}</dt><dd class="num">{{ info?.version }} · {{ info?.os }} / {{ info?.arch }}</dd>
          <dt>{{ t("settings.dataDir") }}</dt><dd class="mono selectable">{{ info?.data_dir }}</dd>
        </dl>
      </section>

      <footer v-if="section !== 'accounts' && section !== 'about'" class="savebar">
        <button class="btn ghost" @click="reset">{{ t("common.restoreDefault") }}</button>
        <span class="spacer" />
        <span v-if="dirty" class="muted small">{{ t("settings.unsaved") }}</span>
        <button class="btn" :disabled="!dirty" @click="revert">{{ t("common.cancel") }}</button>
        <button class="btn primary" :disabled="!dirty" @click="save">{{ t("common.save") }}</button>
      </footer>
    </div>

    <Modal v-if="editing" :title="editing === 'new' ? t('settings.addAccount') : t('common.edit')" :width="500" @close="editing = null">
      <AccountForm :profile="editing === 'new' ? null : editing" @saved="editing = null" @cancel="editing = null" />
    </Modal>
    <Modal v-if="removing" :title="t('settings.deleteAccount')" :width="420" @close="removing = null">
      <p style="margin:0">{{ t("settings.deleteAccountConfirm", { name: removing.name }) }}</p>
      <template #footer>
        <button class="btn ghost" @click="removing = null">{{ t("common.cancel") }}</button>
        <button class="btn danger solid" @click="removeProfile">{{ t("common.delete") }}</button>
      </template>
    </Modal>
    <UpdateDialog v-if="showUpdate && update" :status="update" @close="showUpdate = false" />
  </div>
</template>

<style scoped>
.sv { display: grid; grid-template-columns: 200px minmax(0, 1fr); height: 100%; min-height: 0; }
.snav { border-right: 1px solid var(--line); background: var(--surface); padding: 16px 10px; display: flex; flex-direction: column; gap: 2px; }
.snav h1 { padding: 0 8px 12px; }
.si { display: flex; gap: 10px; align-items: center; padding: 8px 10px; border: 0; background: none; border-radius: 8px; cursor: pointer; color: var(--text-2); text-align: left; }
.si:hover { background: var(--inset); }
.si.on { background: var(--accent-soft); color: var(--accent); font-weight: 600; }
.sbody { padding: 20px 24px 0; min-height: 0; display: flex; flex-direction: column; }
.sec { display: flex; flex-direction: column; gap: 12px; max-width: 820px; padding-bottom: 20px; }
.sec h3 { margin-top: 6px; }
.group { padding: 14px 16px; display: flex; flex-direction: column; gap: 14px; }
.group.grid, .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: 14px 20px; }
.acc { display: flex; align-items: center; gap: 12px; padding: 12px 14px; }
.avatar { width: 34px; height: 34px; border-radius: 50%; background: var(--accent-soft); color: var(--accent); display: grid; place-items: center; flex: none; }
.small { font-size: 12px; margin: 0; }
.check { gap: 8px; font-size: 13px; }
input[type="range"] { accent-color: var(--accent); }
.banner { display: flex; gap: 8px; align-items: flex-start; padding: 10px 12px; border-radius: var(--radius-sm); background: var(--info-bg); color: var(--info); font-size: 12px; overflow-wrap: anywhere; }
.banner.warnb { background: var(--warn-bg); color: var(--warn); }
.accents { display: flex; flex-wrap: wrap; gap: 8px; }
.acc-btn { display: inline-flex; align-items: center; gap: 8px; height: 32px; padding: 0 12px 0 8px; border-radius: 999px; border: 1px solid var(--line); background: var(--surface); cursor: pointer; }
.acc-btn i { width: 16px; height: 16px; border-radius: 50%; }
.acc-btn.on { border-color: var(--accent); background: var(--accent-soft); color: var(--accent); font-weight: 600; }
.lang { max-width: 240px; }
.about { flex-direction: row; align-items: center; gap: 14px; }
.serif { font-family: var(--font-serif); font-size: 16px; }
.meta-list { display: grid; grid-template-columns: 100px minmax(0, 1fr); gap: 8px 12px; padding: 14px 16px; margin: 0; font-size: 12px; }
.meta-list dt { color: var(--text-3); }
.meta-list dd { margin: 0; overflow-wrap: anywhere; }
.savebar { position: sticky; bottom: 0; display: flex; align-items: center; gap: 8px; padding: 12px 0 16px; background: var(--bg); border-top: 1px solid var(--line); max-width: 820px; margin-top: auto; }
@media (max-width: 760px) {
  .sv { grid-template-columns: minmax(0, 1fr); grid-template-rows: auto minmax(0, 1fr); }
  .snav { flex-direction: row; overflow-x: auto; border-right: 0; border-bottom: 1px solid var(--line); padding: 8px; align-items: center; }
  .snav h1 { display: none; }
  .si { white-space: nowrap; }
  .sbody { padding: 16px; }
  .about { flex-wrap: wrap; }
}
</style>
