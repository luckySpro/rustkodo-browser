<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { useI18n } from "vue-i18n";
import Modal from "./Modal.vue";
import { call, type BucketInfo, type RegionInfo } from "../lib/api";
import { localName, providerOf } from "../lib/providers";
import { activeProfile, errText, loadProfiles, toast } from "../lib/store";

type Mode = "create" | "folder" | "domain" | "remark" | "delete";
const props = defineProps<{ mode: Mode; bucket: string; prefix: string; info?: BucketInfo }>();
const emit = defineEmits<{ close: []; done: [reload: "buckets" | "files"] }>();
const { t, locale } = useI18n();

const name = ref("");
const region = ref("");
const regions = ref<RegionInfo[]>([]);
const remark = ref(props.info?.remark ?? "");
const domains = ref<string[]>([]);
const domain = ref(activeProfile.value?.bucket_domains[props.bucket] ?? "");
const confirmName = ref("");
const busy = ref(false);
const regionLabel = (r: RegionInfo) => {
  const c = providerOf(activeProfile.value)?.regions.find((x) => x.id === r.id);
  return c ? localName(c, locale.value) : r.label;
};
const pid = computed(() => activeProfile.value!.id);

onMounted(async () => {
  try {
    if (props.mode === "create") {
      regions.value = await call<RegionInfo[]>("regions_list", { profile: pid.value });
      region.value = regions.value[0]?.id ?? "";
    } else if (props.mode === "domain") {
      domains.value = await call<string[]>("bucket_domains", { profile: pid.value, bucket: props.bucket });
    }
  } catch (e) {
    toast(errText(e), "danger");
  }
});

const title = computed(() => ({
  create: t("files.newBucket"), folder: t("files.newFolder"), domain: t("files.domain"),
  remark: t("files.bucketRemark"), delete: t("files.deleteBucket"),
})[props.mode]);

const valid = computed(() => {
  switch (props.mode) {
    case "create": return /^[a-z0-9][a-z0-9-]{2,62}$/.test(name.value) && !!region.value;
    case "folder": return !!name.value.trim() && !name.value.includes("/");
    case "domain": return !domain.value || /^https?:\/\/[^\s/]+/.test(domain.value);
    case "delete": return confirmName.value === props.bucket;
    default: return true;
  }
});

async function submit() {
  busy.value = true;
  try {
    switch (props.mode) {
      case "create":
        await call("bucket_create", { profile: pid.value, name: name.value, region: region.value });
        emit("done", "buckets");
        break;
      case "folder":
        await call("folder_create", { profile: pid.value, bucket: props.bucket, key: props.prefix + name.value.trim() + "/" });
        emit("done", "files");
        break;
      case "remark":
        await call("bucket_remark", { profile: pid.value, name: props.bucket, remark: remark.value });
        emit("done", "buckets");
        break;
      case "domain":
        await call("profile_set_domain", { id: pid.value, bucket: props.bucket, domain: domain.value.trim() || null });
        await loadProfiles();
        emit("done", "files");
        break;
      case "delete":
        await call("bucket_delete", { profile: pid.value, name: props.bucket });
        emit("done", "buckets");
        break;
    }
  } catch (e) {
    toast(errText(e), "danger");
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <Modal :title="title" :width="460" @close="emit('close')">
    <template v-if="mode === 'create'">
      <div class="field"><label>{{ t("files.bucketName") }}</label><input v-model="name" class="input mono" @keydown.enter="valid && submit()" /><span class="hint">{{ t("files.bucketNameHint") }}</span></div>
      <div class="field"><label>{{ t("files.bucketRegion") }}</label>
        <select v-model="region" class="input"><option v-for="r in regions" :key="r.id" :value="r.id">{{ regionLabel(r) }} ({{ r.id }})</option></select>
      </div>
    </template>
    <div v-else-if="mode === 'folder'" class="field">
      <label>{{ t("files.folderName") }}</label>
      <input v-model="name" class="input mono" @keydown.enter="valid && submit()" />
      <span class="hint mono">{{ bucket }}/{{ prefix }}{{ name }}/</span>
    </div>
    <div v-else-if="mode === 'remark'" class="field"><label>{{ t("files.bucketRemark") }}</label><input v-model="remark" class="input" maxlength="100" /></div>
    <template v-else-if="mode === 'domain'">
      <p class="muted p">{{ t("files.domainHint") }}</p>
      <div class="field">
        <label>{{ t("files.domain") }}</label>
        <input v-model="domain" class="input mono" list="bucket-domains" placeholder="https://cdn.example.com" />
        <datalist id="bucket-domains"><option v-for="d in domains" :key="d" :value="d.startsWith('http') ? d : 'http://' + d" /></datalist>
        <span class="hint">{{ t("files.domainEmpty") }}</span>
      </div>
    </template>
    <template v-else>
      <p class="p">{{ t("files.deleteBucketConfirm", { name: bucket }) }}</p>
      <div class="field"><label>{{ t("ops.typeBucket", { name: bucket }) }}</label><input v-model="confirmName" class="input mono" :placeholder="bucket" /></div>
    </template>
    <template #footer>
      <button class="btn ghost" @click="emit('close')">{{ t("common.cancel") }}</button>
      <button class="btn primary" :class="{ 'danger solid': mode === 'delete' }" :disabled="!valid || busy" @click="submit">
        {{ mode === "delete" ? t("common.delete") : t("common.save") }}
      </button>
    </template>
  </Modal>
</template>

<style scoped>
.p { margin: 0; font-size: 12px; }
</style>
