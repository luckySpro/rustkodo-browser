<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import Icon from "../components/Icon.vue";
import VirtualList from "../components/VirtualList.vue";
import DownloadDialog from "../components/DownloadDialog.vue";
import UploadDialog from "../components/UploadDialog.vue";
import OpDialog from "../components/OpDialog.vue";
import LinkDialog from "../components/LinkDialog.vue";
import BucketDialog from "../components/BucketDialog.vue";
import { call, isTauri, pickFiles, type BucketInfo, type ListPage, type OpKind, type RemoteObject } from "../lib/api";
import { activeProfile, errText, store, toast } from "../lib/store";
import { isFrozen, storageClasses } from "../lib/providers";
import { baseName, bytes, date } from "../lib/format";

const { t } = useI18n();

interface Row { key: string; dir: boolean; obj?: RemoteObject }

const buckets = ref<BucketInfo[]>([]);
const bucketFilter = ref("");
const bucketsLoading = ref(false);
const rows = ref<Row[]>([]);
const marker = ref<string | null>(null);
const loading = ref(false);
const loadError = ref("");
const filter = ref("");
const selected = ref(new Set<string>());
const lastClicked = ref<number | null>(null);
const listRef = ref<{ scrollToTop: () => void }>();
const dropActive = ref(false);

const dialog = ref<
  | { type: "download"; keys: string[] }
  | { type: "upload"; paths: string[]; directory?: boolean }
  | { type: "op"; op: OpKind["kind"] | "rename"; keys: string[] }
  | { type: "link"; key: string }
  | { type: "bucket"; mode: "create" | "folder" | "domain" | "remark" | "delete" }
  | null
>(null);
const rowMenu = ref<{ key: string; x: number; y: number } | null>(null);

const profileId = computed(() => activeProfile.value?.id ?? "");
const shownBuckets = computed(() => buckets.value.filter((b) => b.name.includes(bucketFilter.value.trim())));
const crumbs = computed(() => {
  const parts = store.prefix.split("/").filter(Boolean);
  return parts.map((p, i) => ({ name: p, prefix: parts.slice(0, i + 1).join("/") + "/" }));
});
const selectedKeys = computed(() => [...selected.value]);
const currentBucket = computed(() => buckets.value.find((b) => b.name === store.bucket));

async function loadBuckets() {
  if (!profileId.value) return;
  bucketsLoading.value = true;
  try {
    buckets.value = await call<BucketInfo[]>("buckets_list", { profile: profileId.value });
    if (!store.bucket && buckets.value.length) openBucket(buckets.value[0].name);
  } catch (e) {
    toast(errText(e), "danger");
  } finally {
    bucketsLoading.value = false;
  }
}

async function load(reset: boolean) {
  if (!store.bucket || loading.value) return;
  if (!reset && !marker.value) return;
  loading.value = true;
  if (reset) loadError.value = "";
  try {
    const page = await call<ListPage>("objects_list", {
      profile: profileId.value,
      bucket: store.bucket,
      prefix: store.prefix + filter.value,
      marker: reset ? null : marker.value,
      limit: store.settings?.page_size ?? 500,
    });
    const dirs: Row[] = page.common_prefixes.map((k) => ({ key: k, dir: true }));
    const files: Row[] = page.objects.filter((o) => o.key !== store.prefix).map((o) => ({ key: o.key, dir: false, obj: o }));
    if (reset) {
      rows.value = [...dirs, ...files];
      selected.value = new Set();
      listRef.value?.scrollToTop();
    } else {
      rows.value = rows.value.concat(dirs, files);
    }
    marker.value = page.next_marker ?? null;
  } catch (e) {
    if (reset) {
      rows.value = [];
      marker.value = null;
    }
    loadError.value = errText(e);
  } finally {
    loading.value = false;
  }
}

function openBucket(name: string) {
  store.bucket = name;
  store.prefix = "";
  filter.value = "";
}

function openPrefix(p: string) {
  store.prefix = p;
  filter.value = "";
}

