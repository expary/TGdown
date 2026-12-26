<script setup lang="ts">
import { computed } from 'vue'

const props = defineProps<{
  label: string
  done?: number
  total?: number
  taskStatus?: string
  compact?: boolean
  upload?: boolean
}>()

const emptyText = computed(() => {
  if (props.total !== 0) return '等待统计'
  switch (props.taskStatus) {
    case 'pending':
      return '排队中'
    case 'running':
      return '扫描中'
    case 'error':
      return '等待重试'
    case 'monitoring':
      return '等待新消息'
    default:
      return '暂无匹配'
  }
})

// Avoid rounding an incomplete batch up to 100%, even for large histories.
const percent = computed(() => {
  if (!props.total || props.done == null) return null
  return Math.min(100, Math.max(0, Math.floor((props.done * 1000) / props.total) / 10))
})
</script>

<template>
  <div class="meter" :class="{ compact, upload, complete: percent === 100 }">
    <div class="meter-label">
      <strong>{{ label }}</strong>
      <span v-if="total && done != null"
        >{{ done.toLocaleString() }} / {{ total.toLocaleString() }}</span
      >
      <span v-else>{{ emptyText }}</span>
    </div>
    <div
      class="meter-track"
      role="progressbar"
      :aria-label="label"
      :aria-valuenow="percent ?? undefined"
      :aria-valuetext="percent === null ? emptyText : undefined"
    >
      <div :style="{ width: (percent ?? 0) + '%' }"></div>
    </div>
    <strong class="meter-value">{{ percent === null ? '—' : percent + '%' }}</strong>
  </div>
</template>

<style scoped lang="less">
.meter {
  --meter-color: var(--el-color-primary);
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 8px 14px;
  align-items: center;
  font-variant-numeric: tabular-nums;
  font-size: 14px;
  color: var(--el-text-color-primary);
}
.upload,
.complete {
  --meter-color: var(--el-color-success);
}
.meter-label {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px 10px;
}
.meter-label span {
  font-size: 13px;
  color: var(--el-text-color-regular);
}
.meter-value {
  grid-column: 2;
  grid-row: 1;
  color: var(--meter-color);
  font-size: 16px;
}
.meter-track {
  grid-column: 1 / -1;
  height: 9px;
  overflow: hidden;
  border-radius: 6px;
  background: var(--el-fill-color-darker);
}
.meter-track > div {
  height: 100%;
  border-radius: inherit;
  background: var(--meter-color);
}
.compact {
  grid-template-columns: auto minmax(60px, 1fr) auto;
  gap: 10px;
  font-size: 12px;
}
.compact .meter-value {
  grid-column: 3;
  font-size: 13px;
}
.compact .meter-track {
  grid-column: 2;
  grid-row: 1;
  height: 6px;
}
.compact .meter-label span {
  font-size: 12px;
}
@media (prefers-reduced-motion: no-preference) {
  .meter-track > div {
    transition: width 0.3s ease;
  }
}
</style>
