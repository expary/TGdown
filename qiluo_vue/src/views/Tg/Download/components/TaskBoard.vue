<script setup lang="ts">
import { computed } from 'vue'
import type { TgDownloadTask, TgGroupResources, TgResourceCounts } from '@/api/tgdownload'
import type { useTaskDetail } from '../useTaskDetail'
import { dailySummary, taskMode } from '../../task-mode'
import ProgressMeter from './ProgressMeter.vue'
import TransferProgress from './TransferProgress.vue'

const props = defineProps<{
  task: TgDownloadTask
  resources?: TgGroupResources | null
  resourcesLoading: boolean
  delivery: ReturnType<typeof useTaskDetail>['delivery']['value']
  records: number
  ready: boolean
}>()
const emit = defineEmits<{ (e: 'refresh-resources'): void }>()
const mode = computed(() => taskMode(props.task.rules))
const forward = computed(() => mode.value === 'forward')
const primary = computed(
  () => mode.value === 'publish' && props.task.rules?.publish_mode !== 'none'
)
const target = computed(() =>
  mode.value === 'download'
    ? null
    : props.task.rules?.publish_mode === 'none'
      ? props.task.rules.preview_target_chat_id
      : props.task.target_chat_id
)
const total = computed(() => props.task.target_count ?? (props.ready ? props.records : undefined))
const confirmed = computed(() =>
  props.ready ? props.delivery.confirmed : props.task.forwarded_count
)
const downloaded = computed(() => props.task.downloaded_count ?? 0)
const reused = computed(() => props.task.deduplicated_count ?? 0)
const number = (value?: number) => (value == null ? '—' : value.toLocaleString('zh-CN'))
const sourceLabel = computed(() => (props.task.chat_type === 'channel' ? '来源频道' : '来源群'))
const targetLabel = computed(() => {
  const kind =
    props.task.rules?.publish_mode === 'none'
      ? props.task.rules.preview_target_chat_type
      : props.task.target_chat_type
  return kind === 'channel' ? '目标频道' : '目标群'
})
const checkedAt = computed(() => {
  const stamp = props.resources?.checked_at
  return stamp ? new Date(stamp).toLocaleTimeString('zh-CN', { hour12: false }) : ''
})
const showUpload = computed(() => {
  if (props.delivery.upload.total) return true
  const info = props.resources
  const kinds = props.task.media_types
  return (
    props.ready &&
    !props.records &&
    info &&
    !info.target_read_only &&
    (info.source_protected ||
      info.target_protected ||
      info.sender_can_reference_source === false) &&
    (!kinds?.length || kinds.some((type) => type !== 'message'))
  )
})
const forwardNote = computed(() => {
  const info = props.resources
  if (info?.target_read_only)
    return '当前账号无权在' + targetLabel.value + '发布消息，请检查发送权限。'
  if (info?.source_protected || info?.sender_can_reference_source === false) {
    const cause = info.source_protected
      ? sourceLabel.value + '已开启内容保护，无法直接转发。'
      : '发布账号无法直接引用来源消息。'
    const needsText = !props.task.media_types?.length || props.task.media_types.includes('message')
    return (
      cause +
      '可读取的媒体由来源账号下载、发布账号上传，不保留转发标记。' +
      (needsText ? '纯文字仅支持直接转发。' : '')
    )
  }
  if (info?.target_protected)
    return (
      targetLabel.value +
      '已开启内容保护。允许保存的媒体会下载后重新上传，不保留原转发标记。文字仍直接转发。'
    )
  if (info === undefined) return '正在读取群组和频道的内容保护设置…'
  if (info?.target_protected == null || info.source_protected == null)
    return '暂未确认内容保护设置。执行任务时会重新检查权限。'
  if (
    props.task.upload_account_id &&
    props.task.upload_account_id !== props.task.account_id &&
    info.sender_can_reference_source == null
  )
    return '暂未确认发布账号能否直接转发。执行时会重新检查权限。'
  if (props.delivery.upload.total)
    return '需要重新上传的媒体按文件下载，同一相册会一起发送。已确认的消息会跳过。'
  return 'Telegram 根据消息 ID 直接转发。限制直接转发的媒体会先下载，再重新上传。'
})
const inventoryRow = (label: string, group?: TgResourceCounts | null, error?: string | null) => {
  const available =
    group &&
    [group.photos, group.videos, group.documents].every((n) => Number.isSafeInteger(n) && n >= 0)
  return {
    label: label + '资源',
    value: available
      ? (group.inexact ? '约 ' : '') + number(group.photos + group.videos + group.documents)
      : '—',
    counts: available ? group : null,
    note: props.resourcesLoading ? '统计中…' : error || '群统计暂不可用'
  }
}
const inventories = computed(() => {
  const info = props.resources
  const items = [
    inventoryRow(
      sourceLabel.value,
      info?.source_counts ?? (target.value ? null : info?.counts),
      info?.source_error
    )
  ]
  if (target.value) {
    items.push(
      inventoryRow(
        targetLabel.value,
        info?.counts,
        info?.target_error || (props.task.upload_mode === 'bot' ? 'Bot 无法读取群历史' : null)
      )
    )
  }
  return items
})
const remaining = computed(() => {
  const done = forward.value ? confirmed.value : downloaded.value + reused.value
  const queued = forward.value ? (props.task.daily?.queued ?? 0) : 0
  return total.value == null || done == null ? undefined : Math.max(0, total.value - done - queued)
})
</script>