watch(() => [store.bucket, store.prefix], () => load(true));
watch(profileId, () => {
  store.bucket = "";
  rows.value = [];
  loadBuckets();
});
let filterTimer: number | undefined;
watch(filter, () => {
  clearTimeout(filterTimer);
  filterTimer = window.setTimeout(() => load(true), 300);
});

function toggle(i: number, e: MouseEvent) {
  const key = rows.value[i].key;
  const s = new Set(selected.value);
  if (e.shiftKey && lastClicked.value !== null) {
    const [a, b] = [Math.min(lastClicked.value, i), Math.max(lastClicked.value, i)];
    for (let j = a; j <= b; j++) s.add(rows.value[j].key);
  } else if (e.metaKey || e.ctrlKey || (e.target as HTMLElement).closest(".cb")) {
    s.has(key) ? s.delete(key) : s.add(key);
  } else {
    s.clear();
    s.add(key);
  }
  lastClicked.value = i;
  selected.value = s;
}

function activate(r: Row) {
  if (r.dir) openPrefix(r.key);
  else dialog.value = { type: "download", keys: [r.key] };
}

const allChecked = computed(() => rows.value.length > 0 && selected.value.size === rows.value.length);
function toggleAll() {
  selected.value = allChecked.value ? new Set() : new Set(rows.value.map((r) => r.key));
}

function onKey(e: KeyboardEvent) {
  const tag = (e.target as HTMLElement).tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || dialog.value) return;
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "a") {
    e.preventDefault();
    selected.value = new Set(rows.value.map((r) => r.key));
  } else if (e.key === "Escape") {
    selected.value = new Set();
    rowMenu.value = null;
  } else if (e.key === "Delete" && selected.value.size) {
    dialog.value = { type: "op", op: "delete", keys: selectedKeys.value };
  }
}

function openMenu(key: string, e: MouseEvent) {
  if (!selected.value.has(key)) selected.value = new Set([key]);
  rowMenu.value = { key, x: Math.min(e.clientX, window.innerWidth - 220), y: Math.min(e.clientY, window.innerHeight - 320) };
}

function menuOp(op: OpKind["kind"] | "rename" | "link" | "download") {
  const keys = selectedKeys.value;
  rowMenu.value = null;
  if (op === "download") dialog.value = { type: "download", keys };
  else if (op === "link") dialog.value = { type: "link", key: keys[0] };
  else dialog.value = { type: "op", op, keys };
}

async function upload(directory: boolean) {
  const paths = await pickFiles(directory);
  if (paths.length) dialog.value = { type: "upload", paths, directory };
}

function fileIcon(r: Row) {
  if (r.dir) return "folder";
  if (r.obj && isFrozen(r.obj.storage_class)) return "snow";
  const k = r.key.toLowerCase();
  if (/\.(jpe?g|png|gif|webp|bmp|svg|heic|nef|raw)$/.test(k)) return "image";
  if (/\.(mp4|mov|avi|mkv|webm)$/.test(k)) return "video";
  if (/\.(zip|gz|tar|7z|rar)$/.test(k)) return "archive";
  return "file";
}

let unlistenDrop: (() => void) | undefined;
onMounted(async () => {
  window.addEventListener("keydown", onKey);
  window.addEventListener("click", closeMenu);
  if (!buckets.value.length) loadBuckets();
  if (store.bucket) load(true);
  if (isTauri) {
    const { getCurrentWebview } = await import("@tauri-apps/api/webview");
    unlistenDrop = await getCurrentWebview().onDragDropEvent((ev) => {
      const p = ev.payload;
      if (p.type === "over" || p.type === "enter") dropActive.value = !!store.bucket;
      else if (p.type === "leave") dropActive.value = false;
      else if (p.type === "drop") {
        dropActive.value = false;
        if (store.bucket && p.paths.length) dialog.value = { type: "upload", paths: p.paths };
      }
    });
  }
});
onUnmounted(() => {
  window.removeEventListener("keydown", onKey);
  window.removeEventListener("click", closeMenu);
  unlistenDrop?.();
});
function closeMenu() {
  rowMenu.value = null;
}

