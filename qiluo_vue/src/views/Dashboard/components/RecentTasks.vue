<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ElPagination, ElTag } from 'element-plus'
import type { DashboardTask } from '@/api/dashboard/tg'
import { useI18n } from '@/hooks/web/useI18n'
import { formatSpeed } from '../serverMetrics'
import { historyPage, taskProgress, tasksPerPage } from '../taskHistory'

const props = defineProps<{
  tasks: DashboardTask[]
  accountName: (id: string) => string
  statusLabel: (status: string) => string
  unavailable: boolean
}>()
const { t } = useI18n()
const page = ref(1)
const list = ref<HTMLOListElement>()
const visible = computed(() => historyPage(props.tasks, page.value))
// Polling can remove the last page while the user is reading it.
watch(
  () => visible.value.page,
  (value) => {
    page.value = value
  }
)
function changePage(next: number) {
  if (next === visible.value.page) return
  page.value = next
  // Only scroll after explicit navigation when the list starts above the viewport.
  const card = list.value?.closest('.el-card')
  const top = card?.closest('.el-scrollbar__wrap')?.getBoundingClientRect().top ?? 0
  if (card && card.getBoundingClientRect().top < top) card.scrollIntoView({ block: 'start' })
}
const statusType = (status: string) => {
  if (status === 'error') return 'danger'
  if (status === 'completed' || status === 'monitoring') return 'success'
  if (status === 'running') return 'primary'
  if (status === 'pausing' || status === 'paused') return 'warning'
  return 'info'
}
const rows = computed(() =>
  visible.value.items.map((task) => {
    const progress = taskProgress(task, props.unavailable)
    const { done, skipped, total } = progress
    const path = [task.peer_id, task.destination].filter(Boolean).join(' → ')
    const source = [props.accountName(task.account_id), path].filter(Boolean).join(' · ')
    const title = task.template_name || t('analysis.task') + ' ' + task.task_id
    const date = new Date(task.created_at)
    const created = Number.isNaN(date.getTime()) ? task.created_at : date.toLocaleString()
    const description = [
      t(task.forward ? 'analysis.forwarded' : 'workplace.downloaded') +
        ' ' +
        (done?.toLocaleString() ?? '—')
    ]
    if (skipped) description.push(t('analysis.skipped') + ' ' + skipped.toLocaleString())
    if (total) description.push(t('workplace.matched', { count: total.toLocaleString() }))
    else description.push(t(total === 0 ? 'workplace.noMatches' : 'workplace.awaitingTotal'))
    const downloadStage = !task.forward && task.sendsMessages
    return {
      task,
      title,
      source,
      created,
      downloadStage,
      description: description.join(' · '),
      ...progress
    }
  })
)
</script>

<template>
  <ol
    ref="list"
    class="recent-tasks"
    :start="visible.offset + 1"
    :aria-label="t('workplace.recentTasks')"
  >
    <li
      v-for="{
        task,
        title,
        source,
        created,
        description,
        downloadStage,
        percent,
        transfer,
        queued
      } in rows"
      :key="task.task_id"
      class="task"
      :class="'is-' + task.status"
    >
      <div class="task-line">
        <strong class="truncate task-title" :title="title">{{ title }}</strong>
        <ElTag size="small" :type="statusType(task.status)">{{ statusLabel(task.status) }}</ElTag>
      </div>
      <div class="task-line task-meta">
        <span class="truncate" :title="source">{{ source }}</span>
        <time :datetime="task.created_at">{{ created }}</time>
      </div>
      <div class="task-line task-counts">
        <span>{{ description }}</span>
        <strong v-if="percent != null" class="task-percent">
          <template v-if="downloadStage">{{ t('workplace.downloadStage') }} </template>{{
            percent
          }}%
        </strong>
      </div>
      <div
        class="task-track"
        role="progressbar"
        :aria-label="
          title + ' · ' + t(downloadStage ? 'workplace.downloadStage' : 'analysis.totalProgress')
        "
        :aria-valuenow="percent ?? undefined"
        :aria-valuetext="percent == null ? description : description + ' · ' + percent + '%'"
      >
        <div :style="{ width: (percent ?? 0) + '%' }"></div>
      </div>
      <div v-if="transfer" class="task-line task-transfer">
        <span class="phase">{{ t('analysis.' + transfer.phase) }}</span>
        <span v-if="transfer.files && transfer.files > 1" class="truncate">{{
          t('workplace.activeFiles', { count: transfer.files })
        }}</span>
        <span v-else-if="task.current_file_name" class="truncate" :title="task.current_file_name">{{
          task.current_file_name
        }}</span>
        <span class="speed">
          <template v-if="transfer.percent != null">{{ transfer.percent }}% · </template>
          {{ transfer.speed == null ? '—' : formatSpeed(transfer.speed) }}
        </span>
      </div>
      <div v-else-if="queued" class="task-transfer">{{ t('analysis.queued') }}</div>
    </li>
  </ol>
  <div v-if="tasks.length > tasksPerPage" class="task-pages">
    <span>{{
      t('workplace.taskRange', {
        start: visible.offset + 1,
        end: visible.offset + rows.length,
        total: tasks.length
      })
    }}</span>
    <ElPagination
      :current-page="visible.page"
      @update:current-page="changePage"
      size="small"
      :page-size="tasksPerPage"
      :total="tasks.length"
      :pager-count="5"
      layout="prev, pager, next"
    />
  </div>
</template>

<style scoped lang="less">
.recent-tasks {
  margin: 0;
  padding: 0;
  list-style: none;
  font-size: 13px;
  font-variant-numeric: tabular-nums;
  line-height: 1.5;
  color: var(--el-text-color-regular);
}
.task {
  --progress-color: var(--el-color-primary);
  &.is-paused,
  &.is-pausing {
    --progress-color: var(--el-color-warning);
  }
  &.is-completed,
  &.is-monitoring {
    --progress-color: var(--el-color-success);
  }
  &.is-error {
    --progress-color: var(--el-color-danger);
  }
}
.task:not(:last-child) {
  padding-bottom: 12px;
  margin-bottom: 12px;
  border-bottom: 1px solid var(--el-border-color-lighter);
}
.task-line,
.task-pages {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px 12px;
}
.task-title {
  color: var(--el-text-color-primary);
  font-size: 14px;
  font-weight: 600;
}
.el-tag,
time,
.phase,
.speed,
.task-percent {
  flex: none;
}
.task-meta,
.task-transfer,
.task-pages {
  font-size: 12px;
}
.task-meta {
  margin-top: 4px;
}
.task-counts {
  margin: 7px 0 6px;
}
.task-percent {
  color: var(--el-text-color-primary);
}
.task-track {
  height: 6px;
  overflow: hidden;
  background-color: var(--el-fill-color-darker);
  border-radius: 4px;
  > div {
    height: 100%;
    background-color: var(--progress-color);
    border-radius: inherit;
  }
}
.task-transfer {
  margin-top: 7px;
  gap: 6px;
}
.speed {
  margin-left: auto;
  font-weight: 500;
}
.phase {
  color: var(--el-text-color-primary);
  font-weight: 600;
}
.task-pages {
  flex-wrap: wrap;
  padding-top: 12px;
  margin-top: 16px;
  color: var(--el-text-color-regular);
  border-top: 1px solid var(--el-border-color-light);
}
@media (max-width: 600px) {
  .task-meta {
    flex-wrap: wrap;
  }
  .task-pages {
    justify-content: center;
  }
}
@media (prefers-reduced-motion: no-preference) {
  .task-track > div {
    transition: width 0.3s ease;
  }
}
</style>
