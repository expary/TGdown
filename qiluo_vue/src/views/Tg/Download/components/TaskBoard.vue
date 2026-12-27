<script setup lang="ts">
import { computed } from 'vue'
import type { TgDownloadTask, TgGroupResources, TgResourceCounts } from '@/api/tgdownload'
import type { useTaskDetail } from '../useTaskDetail'
import { taskMode } from '../../task-mode'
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
const icons = {
  group: 'M3 6h7l2 2h9v11H3z M3 6V4h7l2 2h7v2',
  match: 'M3 5h18l-7 8v5l-4 2v-7z',
  send: 'M3 10l18-7-7 18-3-8z M11 13L21 3',
  wait: 'M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0 M12 7v5l3 2',
  download: 'M12 3v12m-5-5 5 5 5-5 M4 16v4h16v-4',
  upload: 'M12 15V3m-5 5 5-5 5 5 M4 16v4h16v-4'
}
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
const resourceCard = (label: string, group?: TgResourceCounts | null, error?: string | null) => {
  const available =
    group &&
    [group.photos, group.videos, group.documents].every((n) => Number.isSafeInteger(n) && n >= 0)
  return {
    label: label + '资源',
    value: available
      ? (group.inexact ? '约 ' : '') + number(group.photos + group.videos + group.documents)
      : '—',
    icon: icons.group,
    note: available
      ? '照片 ' +
        number(group.photos) +
        ' · 视频 ' +
        number(group.videos) +
        ' · 文件 ' +
        number(group.documents)
      : props.resourcesLoading
        ? '统计中…'
        : error || '群统计暂不可用'
  }
}
const cards = computed(() => {
  const info = props.resources
  const items = [
    resourceCard(
      sourceLabel.value,
      info?.source_counts ?? (target.value ? null : info?.counts),
      info?.source_error
    )
  ]
  if (target.value) {
    items.push(
      resourceCard(
        targetLabel.value,
        info?.counts,
        info?.target_error || (props.task.upload_mode === 'bot' ? 'Bot 无法读取群历史' : null)
      )
    )
  }
  items.push({
    label: '本任务匹配',
    value: number(total.value),
    icon: icons.match,
    note:
      props.task.rules?.download_mode === 'monitor'
        ? '仅监听新消息'
        : props.task.monitor
          ? '历史与新增消息'
          : '仅历史消息'
  })
  if (forward.value) {
    const left =
      total.value == null || confirmed.value == null
        ? undefined
        : Math.max(0, total.value - confirmed.value)
    items.push(
      {
        label: '已转发',
        value: number(confirmed.value),
        icon: icons.send,
        note: props.delivery.upload.total
          ? '含重新上传 ' + number(props.delivery.upload.confirmed) + ' 条'
          : targetLabel.value + '已确认'
      },
      {
        label: '未确认转发',
        value: number(left),
        icon: icons.wait,
        note:
          props.delivery.uncertain || props.delivery.failed
            ? '待核对 ' + props.delivery.uncertain + ' · 失败 ' + props.delivery.failed
            : left === 0
              ? '暂无待处理消息'
              : '尚未收到回执'
      }
    )
  } else {
    items.push({
      label: '已下载',
      value: number(downloaded.value),
      icon: icons.download,
      note: '另有 ' + number(reused.value) + ' 项已去重'
    })
    if (mode.value === 'publish') {
      items.push({
        label: primary.value ? '已上传' : '已发布预览',
        value: number(
          primary.value ? confirmed.value : props.ready ? props.delivery.previews : undefined
        ),
        icon: icons.upload,
        note: targetLabel.value + '已确认'
      })
    } else {
      items.push({
        label: '未完成',
        value: number(
          total.value == null
            ? undefined
            : Math.max(0, total.value - downloaded.value - reused.value)
        ),
        icon: icons.wait,
        note: '下载失败 ' + number(props.ready ? props.delivery.failed : undefined) + ' 项'
      })
    }
  }
  return items
})
</script>