function onOpDone() {
  dialog.value = null;
  load(true);
}
</script>

<template>
  <div class="files">
    <section class="buckets">
      <div class="bhead">
        <h3>{{ t("files.buckets") }}</h3>
        <span class="spacer" />
        <button class="btn ghost sm icon" :title="t('common.refresh')" @click="loadBuckets"><Icon name="refresh" :size="14" /></button>
        <button class="btn ghost sm icon" :title="t('files.newBucket')" @click="dialog = { type: 'bucket', mode: 'create' }"><Icon name="plus" :size="14" /></button>
      </div>
      <div class="bsearch"><Icon name="search" :size="14" /><input v-model="bucketFilter" :placeholder="t('files.searchBucket')" /></div>
      <div class="blist scroll">
        <button v-for="b in shownBuckets" :key="b.name" class="bitem" :class="{ on: b.name === store.bucket }" @click="openBucket(b.name)">
          <Icon name="bucket" :size="15" />
          <div class="grow">
            <div class="ellipsis bname">{{ b.name }}</div>
            <div class="ellipsis muted bmeta">{{ b.region }}<template v-if="b.remark"> · {{ b.remark }}</template></div>
          </div>
          <span v-if="b.perm === 1" class="pill neutral">RO</span>
        </button>
        <div v-if="!bucketsLoading && !buckets.length" class="empty"><Icon name="bucket" :size="28" />{{ t("files.noBuckets") }}</div>
      </div>
    </section>

    <section class="browser">
      <template v-if="store.bucket">
        <header class="toolbar">
          <select class="input bucket-select" :value="store.bucket" :aria-label="t('files.buckets')" @change="openBucket(($event.target as HTMLSelectElement).value)">
            <option v-for="b in buckets" :key="b.name" :value="b.name">{{ b.name }}</option>
          </select>
          <nav class="crumbs">
            <button class="crumb" :title="t('files.root')" @click="openPrefix('')"><Icon name="bucket" :size="14" /> {{ store.bucket }}<span v-if="!crumbs.length" class="lvl">{{ t("files.root") }}</span></button>
            <template v-for="c in crumbs" :key="c.prefix">
              <Icon name="chevron" :size="12" class="muted" />
              <button class="crumb" @click="openPrefix(c.prefix)">{{ c.name }}</button>
            </template>
          </nav>
          <span class="spacer" />
          <div class="search"><Icon name="search" :size="14" /><input v-model="filter" :placeholder="t('files.filterPh')" /></div>
          <button class="btn icon" :title="t('common.refresh')" @click="load(true)"><Icon name="refresh" /></button>
          <button class="btn" @click="dialog = { type: 'bucket', mode: 'folder' }"><Icon name="plus" /> {{ t("files.newFolder") }}</button>
          <div class="split">
            <button class="btn" @click="upload(false)"><Icon name="upload" /> {{ t("files.upload") }}</button>
            <button class="btn icon" :title="t('files.uploadFolder')" @click="upload(true)"><Icon name="folder" /></button>
          </div>
          <button class="btn primary" :disabled="!selected.size" @click="dialog = { type: 'download', keys: selectedKeys }">
            <Icon name="download" /> {{ selected.size ? t("files.downloadSel", { n: selected.size }) : t("files.download") }}
          </button>
        </header>

        <div class="thead">
          <span class="cb"><input type="checkbox" :checked="allChecked" :aria-label="t('common.more')" @change="toggleAll" /></span>
          <span class="c-name">{{ t("files.name") }}</span>
          <span class="c-size">{{ t("files.size") }}</span>
          <span class="c-type">{{ t("files.type") }}</span>
          <span class="c-time">{{ t("files.modified") }}</span>
          <span class="c-act" />
        </div>
        <VirtualList ref="listRef" class="tbody" :count="rows.length" :row-height="38" :get-item="(i: number) => rows[i]" @near-end="load(false)">
          <template #default="{ item, index }">
            <div v-if="item" class="tr" :class="{ sel: selected.has(item.key) }" @click="toggle(index, $event)" @dblclick="activate(item)" @contextmenu.prevent="openMenu(item.key, $event)">
              <span class="cb"><input type="checkbox" :checked="selected.has(item.key)" tabindex="-1" /></span>
              <span class="c-name row">
                <Icon :name="fileIcon(item)" :class="item.dir ? 'dir-ico' : 'file-ico'" />
                <button v-if="item.dir" class="link ellipsis" @click.stop="openPrefix(item.key)">{{ baseName(item.key) }}</button>
                <span v-else class="ellipsis selectable">{{ baseName(item.key) }}</span>
              </span>
              <span class="c-size num muted">{{ item.dir ? "—" : bytes(item.obj?.size) }}</span>
              <span class="c-type"><span v-if="item.obj" class="pill" :class="isFrozen(item.obj.storage_class) || item.obj.storage_class === 4 ? 'info' : item.obj.storage_class ? 'warn' : 'neutral'">{{ t(`storage.${item.obj.storage_class}`) }}</span></span>
              <span class="c-time num muted">{{ item.dir ? "" : date(item.obj?.mtime_ms) }}</span>
              <span class="c-act">
                <button class="btn ghost sm icon" :title="t('files.download')" @click.stop="dialog = { type: 'download', keys: [item.key] }"><Icon name="download" :size="14" /></button>
                <button class="btn ghost sm icon" :title="t('common.more')" @click.stop="openMenu(item.key, $event)"><Icon name="more" :size="14" /></button>
              </span>
            </div>
          </template>
        </VirtualList>
        <div v-if="!loading && loadError" class="empty overlay-empty err-state"><Icon name="alert" :size="32" /><b>{{ t("files.loadFailed") }}</b><span class="selectable">{{ loadError }}</span>
          <button class="btn sm" style="pointer-events:auto" @click="load(true)"><Icon name="refresh" :size="13" /> {{ t("common.retry") }}</button></div>
        <div v-else-if="!loading && !rows.length" class="empty overlay-empty"><Icon name="folder" :size="32" />{{ t("files.empty") }}</div>
        <footer class="status">
          <span v-if="loading" class="muted">{{ t("common.loading") }}</span>
          <span v-else class="muted num">{{ marker ? t("files.loadedMore", { n: rows.length }) : t("files.loaded", { n: rows.length }) }}</span>
          <button v-if="marker && !loading" class="btn ghost sm" @click="load(false)">{{ t("files.loadMore") }}</button>
          <span class="spacer" />
          <template v-if="selected.size">
            <span class="num">{{ t("files.selected", { n: selected.size }) }}</span>
            <button class="btn sm" @click="menuOp('copy')"><Icon name="copy" :size="13" /> {{ t("files.copyTo") }}</button>
            <button class="btn sm" @click="menuOp('move')"><Icon name="move" :size="13" /> {{ t("files.move") }}</button>
            <button class="btn sm danger" @click="menuOp('delete')"><Icon name="trash" :size="13" /> {{ t("common.delete") }}</button>
          </template>
          <button v-else class="btn ghost sm" @click="dialog = { type: 'bucket', mode: 'domain' }">
            <Icon name="link" :size="13" /> {{ t("files.domain") }}: {{ activeProfile?.bucket_domains[store.bucket] || t("files.domainAuto") }}
          </button>
        </footer>
        <div v-if="dropActive" class="drop"><Icon name="upload" :size="36" />{{ t("files.dropHint", { path: store.bucket + "/" + store.prefix }) }}</div>
      </template>
      <div v-else class="empty full"><Icon name="bucket" :size="36" />{{ t("files.chooseBucket") }}</div>
    </section>

    <div v-if="rowMenu" class="ctx card" :style="{ left: rowMenu.x + 'px', top: rowMenu.y + 'px' }" @click.stop>
      <button @click="menuOp('download')"><Icon name="download" :size="14" /> {{ t("files.download") }}</button>
      <button :disabled="selected.size !== 1 || rowMenu.key.endsWith('/')" @click="menuOp('link')"><Icon name="link" :size="14" /> {{ t("files.link") }}</button>
      <hr />
      <button :disabled="selected.size !== 1" @click="menuOp('rename')"><Icon name="edit" :size="14" /> {{ t("files.rename") }}</button>
      <button @click="menuOp('move')"><Icon name="move" :size="14" /> {{ t("files.move") }}</button>
      <button @click="menuOp('copy')"><Icon name="copy" :size="14" /> {{ t("files.copyTo") }}</button>
      <button v-if="storageClasses().length > 1" @click="menuOp('change_type')"><Icon name="layers" :size="14" /> {{ t("files.changeType") }}</button>
      <button v-if="storageClasses().length > 1" @click="menuOp('restore')"><Icon name="snow" :size="14" /> {{ t("files.restore") }}</button>
      <hr />
      <button class="danger" @click="menuOp('delete')"><Icon name="trash" :size="14" /> {{ t("common.delete") }}</button>
    </div>

    <DownloadDialog v-if="dialog?.type === 'download'" :keys="dialog.keys" :bucket="store.bucket" :region="currentBucket?.region ?? ''" @close="dialog = null" />
    <UploadDialog v-if="dialog?.type === 'upload'" :paths="dialog.paths" :bucket="store.bucket" :prefix="store.prefix" :region="currentBucket?.region ?? ''" @close="dialog = null" />
    <OpDialog v-if="dialog?.type === 'op'" :op="dialog.op" :keys="dialog.keys" :bucket="store.bucket" :prefix="store.prefix" @close="dialog = null" @done="onOpDone" />
    <LinkDialog v-if="dialog?.type === 'link'" :bucket="store.bucket" :object-key="dialog.key" @close="dialog = null" />
    <BucketDialog v-if="dialog?.type === 'bucket'" :mode="dialog.mode" :bucket="store.bucket" :prefix="store.prefix" :info="currentBucket" @close="dialog = null"
      @done="(reload: string) => { dialog = null; reload === 'buckets' ? loadBuckets() : load(true); }" />
  </div>
