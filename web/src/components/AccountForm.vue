<script setup lang="ts">
import { computed, reactive, ref } from "vue";
import { useI18n } from "vue-i18n";
import { call, type Profile } from "../lib/api";
import { errText, loadProfiles, toast } from "../lib/store";

const props = defineProps<{ profile?: Profile | null }>();
const emit = defineEmits<{ saved: [Profile]; cancel: [] }>();
const { t } = useI18n();

type Kind = "public" | "private" | "s3";
const p = props.profile;
const kind = ref<Kind>(p ? (p.mode === "s3" ? "s3" : p.uc_url && p.uc_url !== "https://uc.qiniuapi.com" ? "private" : "public") : "public");
const f = reactive({
  name: p?.name ?? "",
  access_key: p?.access_key ?? "",
  secret: "",
  uc_url: p?.uc_url && kind.value === "private" ? p.uc_url : "",
  s3_endpoint: p?.s3_endpoint ?? "",
  s3_region: p?.s3_region ?? "",
  s3_path_style: p?.s3_path_style ?? false,
});
const busy = ref(false);
const result = ref<{ ok: boolean; text: string } | null>(null);

const profile = computed<Profile>(() => ({
  id: p?.id ?? "",
  name: f.name.trim(),
  mode: kind.value === "s3" ? "s3" : "kodo",
  uc_url: kind.value === "private" ? f.uc_url.trim() : "https://uc.qiniuapi.com",
  s3_endpoint: kind.value === "s3" ? f.s3_endpoint.trim() : null,
  s3_region: kind.value === "s3" ? f.s3_region.trim() || null : null,
  s3_path_style: kind.value === "s3" && f.s3_path_style,
  access_key: f.access_key.trim(),
  created_at: p?.created_at ?? 0,
  remark: p?.remark ?? "",
  bucket_domains: p?.bucket_domains ?? {},
}));

const valid = computed(() =>
  f.access_key.trim() && (p || f.secret.trim()) &&
  (kind.value !== "private" || /^https?:\/\//.test(f.uc_url.trim())) &&
  (kind.value !== "s3" || /^https?:\/\//.test(f.s3_endpoint.trim())));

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
    <div class="seg">
      <button type="button" :class="{ on: kind === 'public' }" @click="kind = 'public'">{{ t("setup.public") }}</button>
      <button type="button" :class="{ on: kind === 'private' }" @click="kind = 'private'">{{ t("setup.private") }}</button>
      <button type="button" :class="{ on: kind === 's3' }" @click="kind = 's3'">{{ t("setup.s3") }}</button>
    </div>
    <div class="field"><label>{{ t("setup.name") }}</label><input v-model="f.name" class="input" :placeholder="t('setup.namePh')" /></div>
    <div v-if="kind === 'private'" class="field">
      <label>{{ t("setup.uc") }}</label><input v-model="f.uc_url" class="input mono" placeholder="https://uc.example.com" />
      <span class="hint">{{ t("setup.ucHint") }}</span>
    </div>
    <template v-if="kind === 's3'">
      <div class="field"><label>{{ t("setup.endpoint") }}</label><input v-model="f.s3_endpoint" class="input mono" placeholder="https://s3.cn-east-1.qiniucs.com" /></div>
      <div class="row">
        <div class="field grow"><label>{{ t("setup.region") }}</label><input v-model="f.s3_region" class="input mono" placeholder="cn-east-1" /></div>
        <label class="row check"><input v-model="f.s3_path_style" type="checkbox" /> {{ t("setup.pathStyle") }}</label>
      </div>
    </template>
    <div class="field"><label>{{ t("setup.ak") }}</label><input v-model="f.access_key" class="input mono" autocomplete="off" spellcheck="false" /></div>
    <div class="field">
      <label>{{ t("setup.sk") }}</label>
      <input v-model="f.secret" class="input mono" type="password" autocomplete="off" :placeholder="p ? t('setup.skKeep') : ''" />
    </div>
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
.check { gap: 6px; font-size: 12px; color: var(--text-2); padding-top: 18px; }
</style>