<template>
  <section class="board" aria-label="任务进度看板">
    <div class="route">
      <span class="peer">
        <span>{{ sourceLabel }}</span>
        <b :title="resources?.source_title || undefined">{{
          resources?.source_title || task.peer_id
        }}</b>
        <small v-if="resources?.source_title">{{ task.peer_id }}</small>
        <small v-if="resources?.source_protected" class="protection">内容保护</small>
      </span>
      <svg
        v-if="target"
        class="direction"
        width="18"
        height="16"
        viewBox="0 0 18 16"
        fill="none"
        aria-hidden="true"
      >
        <path
          d="M1 8h15m-5-5 5 5-5 5"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
      </svg>
      <span v-if="target" class="peer">
        <span>{{ targetLabel }}</span>
        <b :title="resources?.target_title || undefined">{{ resources?.target_title || target }}</b>
        <small v-if="resources?.target_title">{{ target }}</small>
        <small v-if="resources?.target_protected" class="protection">内容保护</small>
      </span>
      <span v-if="task.template_name" class="template-name" :title="task.template_name"
        >模板 · {{ task.template_name }}</span
      >
    </div>
    <div class="overview">
      <div class="inventories" :aria-busy="resourcesLoading">
        <div v-for="item in inventories" :key="item.label" class="inventory">
          <span class="inventory-name">{{ item.label }}</span>
          <strong>{{ item.value }}</strong>
          <span v-if="item.counts" class="breakdown">
            <span
              >照片 <b>{{ number(item.counts.photos) }}</b></span
            >
            <span
              >视频 <b>{{ number(item.counts.videos) }}</b></span
            >
            <span
              >文件 <b>{{ number(item.counts.documents) }}</b></span
            >
          </span>
          <span v-else class="breakdown">{{ item.note }}</span>
        </div>
      </div>
      <div class="meters" :aria-busy="!total && task.status === 'running'">
        <template v-if="forward">
          <ProgressMeter
            :task-status="task.status"
            label="转发进度"
            stage="forward"
            :done="confirmed"
            :total="total"
          />
          <template v-if="showUpload">
            <ProgressMeter
              :task-status="task.status"
              label="媒体下载"
              :done="delivery.upload.downloaded"
              :total="delivery.upload.total"
            />
            <ProgressMeter
              :task-status="task.status"
              label="重新上传"
              :done="delivery.upload.confirmed"
              :total="delivery.upload.total"
              stage="upload"
              :transfer="task.transfer_progress"
            />
          </template>
        </template>
        <template v-else>
          <ProgressMeter
            :task-status="task.status"
            :label="reused ? '下载进度（含去重）' : '下载进度'"
            :done="downloaded + reused"
            :total="total"
          />
          <ProgressMeter
            :task-status="task.status"
            v-if="primary"
            label="上传进度"
            :done="confirmed"
            :total="ready && total != null ? Math.max(0, total - delivery.excluded) : undefined"
            stage="upload"
            :transfer="task.transfer_progress"
          />
          <ProgressMeter
            :task-status="task.status"
            v-if="task.rules?.preview_enabled"
            label="视频预览发布"
            :done="delivery.previews"
            :total="ready ? delivery.videos : undefined"
            stage="preview"
          />
        </template>
      </div>
    </div>
    <div class="foot">
      <div class="summary">
        <span class="matched">
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M3 5h18l-7 8v5l-4 2v-7z" />
          </svg>
          本任务匹配 <b>{{ number(total) }}</b>
        </span>
        <span v-if="task.rules?.download_mode === 'monitor'">仅监听新消息</span>
        <span v-else-if="task.monitor">历史与新增消息</span>
        <span v-if="dailySummary(task)">{{ dailySummary(task) }}</span>
        <template v-if="forward">
          <span
            >已转发 <b>{{ number(confirmed) }}</b></span
          >
          <span v-if="delivery.upload.total"
            >含重新上传 {{ number(delivery.upload.confirmed) }} 条</span
          >
          <span v-if="!task.daily?.queued || remaining"
            >未确认转发 <b>{{ number(remaining) }}</b></span
          >
          <span v-if="delivery.uncertain || delivery.failed" class="warning"
            >待核对 {{ delivery.uncertain }} · 失败 {{ delivery.failed }}</span
          >
        </template>
        <template v-else>
          <span v-if="reused">已下载 {{ number(downloaded) }}</span>
          <span>已去重 {{ number(reused) }}</span>
          <template v-if="mode === 'download'">
            <span>未完成 {{ number(remaining) }}</span>
            <span :class="{ warning: delivery.failed }"
              >下载失败 {{ number(ready ? delivery.failed : undefined) }} 项</span
            >
          </template>
          <span v-else
            >{{ targetLabel }}已确认
            {{ number(primary ? confirmed : ready ? delivery.previews : undefined) }} 项</span
          >
        </template>
      </div>
      <span class="refresh">
        <span v-if="checkedAt && !resourcesLoading">资源更新于 {{ checkedAt }}</span>
        <button type="button" :disabled="resourcesLoading" @click="emit('refresh-resources')">
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M20 10a8 8 0 1 0 .1 4M20 4v6h-6" />
          </svg>
          {{ resourcesLoading ? '统计中…' : '刷新资源' }}
        </button>
      </span>
    </div>
    <p v-if="forward" class="notice" :class="{ warning: resources?.target_read_only }">{{
      forwardNote
    }}</p>
    <p v-else-if="delivery.excluded" class="notice"
      >{{ delivery.excluded }} 项按原规则无需单独上传，已从上传进度中扣除。</p
    >
    <p v-if="task.template_update" class="notice warning" role="status">{{
      task.template_update.message
    }}</p>
    <p v-else-if="task.status === 'completed' && task.monitor === false" class="notice">
      仅处理历史消息，刷新资源只更新统计。{{
        task.template_id || task.template_name
          ? '在关联模板中开启监听并保存，任务会从上次扫描位置继续。'
          : '要自动处理新消息，请选用监听模板新建任务。'
      }}
    </p>
    <TransferProgress :progress="task.transfer_progress" :task-status="task.status" />
  </section>
