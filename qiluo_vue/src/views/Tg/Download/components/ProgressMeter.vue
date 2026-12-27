<script setup lang="ts">
import { computed, useId } from 'vue'

const props = defineProps<{
  label: string
  done?: number
  total?: number
  taskStatus?: string
  compact?: boolean
  stage?: 'upload' | 'preview' | 'forward'
}>()

const gradient = useId()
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
  <div class="meter" :class="[stage, { compact, complete: percent === 100 }]">
    <div class="meter-label">
      <strong>{{ label }}</strong>
      <span v-if="total && done != null" class="meter-count">
        <b>{{ done.toLocaleString() }}</b> / {{ total.toLocaleString() }}
      </span>
      <span v-else>{{ emptyText }}</span>
    </div>
    <div
      :class="compact ? 'meter-track' : 'meter-dial'"
      role="progressbar"
      :aria-label="label"
      :aria-valuenow="percent ?? undefined"
      :aria-valuetext="percent === null ? emptyText : undefined"
    >
      <div v-if="compact" :style="{ width: (percent ?? 0) + '%' }"></div>
      <svg v-else viewBox="0 0 64 64" fill="none" stroke-width="5" aria-hidden="true">
        <defs>
          <linearGradient :id="gradient" x1="0" y1="0" x2="1" y2="1">
            <stop stop-color="var(--dial-start)" />
            <stop offset="1" stop-color="var(--dial-end)" />
          </linearGradient>
        </defs>
        <circle cx="32" cy="32" r="29" stroke="var(--el-fill-color-darker)" />
        <circle
          class="meter-arc"
          cx="32"
          cy="32"
          r="29"
          transform="rotate(-90 32 32)"
          pathLength="100"
          stroke-dasharray="100"
          :stroke-dashoffset="100 - (percent ?? 0)"
          :stroke-linecap="percent && percent < 97 ? 'round' : 'butt'"
          :stroke="'url(#' + gradient + ')'"
        />
      </svg>
    </div>
    <strong class="meter-value">{{ percent === null ? '—' : percent + '%' }}</strong>
  </div>
</template>

<style scoped lang="less">
.meter {
  --dial-start: #56c9ff;
  --dial-end: #4375ff;
  --dial-size: 64px;
  display: grid;
  grid-template-columns: var(--dial-size) minmax(0, auto);
  align-items: center;
  justify-content: center;
  gap: 12px;
  min-width: 0;
  font-variant-numeric: tabular-nums;
  color: var(--el-text-color-primary);
  font-size: 13px;
  line-height: 1.45;
}
.upload {
  --dial-start: #47e1be;
  --dial-end: #0caf98;
}
.forward,
.preview {
  --dial-start: #cb9aff;
  --dial-end: #8769f9;
}
.meter:not(.compact) {
  padding: 0 8px;
}
.meter-label {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
  overflow-wrap: anywhere;
}
.meter-label strong {
  font-weight: 500;
  text-wrap: balance;
}
.meter-label span {
  color: var(--el-text-color-regular);
}
.meter-count b {
  font-size: 18px;
  line-height: 1.2;
  font-weight: 600;
  color: var(--el-text-color-primary);
}
.meter-dial,
.meter-value {
  grid-column: 1;
  grid-row: 1;
  justify-self: center;
}
.meter-dial,
.meter-dial svg {
  display: block;
  width: var(--dial-size);
  height: var(--dial-size);
}
.meter-value {
  font-size: 13px;
  font-weight: 600;
}
.compact {
  --meter-color: var(--el-color-primary);
  grid-template-columns: auto minmax(60px, 1fr) auto;
  gap: 10px;
  font-size: 12px;
}
.compact.complete {
  --meter-color: var(--el-color-success);
}
.compact .meter-label {
  flex-direction: row;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px 10px;
}
.compact .meter-count b {
  color: inherit;
  font: inherit;
}
.compact .meter-value {
  grid-column: 3;
  color: var(--meter-color);
}
.meter-track {
  grid-column: 2;
  grid-row: 1;
  height: 6px;
  overflow: hidden;
  border-radius: 6px;
  background: var(--el-fill-color-darker);
}
.meter-track > div {
  height: 100%;
  border-radius: inherit;
  background: var(--meter-color);
}
@container task-board (max-width: 870px) {
  .meter {
    --dial-size: 56px;
    gap: 8px;
  }
  .meter-value {
    font-size: 12px;
  }
}
@container task-board (max-width: 540px) {
  .meter:not(:only-child) {
    padding: 0 3px;
    grid-template-columns: minmax(0, 1fr);
    align-content: start;
    text-align: center;
    gap: 5px;
  }
  .meter-label {
    gap: 2px;
    font-size: 12px;
  }
  .meter-count b {
    font-size: 15px;
  }
}
@container task-board (max-width: 360px) {
  .meter-count b {
    font-size: 13px;
  }
}
@media (prefers-reduced-motion: no-preference) {
  .meter-track > div {
    transition: width 0.3s ease;
  }
  .meter-arc {
    transition: stroke-dashoffset 0.35s ease;
  }
}
</style>
