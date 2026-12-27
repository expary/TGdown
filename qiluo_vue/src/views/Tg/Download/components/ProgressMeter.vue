<script setup lang="ts">
import { computed } from 'vue'
import type { TgTransferProgress } from '@/api/tgdownload'

const props = defineProps<{
  label: string
  done?: number
  total?: number
  taskStatus?: string
  compact?: boolean
  upload?: boolean
  transfer?: TgTransferProgress | null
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
  <div class="meter" :class="{ compact, upload, complete: confirmedPercent === 100, live: !!live }">
    <div class="meter-label">
      <strong>{{ label }}</strong>
      <span v-if="total && done != null"
        >{{ live ? '已确认 ' : '' }}{{ done.toLocaleString() }} / {{ total.toLocaleString() }}</span
      >
      <span v-else>{{ emptyText }}</span>
      <span v-if="live?.pending">{{ live.pending }} 个待确认</span>
      <span v-if="live?.sending">{{ live.sending }} 个上传中</span>
    </div>
    <div
      class="meter-track"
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
      <div :style="{ width: (percent ?? 0) + '%' }"></div>
      <div
        v-if="live"
        class="meter-receipts"
        :style="{ width: (confirmedPercent ?? 0) + '%' }"
      ></div>
    </div>
    <strong class="meter-value">{{ progressText }}</strong>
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
.live {
  --meter-color: var(--el-color-primary);
}
.meter-track {
  position: relative;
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
.meter-track > .meter-receipts {
  position: absolute;
  inset: 0 auto 0 0;
  background: var(--el-color-success);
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
