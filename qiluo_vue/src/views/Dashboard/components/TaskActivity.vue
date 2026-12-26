<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, ref } from 'vue'
import {
  ElButton,
  ElCard,
  ElEmpty,
  ElMessage,
  ElMessageBox,
  ElProgress,
  ElSkeleton,
  ElTag
} from 'element-plus'
import { useRouter } from 'vue-router'
import type { DashboardTask } from '@/api/dashboard/tg'
import { PauseTgDownloadTask, ResumeTgDownloadTask } from '@/api/tgdownload'
import { useI18n } from '@/hooks/web/useI18n'
import { formatSpeed } from '../serverMetrics'

const props = defineProps<{
  tasks?: DashboardTask[]
  loading: boolean
  unavailable: boolean
  statusLabel: (status: string) => string
  refresh: () => Promise<void>
}>()
const router = useRouter()
const { t } = useI18n()
const canManage = computed(() => router.hasRoute('TgDownloadMedia'))
const busy = ref(new Set<string>())
const priority = ['running', 'pausing', 'pending', 'monitoring', 'paused', 'error']
const resumable = (task: DashboardTask) => task.status === 'paused' || task.status === 'error'
const rows = computed(() =>
  (props.tasks || [])
    .filter((task) => priority.includes(task.status))
    .sort((a, b) => priority.indexOf(a.status) - priority.indexOf(b.status))
    .map((task) => {
      const progress = task.status === 'running' ? task.transfer_progress : undefined
      const moving = progress?.phase === 'downloading' || progress?.phase === 'uploading'
      const done = task.forward ? task.forwarded_count : task.downloaded_count
      const skipped = task.forward ? 0 : task.deduplicated_count || 0
      const count = task.target_count || 0
      const knownBytes = moving && progress.total_bytes != null && progress.total_bytes > 0
      const ratio = knownBytes
        ? progress.transferred_bytes / progress.total_bytes!
        : count && done != null
          ? (done + skipped) / count
          : null
      const percent = ratio == null ? null : Math.max(0, Math.min(100, Math.floor(100 * ratio)))
      const speed =
        moving && Number.isFinite(progress.bytes_per_second)
          ? formatSpeed(progress.bytes_per_second)
          : '—'
      const state = moving
        ? t('analysis.' + progress.phase)
        : progress?.phase === 'queued'
          ? t('analysis.queued')
          : props.statusLabel(task.status)
      const title = task.template_name || t('analysis.task') + ' ' + task.task_id
      const description = task.current_file_name || task.peer_id
      return {
        task,
        title,
        description,
        state,
        done,
        count,
        skipped,
        percent,
        speed,
        knownBytes,
        moving
      }
    })
)
const openDownloads = () => router.push({ name: 'TgDownloadMedia' })
let active = true
onActivated(() => {
  active = true
})
onDeactivated(() => {
  active = false
})
onBeforeUnmount(() => {
  active = false
})

async function toggle(task: DashboardTask) {
  const id = task.task_id
  if (
    !active ||
    !canManage.value ||
    props.unavailable ||
    busy.value.has(id) ||
    task.status === 'pausing'
  )
    return
  const resume = resumable(task)
  busy.value.add(id)
  try {
    if (resume && (task.sendsMessages || task.status === 'error')) {
      try {
        await ElMessageBox.confirm(
          t(task.sendsMessages ? 'analysis.deliveryWarning' : 'analysis.retryDownload'),
          t('analysis.confirmResume'),
          {
            type: 'warning',
            confirmButtonText: t('analysis.confirmResume'),
            cancelButtonText: t('common.cancel')
          }
        )
      } catch {
        return
      }
    }
    if (
      !active ||
      props.unavailable ||
      !props.tasks?.some((row) => row.task_id === id && row.status === task.status)
    )
      return
    const action = resume ? ResumeTgDownloadTask : PauseTgDownloadTask
    await action({ task_id: id })
    if (!active) return
    ElMessage.success(t(resume ? 'analysis.resumed' : 'analysis.pauseRequested'))
    await props.refresh()
  } catch {
    if (active) {
      ElMessage.error(t('analysis.actionFailed'))
      await props.refresh()
    }
  } finally {
    busy.value.delete(id)
  }
}
</script>

