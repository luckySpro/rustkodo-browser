<script setup lang="ts">
import { computed } from "vue";
import { useI18n } from "vue-i18n";
import Icon from "./Icon.vue";
import { pickDirectory, type SaveMode, type TransferOptions } from "../lib/api";

const props = defineProps<{ o: TransferOptions }>();
const { t } = useI18n();
const modes: SaveMode[] = ["direct", "staging", "archive"];
const mode = computed(() => props.o.save_mode ?? "direct");
const limitGb = computed({
  get: () => Math.round((props.o.staging_limit_mb ?? 20480) / 1024),
  set: (v: number) => { props.o.staging_limit_mb = Math.max(1, v || 1) * 1024; },
});

async function chooseStaging() {
  const d = await pickDirectory(props.o.staging_dir || undefined);
  if (d) props.o.staging_dir = d;
}
</script>

<template>
  <div class="field save">
    <label>{{ t("save.label") }}</label>
    <div class="seg">
      <button v-for="m in modes" :key="m" :class="{ on: mode === m }" @click="o.save_mode = m">{{ t(`save.${m}`) }}</button>
    </div>
    <span class="muted hint">{{ t(`save.${mode}Hint`) }}</span>
    <div v-if="mode === 'staging'" class="sub">
      <div class="field"><label>{{ t("save.stagingDir") }}</label>
        <div class="row"><input v-model="o.staging_dir" class="input mono" :placeholder="t('save.stagingDefault')" /><button class="btn" @click="chooseStaging"><Icon name="folder" /> {{ t("common.browse") }}</button></div>
      </div>
      <div class="field"><label>{{ t("save.stagingLimit") }}</label>
        <input v-model.number="limitGb" class="input num" type="number" min="1" max="4096" />
        <span class="muted hint">{{ t("save.stagingLimitHint") }}</span>
      </div>
    </div>
    <div v-if="mode === 'archive'" class="sub">
      <div class="field"><label>{{ t("save.volume") }}</label>
        <select v-model.number="o.archive_volume_mb" class="input">
          <option :value="1000">1 GB</option>
          <option :value="4000">{{ t("save.volumeFat") }}</option>
          <option :value="16000">16 GB</option>
        </select>
      </div>
    </div>
  </div>
</template>

<style scoped>
.save { gap: 6px; }
.hint { font-size: 12px; line-height: 1.5; overflow-wrap: anywhere; }
.sub { display: flex; flex-direction: column; gap: 10px; padding: 10px 12px; border: 1px solid var(--line); border-radius: var(--radius-sm); background: var(--inset); }
.num { max-width: 140px; }
.seg { flex-wrap: wrap; }
</style>
