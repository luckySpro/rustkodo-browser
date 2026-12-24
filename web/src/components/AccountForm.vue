<script setup lang="ts">
import { computed, reactive, ref } from "vue";
import { useI18n } from "vue-i18n";
import Icon from "./Icon.vue";
import { call, type Profile } from "../lib/api";
import { localName, providers } from "../lib/providers";
import { errText, loadProfiles, toast } from "../lib/store";

const props = defineProps<{ profile?: Profile | null }>();
const emit = defineEmits<{ saved: [Profile]; cancel: [] }>();
const { t, locale } = useI18n();

// 七牛两种接入方式之外，其余直接用平台 id
const p = props.profile;
const kind = ref<string>(
  !p ? "public" : p.mode === "s3" ? (p.provider ?? "custom") : p.uc_url && p.uc_url !== "https://uc.qiniuapi.com" ? "private" : "public",
);
const cloud = computed(() => providers.find((x) => x.id === kind.value));
const tiles = computed(() => [
  { id: "public", name: t("setup.public") },
  ...providers.filter((x) => x.id !== "custom").map((x) => ({ id: x.id, name: localName(x, locale.value) })),
  { id: "private", name: t("setup.private") },
  { id: "custom", name: t("setup.s3") },
]);
const f = reactive({
  name: p?.name ?? "",
  access_key: p?.access_key ?? "",
  secret: "",
  uc_url: p?.uc_url && kind.value === "private" ? p.uc_url : "",
  s3_endpoint: p?.s3_endpoint ?? "",
  s3_region: p?.s3_region ?? "",
  s3_path_style: p?.s3_path_style ?? false,
  buckets: (p?.buckets ?? []).join(", "),
});
const OTHER = "__other__";
const knownRegion = (id: string) => !!cloud.value?.regions.some((r) => r.id === id);
const regionPick = ref(f.s3_region && !knownRegion(f.s3_region) ? OTHER : f.s3_region);
const advanced = ref(!!f.buckets || (!!f.s3_endpoint && !!cloud.value?.endpoint));

function pick(id: string) {
  if (id === kind.value) return;
  kind.value = id;
  result.value = null;
  f.s3_endpoint = "";
  f.s3_path_style = false;
  f.s3_region = cloud.value?.regions[0]?.id ?? "";
  regionPick.value = f.s3_region;
  advanced.value = false;
}
function pickRegion(id: string) {
  regionPick.value = id;
  f.s3_region = id === OTHER ? "" : id;
}
const busy = ref(false);
const result = ref<{ ok: boolean; text: string } | null>(null);

const profile = computed<Profile>(() => ({
  id: p?.id ?? "",
  name: f.name.trim(),
  mode: cloud.value ? "s3" : "kodo",
  provider: cloud.value?.id ?? "custom",
  uc_url: kind.value === "private" ? f.uc_url.trim() : "https://uc.qiniuapi.com",
  s3_endpoint: cloud.value ? f.s3_endpoint.trim() || null : null,
  s3_region: cloud.value ? f.s3_region.trim() || null : null,
  s3_path_style: kind.value === "custom" && f.s3_path_style,
  buckets: cloud.value ? f.buckets.split(/[\s,，;；]+/).filter(Boolean) : [],
  access_key: f.access_key.trim(),
  created_at: p?.created_at ?? 0,
  remark: p?.remark ?? "",
  bucket_domains: p?.bucket_domains ?? {},
}));

const isUrl = (s: string) => /^https?:\/\/[^\s/]+/.test(s.trim());
const valid = computed(() => {
  if (!f.access_key.trim() || !(p || f.secret.trim())) return false;
  if (kind.value === "private") return isUrl(f.uc_url);
  if (!cloud.value) return true;
  if (cloud.value.endpoint) return !!f.s3_region.trim() && (!f.s3_endpoint.trim() || isUrl(f.s3_endpoint));
  return isUrl(f.s3_endpoint);
});

async function test() {
  busy.value = true;
  result.value = null;
  try {
    const n = await call<number>("profile_test", { profile: profile.value, secret: f.secret || null });
    result.value = { ok: true, text: t("setup.testOk", { n }) };
  } catch (e) {
    result.value = { ok: false, text: errText(e) };
  } finally {
    busy.value = false;
  }
}

