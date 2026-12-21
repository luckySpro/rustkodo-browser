<script setup lang="ts" generic="T">
// 定高虚拟列表：只渲染可见行，百万行也不卡。
import { computed, onMounted, onUnmounted, ref, watch } from "vue";

const props = defineProps<{ count: number; rowHeight: number; overscan?: number; getItem: (i: number) => T | undefined }>();
const emit = defineEmits<{ range: [start: number, end: number]; nearEnd: [] }>();
const el = ref<HTMLElement>();
const scrollTop = ref(0);
const height = ref(400);
let ro: ResizeObserver | undefined;

const start = computed(() => Math.max(0, Math.floor(scrollTop.value / props.rowHeight) - (props.overscan ?? 6)));
const end = computed(() => Math.min(props.count, Math.ceil((scrollTop.value + height.value) / props.rowHeight) + (props.overscan ?? 6)));
const rows = computed(() => {
  const out: { i: number; item: T | undefined }[] = [];
  for (let i = start.value; i < end.value; i++) out.push({ i, item: props.getItem(i) });
  return out;
});

watch([start, end, () => props.count], ([s, e]) => {
  emit("range", s, e);
  if (e >= props.count - 20) emit("nearEnd");
}, { immediate: true });

function onScroll() {
  scrollTop.value = el.value?.scrollTop ?? 0;
}
onMounted(() => {
  ro = new ResizeObserver(() => (height.value = el.value?.clientHeight ?? 400));
  if (el.value) ro.observe(el.value);
});
onUnmounted(() => ro?.disconnect());
defineExpose({ scrollToTop: () => el.value && (el.value.scrollTop = 0) });
</script>

<template>
  <div ref="el" class="vlist" @scroll.passive="onScroll">
    <div :style="{ height: count * rowHeight + 'px', position: 'relative' }">
      <div v-for="r in rows" :key="r.i" class="vrow" :style="{ transform: `translateY(${r.i * rowHeight}px)`, height: rowHeight + 'px' }">
        <slot :item="r.item" :index="r.i" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.vlist { overflow: auto; position: relative; min-height: 0; }
.vrow { position: absolute; left: 0; right: 0; top: 0; }
</style>