<template>
  <ElCard shadow="hover" class="task-activity">
    <template #header>
      <div class="task-heading">
        <span
          >{{ t('analysis.taskActivity')
          }}<span v-if="rows.length" class="task-count">{{ rows.length }}</span></span
        >
        <ElButton v-if="canManage" link type="primary" @click="openDownloads">{{
          t('analysis.allTasks')
        }}</ElButton>
      </div>
    </template>
    <ElSkeleton :loading="loading && !tasks" animated>
      <div
        v-if="rows.length"
        class="task-scroll"
        :aria-label="t('analysis.taskActivity')"
        role="region"
        tabindex="0"
      >
        <div v-for="row in rows" :key="row.task.task_id" class="task-row">
          <div class="task-info">
            <div class="task-name">
              <ElTag
                size="small"
                :type="
                  row.task.status === 'error'
                    ? 'danger'
                    : resumable(row.task) || row.task.status === 'pausing'
                      ? 'warning'
                      : row.task.status === 'running'
                        ? 'success'
                        : 'info'
                "
                >{{ row.state }}</ElTag
              >
              <strong :title="row.title + ' · ' + row.task.task_id">{{ row.title }}</strong>
              <span class="task-file" :title="row.description">{{ row.description }}</span>
            </div>
            <div class="task-metrics">
              <span
                >{{ t(row.task.forward ? 'analysis.forwarded' : 'workplace.downloaded') }}
                {{ row.done ?? '—' }} / {{ row.count || '—' }}</span
              >
              <span v-if="row.skipped">{{ t('analysis.skipped') }} {{ row.skipped }}</span>
              <span v-if="row.moving" class="task-speed">{{ row.speed }}</span>
            </div>
            <div v-if="row.percent != null" class="task-progress">
              <ElProgress
                :percentage="row.percent"
                :show-text="false"
                :stroke-width="5"
                :color="
                  resumable(row.task)
                    ? 'var(--el-text-color-placeholder)'
                    : 'var(--el-color-primary)'
                "
              />
              <span
                >{{ t(row.knownBytes ? 'analysis.transfer' : 'analysis.totalProgress') }}
                {{ row.percent }}%</span
              >
            </div>
          </div>
          <ElButton
            v-if="canManage"
            size="small"
            plain
            :type="resumable(row.task) ? 'primary' : 'default'"
            :disabled="unavailable || row.task.status === 'pausing'"
            :loading="busy.has(row.task.task_id)"
            :title="
              row.task.transfer_progress?.phase === 'downloading'
                ? t('analysis.pauseHint')
                : undefined
            "
            @click="toggle(row.task)"
          >
            {{ t(resumable(row.task) ? 'analysis.resume' : 'analysis.pause') }}
          </ElButton>
        </div>
      </div>
      <ElEmpty
        v-else
        class="h-280px"
        :image-size="84"
        :description="tasks ? t('analysis.noActiveTasks') : t('workplace.dataUnavailable')"
      >
        <ElButton v-if="tasks && canManage" type="primary" plain @click="openDownloads">{{
          t('workplace.openDownloads')
        }}</ElButton>
      </ElEmpty>
    </ElSkeleton>
  </ElCard>
</template>

<style scoped>
.task-heading,
.task-row,
.task-name,
.task-metrics,
.task-progress {
  display: flex;
  align-items: center;
  gap: 10px;
}
.task-heading {
  justify-content: space-between;
  min-height: 24px;
}
.task-count {
  margin-left: 8px;
  font-size: 13px;
  color: var(--el-text-color-secondary);
}
.task-scroll {
  height: 280px;
  overflow-y: auto;
  font-variant-numeric: tabular-nums;
}
.task-row {
  gap: 16px;
  min-height: 92px;
  padding: 10px 4px 10px 0;
  box-sizing: border-box;
}
.task-row + .task-row {
  border-top: 1px solid var(--el-border-color-lighter);
}
.task-info,
.task-progress :deep(.el-progress) {
  flex: 1;
  min-width: 0;
}
.task-name {
  font-size: 14px;
}
.task-name strong,
.task-file {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.task-name strong {
  max-width: 52%;
}
.task-file,
.task-progress,
.task-metrics {
  color: var(--el-text-color-regular);
  font-size: 12px;
}
.task-metrics {
  flex-wrap: wrap;
  gap: 4px 14px;
  margin: 7px 0 3px;
}
.task-speed {
  margin-left: auto;
  color: var(--el-color-primary);
  font-weight: 600;
}
@media (max-width: 600px) {
  .task-row {
    gap: 8px;
  }
  .task-name {
    flex-wrap: wrap;
    gap: 4px;
  }
  .task-file {
    width: 100%;
  }
  .task-metrics {
    gap: 4px 7px;
  }
}
</style>
