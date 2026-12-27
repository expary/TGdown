<script setup lang="ts">
import { computed, useId } from 'vue'
import type { TgTransferProgress } from '@/api/tgdownload'

const props = defineProps<{
  label: string
  done?: number
  total?: number
  taskStatus?: string
  compact?: boolean
  transfer?: TgTransferProgress | null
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

// Each confirmed source contributes one item. A pending album contributes
// the uploaded fraction of each primary file, including members already
// staged in Telegram. The server commits their receipts together.
const live = computed(() => {
  const { transfer, taskStatus, total, done } = props
  if (
    !total ||
    done == null ||
    done >= total ||
    taskStatus !== 'running' ||
    transfer?.phase !== 'uploading'
  )
    return null
  const files = transfer.files?.filter((file) => file.phase === 'uploading' && file.primary_upload)
  if (!files?.length || files.length > total - done) return null
  let points = 0
  let pending = 0
  for (const file of files) {
    const value = file.percent
    if (value == null || !Number.isFinite(value) || value < 0 || value > 100) continue
    points += value
    if (value === 100) pending++
  }
  return { points, pending, sending: files.length - pending, awaiting: done + pending === total }
})
const confirmedPercent = computed(() => {
  if (!props.total || props.done == null) return null
  return Math.min(100, Math.max(0, Math.floor((props.done * 1000) / props.total) / 10))
})
const percent = computed(() => {
  if (!live.value || props.done == null || !props.total) return confirmedPercent.value
  return Math.floor(((props.done * 100 + live.value.points) * 10) / props.total) / 10
})
const progressText = computed(() => {
  if (percent.value == null) return '—'
  if (live.value?.awaiting) return '等待确认'
  return percent.value + '%'
})
</script>

<template>
  <div
    class="meter"
    :class="[stage, { compact, complete: confirmedPercent === 100, live: !!live }]"
  >
    <div class="meter-label">
      <strong>{{ label }}</strong>
      <span v-if="total && done != null" class="meter-count">
        {{ live ? '已确认 ' : '' }}<b>{{ done.toLocaleString() }}</b> / {{ total.toLocaleString() }}
      </span>
      <span v-else>{{ emptyText }}</span>
      <span v-if="live?.pending" class="meter-note">{{ live.pending }} 个待确认</span>
      <span v-if="live?.sending" class="meter-note">{{ live.sending }} 个上传中</span>
    </div>
    <div
      :class="compact ? 'meter-track' : 'meter-dial'"
      role="progressbar"
      :aria-label="label"
      :aria-valuenow="percent ?? undefined"
      :aria-valuetext="
        percent === null
          ? emptyText
          : live
            ? progressText + '，已确认 ' + done + ' / ' + total
            : undefined
      "
      :title="live ? '按文件数计算，蓝色为正在上传或等待确认，绿色为目标已确认' : undefined"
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
        <circle
          v-if="live && confirmedPercent"
          class="meter-arc meter-receipts"
          cx="32"
          cy="32"
          r="29"
          transform="rotate(-90 32 32)"
          pathLength="100"
          stroke-dasharray="100"
          :stroke-dashoffset="100 - confirmedPercent"
          stroke="var(--el-color-success)"
        />
      </svg>
    </div>
    <strong class="meter-value" :class="{ awaiting: live?.awaiting }">{{ progressText }}</strong>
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
.upload:not(.live) {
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
.meter-label .meter-note {
  font-size: 12px;
  color: var(--el-color-primary);
}
.meter-value.awaiting {
  font-size: 11px;
  line-height: 1.2;
  max-width: 2em;
  text-align: center;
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