<template>
  <section class="board" aria-label="任务进度看板">
    <div class="route">
      <span class="peer">
        {{ sourceLabel }} <b>{{ resources?.source_title || task.peer_id }}</b>
        <small v-if="resources?.source_title">{{ task.peer_id }}</small>
        <small v-if="resources?.source_protected" class="protection">内容保护</small>
      </span>
      <span v-if="target" class="peer">
        {{ targetLabel }} <b>{{ resources?.target_title || target }}</b>
        <small v-if="resources?.target_title">{{ target }}</small>
        <small v-if="resources?.target_protected" class="protection">内容保护</small>
      </span>
      <span v-if="task.template_name" class="template-name" :title="task.template_name"
        >模板 · {{ task.template_name }}</span
      >
    </div>
    <div class="cards" :class="{ dual: target }" :aria-busy="resourcesLoading">
      <div
        v-for="card in cards"
        :key="card.label"
        class="stat"
        :class="{
          inventory: card.icon === icons.group,
          match: card.icon === icons.match,
          success: card.icon === icons.send || card.icon === icons.download,
          waiting: card.icon === icons.wait
        }"
      >
        <div class="stat-label">
          <svg
            width="17"
            height="17"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path :d="card.icon" />
          </svg>
          {{ card.label }}
        </div>
        <strong>{{ card.value }}</strong>
        <span>{{ card.note }}</span>
      </div>
    </div>
    <div class="meters" :aria-busy="!total && task.status === 'running'">
      <template v-if="forward">
        <ProgressMeter
          :task-status="task.status"
          label="转发进度"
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
            :transfer="task.transfer_progress"
            :done="delivery.upload.confirmed"
            :total="delivery.upload.total"
            upload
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
          :transfer="task.transfer_progress"
          :done="confirmed"
          :total="ready && total != null ? Math.max(0, total - delivery.excluded) : undefined"
          upload
        />
        <ProgressMeter
          :task-status="task.status"
          v-if="task.rules?.preview_enabled"
          label="视频预览发布"
          :done="delivery.previews"
          :total="ready ? delivery.videos : undefined"
          upload
        />
      </template>
    </div>
    <div class="foot">
      <span v-if="forward" :class="{ warning: resources?.target_read_only }">{{
        forwardNote
      }}</span>
      <span v-else-if="delivery.excluded"
        >{{ delivery.excluded }} 项按原规则无需单独上传，已从上传进度中扣除。</span
      >
      <span v-if="task.template_update" class="warning" role="status">{{
        task.template_update.message
      }}</span>
      <span v-else-if="task.status === 'completed' && task.monitor === false">
        仅处理历史消息，刷新资源只更新统计。{{
          task.template_id || task.template_name
            ? '在关联模板中开启监听并保存，任务会从上次扫描位置继续。'
            : '要自动处理新消息，请选用监听模板新建任务。'
        }}
      </span>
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
    <TransferProgress :progress="task.transfer_progress" :task-status="task.status" />
  </section>
</template>

<style scoped lang="less">
.board {
  font-variant-numeric: tabular-nums;
  margin-bottom: 16px;
}
.route {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 12px;
  margin-bottom: 12px;
  font-size: 13px;
  color: var(--el-text-color-regular);
}
.peer {
  display: flex;
  gap: 6px;
  align-items: baseline;
  flex-wrap: wrap;
  min-width: 0;
  overflow-wrap: anywhere;
}
.peer small {
  font-size: 12px;
}
.route b {
  font-weight: 500;
  color: var(--el-text-color-primary);
}
.template-name {
  margin-left: auto;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.cards {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 10px;
}
.cards.dual {
  grid-template-columns: repeat(2, minmax(0, 1.4fr)) repeat(3, minmax(0, 1fr));
}
.stat {
  display: grid;
  gap: 7px;
  align-content: start;
  min-width: 0;
  padding: 13px 14px;
  border-radius: 9px;
  border: 1px solid var(--el-border-color-lighter);
  background: var(--el-fill-color-lighter);
  color: var(--el-text-color-regular);
}
.stat-label {
  display: flex;
  gap: 7px;
  align-items: center;
  font-weight: 500;
  font-size: 14px;
}
.stat svg {
  color: var(--el-color-primary);
}
.stat.match svg {
  color: #9381e5;
}
.stat.success svg,
.stat.success strong {
  color: var(--el-color-success-dark-2);
}
.stat.waiting svg {
  color: var(--el-color-warning);
}
.stat strong {
  font-size: 28px;
  font-weight: 600;
  line-height: 1.2;
  color: var(--el-text-color-primary);
  overflow-wrap: anywhere;
}
.stat > span,
.foot {
  color: var(--el-text-color-regular);
  font-size: 12px;
  line-height: 1.5;
}
.meters {
  display: grid;
  gap: 14px;
  margin-top: 18px;
}
.stat > span {
  overflow-wrap: anywhere;
}
.foot,
.refresh,
.refresh button {
  display: flex;
  align-items: center;
  gap: 6px;
}
.foot {
  flex-wrap: wrap;
  margin-top: 8px;
}
.foot > span:not(.refresh) {
  flex: 1 1 340px;
}
.refresh {
  margin-left: auto;
  gap: 12px;
}
.refresh button {
  padding: 4px 0;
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
.warning,
.protection {
  color: var(--el-color-warning-dark-2);
}
.protection {
  padding: 1px 6px;
  background: var(--el-color-warning-light-9);
  border-radius: 4px;
}
.board :deep(.tg-transfer-progress) {
  max-width: none;
  padding: 12px 14px;
  background: var(--el-fill-color-light);
  border-radius: 8px;
}
@media (max-width: 970px) {
  .cards {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 8px;
  }
  .cards.dual {
    grid-template-columns: repeat(6, minmax(0, 1fr));
  }
  .dual .stat {
    grid-column: span 2;
  }
  .dual .inventory {
    grid-column: span 3;
  }
  .stat {
    gap: 4px;
    text-wrap: pretty;
    padding: 10px;
  }
  .stat strong {
    font-size: 23px;
  }
  .route {
    gap: 4px 6px;
    margin-bottom: 10px;
    font-size: 12px;
  }
  .peer {
    width: 100%;
  }
  .template-name {
    margin-left: 0;
  }
}
@media (max-width: 520px) {
  .dual .stat:not(.inventory) {
    padding: 9px 6px;
  }
  .dual .stat:not(.inventory) svg {
    display: none;
  }
  .stat-label {
    font-size: 12px;
  }
  .refresh button {
    min-height: 32px;
  }
}
</style>
