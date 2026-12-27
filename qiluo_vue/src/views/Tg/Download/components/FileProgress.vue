<script setup lang="ts">
import { computed } from 'vue'
import type { TgFileProgress } from '@/api/tgdownload'

const props = defineProps<{
  file?: TgFileProgress
  status: string
  label: string
  taskStatus?: string
  previewComplete?: boolean
  stale: boolean
  error?: string | null
}>()

const stages: Record<TgFileProgress['phase'], string> = {
  queued: '排队中',
  downloading: '下载中',
  uploading: '上传中',
  transcoding: '视频转码',
  audio_transcoding: '音频转码',
  remuxing: '重封装',
  probing: '检测视频',
  cover: '生成封面',
  preview: '生成预览',
  preview_frames: '预览取帧',
  converting: '转换图片',
  preparing: '处理文件'
}

const state = computed(() => {
  const { file, status, taskStatus, stale } = props
  if (file && taskStatus === 'running' && !stale) {
    const ffmpeg =
      ['transcoding', 'audio_transcoding', 'remuxing', 'preview', 'preview_frames'].includes(
        file.phase
      ) ||
      (file.phase === 'cover' && file.percent != null)
    const progress =
      typeof file.percent === 'number' && Number.isFinite(file.percent)
        ? Math.max(0, Math.min(100, Math.floor(file.percent)))
        : undefined
    const awaiting = file.phase === 'uploading' && progress === 100
    const finalizing = file.phase === 'downloading' && progress === 100
    const queued = file.phase === 'queued'
    const percent = queued || awaiting || finalizing ? undefined : progress
    return {
      label: awaiting ? '待确认' : finalizing ? '保存中' : stages[file.phase] || '处理中',
      tone: queued ? 'muted' : file.phase === 'downloading' ? 'active' : 'processing',
      percent,
      spin: !queued && percent == null,
      ffmpeg
    }
  }
  if (status === 'failed' || (props.error && status !== 'unconfirmed')) {
    return { label: '失败', tone: 'failed' }
  }
  if (status === 'downloading') {
    if (stale) return { label: '待刷新', tone: 'muted' }
    if (taskStatus === 'paused' || taskStatus === 'pausing')
      return { label: '已暂停', tone: 'muted' }
    if (taskStatus === 'error') return { label: '已中断', tone: 'failed' }
    if (taskStatus === 'running') return { label: props.label, tone: 'active', spin: true }
    return { label: '等待中', tone: 'muted' }
  }
  if (['downloaded', 'uploaded', 'forwarded'].includes(status)) {
    // A preview receipt proves that FFmpeg produced the clip. A downloaded
    // video alone does not prove it was transcoded or even needed processing.
    return {
      label: props.label,
      tone: 'done',
      percent: 100,
      previewDone: status === 'downloaded' && props.previewComplete
    }
  }
  return { label: props.label, tone: status === 'unconfirmed' ? 'warning' : 'muted' }
})
const name = computed(() => {
  const { label, ffmpeg, previewDone } = state.value
  if (previewDone) return label + ' · FFmpeg 预览完成'
  return ffmpeg ? 'FFmpeg ' + label : label
})
</script>

<template>
  <div
    class="tg-file-progress"
    :class="'is-' + state.tone"
    :title="state.tone === 'failed' && error ? error : name"
  >
    <div
      class="tg-file-progress__ring"
      role="progressbar"
      :aria-label="name"
      aria-valuemin="0"
      aria-valuemax="100"
      :aria-valuenow="state.percent"
      :aria-valuetext="state.percent == null ? name : name + ' ' + state.percent + '%'"
    >
      <svg viewBox="0 0 40 40" fill="none" aria-hidden="true">
        <circle cx="20" cy="20" r="18" stroke="var(--el-border-color)" />
        <circle
          v-if="state.spin || state.percent != null"
          cx="20"
          cy="20"
          r="18"
          stroke="currentColor"
          pathLength="100"
          :stroke-dasharray="(state.spin ? 28 : state.percent) + ' 100'"
          :class="{ 'is-spinning': state.spin }"
        />
      </svg>
      <span v-if="state.percent != null">{{ state.percent }}%</span>
      <span v-else-if="state.tone === 'failed'">!</span>
      <span v-else-if="!state.spin">–</span>
    </div>
    <span class="tg-file-progress__label">
      <small v-if="state.ffmpeg">FFmpeg</small>
      {{ state.label }}
      <small v-if="state.previewDone">FFmpeg 完成</small>
    </span>
  </div>
</template>

<style scoped lang="less">
.tg-file-progress {
  display: flex;
  gap: 8px;
  align-items: center;
  color: var(--el-text-color-secondary);
  font-size: 13px;
  line-height: 17px;
  white-space: nowrap;

  &.is-active {
    color: var(--el-color-primary);
  }
  &.is-processing {
    color: var(--el-color-primary);
  }
  &.is-done {
    color: var(--el-color-success);
  }
  &.is-failed {
    color: var(--el-color-danger);
  }
  &.is-warning {
    color: var(--el-color-warning);
  }

  &__label small {
    display: block;
    font-size: 11px;
    line-height: 15px;
  }
  &__ring {
    position: relative;
    display: grid;
    width: 36px;
    height: 36px;
    flex: none;
    place-items: center;
    font-size: 10px;
    font-variant-numeric: tabular-nums;
    font-weight: 600;
  }
  svg {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    stroke-width: 3;
    transform: rotate(-90deg);
  }
  .is-spinning {
    transform-origin: center;
    animation: tg-file-spin 1.2s linear infinite;
  }
  @media (prefers-reduced-motion: reduce) {
    .is-spinning {
      animation: none;
    }
  }
}
@keyframes tg-file-spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