async function save() {
  busy.value = true;
  try {
    if (!p) await call<number>("profile_test", { profile: profile.value, secret: f.secret });
    const saved = await call<Profile>("profile_save", { profile: profile.value, secret: f.secret || null });
    await loadProfiles();
    emit("saved", saved);
  } catch (e) {
    result.value = { ok: false, text: errText(e) };
    toast(errText(e), "danger");
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <form class="col form" @submit.prevent="save">
    <div class="field">
      <label>{{ t("setup.provider") }}</label>
      <div class="tiles" role="radiogroup" :aria-label="t('setup.provider')">
        <button v-for="x in tiles" :key="x.id" type="button" role="radio" :aria-checked="kind === x.id" class="tile" :class="{ on: kind === x.id }" @click="pick(x.id)">{{ x.name }}</button>
      </div>
    </div>
    <div class="field"><label>{{ t("setup.name") }}</label><input v-model="f.name" class="input" :placeholder="t('setup.namePh')" /></div>
    <div v-if="kind === 'private'" class="field">
      <label>{{ t("setup.uc") }}</label><input v-model="f.uc_url" class="input mono" placeholder="https://uc.example.com" />
      <span class="hint">{{ t("setup.ucHint") }}</span>
    </div>
    <template v-if="cloud">
      <div v-if="cloud.endpoint && cloud.regions.length > 1" class="row region">
        <div class="field grow"><label>{{ t("setup.defaultRegion") }}</label>
          <select class="input" :value="regionPick" @change="pickRegion(($event.target as HTMLSelectElement).value)">
            <option v-for="r in cloud.regions" :key="r.id" :value="r.id">{{ localName(r, locale) }} · {{ r.id }}</option>
            <option :value="OTHER">{{ t("setup.otherRegion") }}</option>
          </select>
        </div>
        <div v-if="regionPick === OTHER" class="field grow"><label>{{ t("setup.regionId") }}</label><input v-model="f.s3_region" class="input mono" spellcheck="false" :placeholder="cloud.regions[0].id" /></div>
      </div>
      <span v-if="cloud.endpoint && cloud.regions.length > 1" class="hint tight">{{ t("setup.regionHint") }}</span>
      <div v-if="!cloud.endpoint" class="field"><label>{{ t("setup.endpoint") }}</label><input v-model="f.s3_endpoint" class="input mono" spellcheck="false" :placeholder="cloud.endpoint_placeholder" /></div>
      <div v-if="kind === 'custom'" class="row">
        <div class="field grow"><label>{{ t("setup.region") }}</label><input v-model="f.s3_region" class="input mono" placeholder="us-east-1" /></div>
        <label class="row check"><input v-model="f.s3_path_style" type="checkbox" /> {{ t("setup.pathStyle") }}</label>
      </div>
    </template>
    <div class="field"><label>{{ cloud?.ak ?? t("setup.ak") }}</label><input v-model="f.access_key" class="input mono" autocomplete="off" spellcheck="false" /></div>
    <div class="field">
      <label>{{ cloud?.sk ?? t("setup.sk") }}</label>
      <input v-model="f.secret" class="input mono" type="password" autocomplete="off" :placeholder="p ? t('setup.skKeep') : ''" />
    </div>
    <template v-if="cloud">
      <button type="button" class="btn ghost sm adv" :aria-expanded="advanced" @click="advanced = !advanced"><Icon :name="advanced ? 'chevronDown' : 'chevron'" :size="13" /> {{ t("download.advanced") }}</button>
      <template v-if="advanced">
        <div class="field"><label>{{ t("setup.onlyBuckets") }}</label><input v-model="f.buckets" class="input mono" spellcheck="false" placeholder="photos, backup" /><span class="hint">{{ t("setup.onlyBucketsHint") }}</span></div>
        <div v-if="cloud.endpoint" class="field"><label>{{ t("setup.customEndpoint") }}</label><input v-model="f.s3_endpoint" class="input mono" spellcheck="false" :placeholder="cloud.endpoint" /><span class="hint">{{ t("setup.customEndpointHint") }}</span></div>
      </template>
    </template>
    <div v-if="result" class="pill" :class="result.ok ? 'ok' : 'danger'" style="height:auto;padding:6px 10px;white-space:normal">{{ result.text }}</div>
    <div class="row">
      <button type="button" class="btn" :disabled="!valid || busy" @click="test">{{ t("common.test") }}</button>
      <span class="spacer" />
      <button v-if="p" type="button" class="btn ghost" @click="emit('cancel')">{{ t("common.cancel") }}</button>
      <button type="submit" class="btn primary" :disabled="!valid || busy">{{ p ? t("common.save") : t("setup.connect") }}</button>
    </div>
  </form>
</template>

<style scoped>
.form { gap: 14px; }
.tiles { display: grid; grid-template-columns: repeat(auto-fill, minmax(104px, 1fr)); gap: 6px; }
.tile { min-height: 34px; padding: 4px 6px; border: 1px solid var(--line); border-radius: var(--radius-sm); background: var(--inset); color: var(--text-2); font-size: 12px; line-height: 1.3; cursor: pointer; }
.tile:hover { border-color: var(--accent); }
.tile.on { border-color: var(--accent); background: var(--accent-soft); color: var(--accent); font-weight: 600; }
.region { align-items: flex-end; }
.tight { margin-top: -8px; }
.adv { align-self: flex-start; }
.check { gap: 6px; font-size: 12px; color: var(--text-2); padding-top: 18px; }
</style>