</template>

<style scoped>
.files { display: grid; grid-template-columns: 236px minmax(0, 1fr); height: 100%; min-height: 0; }
.buckets { border-right: 1px solid var(--line); display: flex; flex-direction: column; min-height: 0; background: var(--surface); }
.bhead { display: flex; align-items: center; gap: 2px; padding: 14px 12px 8px; }
.bsearch, .search { display: flex; align-items: center; gap: 6px; border: 1px solid var(--line); border-radius: var(--radius-sm); padding: 0 8px; height: 30px; background: var(--surface); color: var(--text-3); }
.bsearch { margin: 0 12px 8px; }
.bsearch input, .search input { border: 0; outline: 0; background: transparent; width: 100%; min-width: 0; color: var(--text); user-select: text; }
.search { width: 220px; }
.blist { flex: 1; padding: 0 8px 12px; display: flex; flex-direction: column; gap: 2px; min-height: 0; }
.bitem { display: flex; align-items: center; gap: 10px; padding: 8px; border-radius: 8px; border: 0; background: none; cursor: pointer; text-align: left; color: var(--text-2); min-width: 0; }
.bitem:hover { background: var(--inset); }
.bitem.on { background: var(--accent-soft); color: var(--accent); box-shadow: inset 3px 0 0 var(--accent); }
.bname { font-weight: 600; color: var(--text); }
.bitem.on .bname { color: var(--accent); }
.bmeta { font-size: 11px; }
.browser { display: flex; flex-direction: column; min-width: 0; min-height: 0; position: relative; }
.toolbar { display: flex; align-items: center; gap: 8px; padding: 12px 16px; border-bottom: 1px solid var(--line); flex-wrap: wrap; }
.crumbs { display: flex; align-items: center; gap: 2px; min-width: 0; overflow: hidden; flex-wrap: wrap; }
.crumb { border: 0; background: none; padding: 4px 6px; border-radius: 6px; cursor: pointer; display: inline-flex; gap: 6px; align-items: center; color: var(--text-2); max-width: 220px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.crumb:hover { background: var(--inset); color: var(--text); }
.crumb:last-child { color: var(--accent); background: var(--accent-soft); font-weight: 600; }
.crumb .lvl { font-size: 11px; color: var(--text-3); font-weight: 400; }
.split { display: inline-flex; }
.split .btn:first-child { border-top-right-radius: 0; border-bottom-right-radius: 0; }
.split .btn:last-child { border-top-left-radius: 0; border-bottom-left-radius: 0; margin-left: -1px; }
.thead, .tr { display: grid; grid-template-columns: 36px minmax(0, 1fr) 96px 96px 140px 70px; align-items: center; padding: 0 12px; }
.thead { height: 34px; font-size: 12px; color: var(--text-3); border-bottom: 1px solid var(--line); background: var(--inset); }
.tbody { flex: 1; }
.tr { height: 38px; border-bottom: 1px solid color-mix(in srgb, var(--line) 50%, transparent); cursor: default; }
.tr:hover { background: var(--inset); }
.tr.sel { background: var(--accent-soft); }
.cb { display: grid; place-items: center; }
.c-act { display: flex; justify-content: flex-end; opacity: 0; }
.tr:hover .c-act, .tr.sel .c-act { opacity: 1; }
.dir-ico { color: var(--warn); }
.file-ico { color: var(--text-3); }
.link { border: 0; background: none; padding: 0; cursor: pointer; color: var(--text); font-weight: 500; text-align: left; }
.link:hover { color: var(--accent); text-decoration: underline; }
.status { display: flex; align-items: center; gap: 8px; padding: 8px 16px; border-top: 1px solid var(--line); background: var(--surface); font-size: 12px; flex-wrap: wrap; }
.overlay-empty { position: absolute; inset: 120px 0 auto 0; pointer-events: none; }
.full { height: 100%; }
.err-state { color: var(--danger); overflow-wrap: anywhere; padding: 48px 32px; }
.drop { position: absolute; inset: 8px; border: 2px dashed var(--accent); border-radius: 14px; background: color-mix(in srgb, var(--accent-soft) 85%, transparent); display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; color: var(--accent); font-weight: 600; z-index: 5; }
.ctx { position: fixed; z-index: 40; padding: 4px; width: 210px; box-shadow: var(--shadow); display: flex; flex-direction: column; }
.ctx button { display: flex; gap: 8px; align-items: center; padding: 7px 10px; border: 0; background: none; border-radius: 6px; cursor: pointer; text-align: left; color: var(--text); }
.ctx button:hover:not(:disabled) { background: var(--inset); }
.ctx button:disabled { opacity: .45; cursor: not-allowed; }
.ctx button.danger { color: var(--danger); }
.ctx hr { border: 0; border-top: 1px solid var(--line); margin: 4px 0; }
.bucket-select { display: none; width: auto; max-width: 160px; }
@media (max-width: 760px) {
  .files { grid-template-columns: minmax(0, 1fr); }
  .buckets { display: none; }
  .bucket-select { display: block; }
  .toolbar { padding: 10px; gap: 6px; }
  .toolbar .search { order: 10; width: 100%; }
  .toolbar .btn:not(.icon):not(.primary) { font-size: 0; gap: 0; width: 30px; padding: 0; }
  .crumbs { flex: 1; }
}
@media (max-width: 1100px) {
  .thead, .tr { grid-template-columns: 36px minmax(0, 1fr) 84px 70px; }
  .c-type, .c-time { display: none; }
  .search { width: 160px; }
}
</style>