</template>

<style scoped lang="less">
.board {
  container: task-board / inline-size;
  margin-bottom: 12px;
  color: var(--el-text-color-regular);
  font-variant-numeric: tabular-nums;
  font-size: 13px;
  line-height: 1.5;
}
.route,
.peer,
.foot,
.summary,
.matched,
.refresh,
.refresh button {
  display: flex;
  align-items: center;
}
.route {
  flex-wrap: wrap;
  gap: 4px 12px;
  margin: 0 1px 10px;
}
.peer {
  gap: 6px;
  min-width: 0;
  max-width: calc(50% - 22px);
}
.peer:only-child {
  max-width: 100%;
}
.peer > span,
.peer small,
.direction {
  flex-shrink: 0;
}
.peer b,
.template-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.peer small,
.direction,
.template-name,
.refresh {
  font-size: 12px;
  color: var(--el-text-color-secondary);
}
.board b {
  font-weight: 600;
  color: var(--el-text-color-primary);
}
.template-name {
  margin-left: auto;
}
.overview {
  display: grid;
  grid-template-columns: minmax(308px, 33%) minmax(0, 1fr);
  align-items: center;
  padding: 14px 0;
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 12px;
  background: var(--el-fill-color-lighter);
}
.inventories {
  display: grid;
  gap: 8px;
  padding: 0 16px;
  min-width: 0;
}
.inventory,
.inventory-name,
.breakdown {
  display: flex;
  align-items: center;
  gap: 8px;
}
.inventory,
.breakdown {
  flex-wrap: wrap;
  row-gap: 2px;
  overflow-wrap: anywhere;
}
.inventory-name::before {
  content: '';
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #509eff;
}
.inventory + .inventory .inventory-name::before {
  background: #26c5a6;
}
.inventory strong {
  color: var(--el-text-color-primary);
  font-size: 18px;
  font-weight: 600;
}
.breakdown {
  font-size: 12px;
  column-gap: 12px;
  margin-left: auto;
}
.breakdown b {
  font-weight: 500;
}
.meters {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(0, 1fr);
  min-width: 0;
  border-left: 1px solid var(--el-border-color);
}
.meters > * + * {
  position: relative;
}
.meters > * + *::before {
  content: '';
  position: absolute;
  inset: 14% auto 14% 0;
  border-left: 1px solid var(--el-border-color-lighter);
}
.foot,
.summary {
  flex-wrap: wrap;
  gap: 5px 12px;
  font-size: 12px;
}
.foot {
  margin-top: 6px;
}
.summary > span + span {
  border-left: 1px solid var(--el-border-color);
  padding-left: 12px;
  line-height: 1.1;
}
.matched {
  gap: 5px;
}
.matched svg {
  color: var(--el-text-color-secondary);
}
.refresh {
  margin-left: auto;
  gap: 12px;
}
.refresh button {
  padding: 4px 0;
  gap: 4px;
  background: transparent;
  border: 0;
  font-size: inherit;
  color: var(--el-color-primary);
  cursor: pointer;
}
.refresh button:hover {
  text-decoration: underline;
}
.refresh button:disabled {
  cursor: wait;
  color: var(--el-text-color-secondary);
}
.notice {
  margin: 4px 0 0;
  font-size: 12px;
  overflow-wrap: anywhere;
}
.warning,
.peer .protection {
  color: var(--el-color-warning-dark-2);
}
.peer .protection {
  padding: 1px 6px;
  background: var(--el-color-warning-light-9);
  border-radius: 4px;
}
.board :deep(.tg-transfer-progress) {
  max-width: none;
  margin-top: 6px;
  padding: 9px 12px;
  background: var(--el-fill-color-light);
  border-radius: 8px;
}
@container task-board (min-width: 871px) {
  .overview:has(.meters > :only-child) {
    grid-template-columns: 1fr 1fr;
  }
  .overview:has(.meters > :only-child) .inventories {
    width: 100%;
    max-width: 400px;
    justify-self: center;
  }
  .board :deep(.tg-transfer-progress) {
    display: grid;
    grid-template-columns: auto minmax(100px, 1fr) auto;
    gap: 6px 15px;
    align-items: center;
  }
  .board :deep(.tg-transfer-progress__summary),
  .board :deep(.tg-transfer-progress__metrics) {
    margin: 0;
  }
  .board :deep(.tg-transfer-progress__notice) {
    grid-column: 1 / -1;
    margin: 0;
  }
}
@container task-board (max-width: 870px) {
  .overview {
    grid-template-columns: minmax(0, 1fr);
    padding: 10px 12px;
    gap: 10px;
  }
  .inventories {
    padding: 0;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 280px), 1fr));
    gap: 4px 20px;
  }
  .meters {
    padding-top: 10px;
    border-left: 0;
    border-top: 1px solid var(--el-border-color-lighter);
  }
}
@container task-board (max-width: 630px) {
  .route {
    gap: 4px;
    margin-bottom: 8px;
    font-size: 12px;
  }
  .peer {
    width: 100%;
    max-width: 100%;
  }
  .direction {
    display: none;
  }
  .template-name {
    margin-left: 0;
  }
  .inventory {
    font-size: 12px;
  }
  .breakdown {
    column-gap: 8px;
  }
  .summary {
    gap: 4px 10px;
  }
  .summary > span + span {
    padding-left: 0;
    border-left: 0;
  }
  .inventory strong {
    font-size: 15px;
  }
  .refresh button {
    min-height: 32px;
  }
}
</style>
