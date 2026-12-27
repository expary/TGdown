<script setup lang="ts">
import { computed } from 'vue'
import { ElProgress } from 'element-plus'
import type { TgTransferProgress } from '@/api/tgdownload'

const props = defineProps<{
  progress?: TgTransferProgress | null
  taskStatus?: string
}>()

const nonNegative = (value?: number | null) =>
  typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0

const formatBytes = (bytes: number) => {
  const value = nonNegative(bytes)
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB']
  const index = value
    ? Math.max(0, Math.min(Math.floor(Math.log(value) / Math.log(1024)), units.length - 1))
    : 0
  const amount = value / 1024 ** index
  return `${index ? amount.toFixed(amount >= 10 ? 1 : 2) : Math.floor(amount)} ${units[index]}`
}

const formatDuration = (seconds?: number | null) => {
  if (seconds == null || !Number.isFinite(seconds) || seconds < 0) return '计算中'
  const remaining = Math.ceil(seconds)
  if (!remaining) return '不足 1 秒'
  if (remaining < 60) return `${remaining} 秒`
  if (remaining < 3600) return `${Math.floor(remaining / 60)} 分 ${remaining % 60} 秒`
  return `${Math.floor(remaining / 3600)} 小时 ${Math.floor((remaining % 3600) / 60)} 分`
}

const transfer = computed(() => {
  const progress = props.progress
  if (!progress || progress.phase === 'idle' || progress.phase === 'processing') return null
  if (props.taskStatus && !['pending', 'running', 'pausing'].includes(props.taskStatus)) {
    return null
  }
  const transferred = nonNegative(progress.transferred_bytes)
  const total = nonNegative(progress.total_bytes)
  const queued = progress.phase === 'queued'
  const uploaded = progress.phase === 'uploading' && total > 0 && transferred >= total
  const remaining = formatDuration(progress.eta_seconds)
  return {
    queued,
    uploaded,
    label: queued ? '等待传输名额' : progress.phase === 'uploading' ? '上传中' : '下载中',
    activeFiles: Math.floor(nonNegative(progress.active_files)),
    amount: total
      ? `${formatBytes(transferred)} / ${formatBytes(total)}`
      : formatBytes(transferred),
    totalKnown: total > 0,
    percentage: total ? Math.min(100, (transferred / total) * 100) : 0,
    speed: `${formatBytes(progress.bytes_per_second)}/s`,
    remaining: uploaded
      ? '等待 Telegram 确认'
      : remaining === '计算中'
        ? '剩余时间计算中'
        : `预计剩余 ${remaining}`
  }
})
</script>

<template>
  <div v-if="transfer" class="tg-transfer-progress" aria-label="当前文件传输进度">
    <div class="tg-transfer-progress__summary">
      <strong>{{ transfer.label }}</strong>
      <span v-if="transfer.activeFiles">活动文件 {{ transfer.activeFiles }} 个</span>
      <span v-if="!transfer.queued" class="tg-transfer-progress__amount">{{
        transfer.amount
      }}</span>
      <strong v-if="!transfer.queued && transfer.totalKnown"
        >{{ Math.floor(transfer.percentage * 10) / 10 }}%</strong
      >
      <span v-if="!transfer.queued && !transfer.totalKnown">总量待确认</span>
    </div>
    <template v-if="!transfer.queued">
      <ElProgress
        v-if="transfer.totalKnown"
        :percentage="transfer.percentage"
        :show-text="false"
        :stroke-width="5"
        aria-label="字节传输进度"
      />
      <div class="tg-transfer-progress__metrics">
        <span>{{ transfer.speed }}</span>
        <span>{{ transfer.remaining }}</span>
      </div>
      <p v-if="transfer.uploaded" class="tg-transfer-progress__notice">
        文件已传输，消息发送结果以任务状态为准。
      </p>
    </template>
  </div>
</template>

<style scoped lang="less">
.tg-transfer-progress {
  max-width: 680px;
  margin-top: 12px;
  font-size: 12px;
  color: var(--el-text-color-secondary);
  font-variant-numeric: tabular-nums;
}

.tg-transfer-progress__summary,
.tg-transfer-progress__metrics {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 12px;
}

.tg-transfer-progress__summary {
  margin-bottom: 8px;
}

.tg-transfer-progress__summary strong {
  color: var(--el-color-primary);
  font-weight: 500;
}

.tg-transfer-progress__amount {
  color: var(--el-text-color-regular);
}

.tg-transfer-progress__metrics {
  justify-content: space-between;
  margin-top: 6px;
}

.tg-transfer-progress__notice {
  margin: 6px 0 0;
}
</style>
