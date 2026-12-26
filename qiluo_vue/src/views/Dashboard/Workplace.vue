<script setup lang="ts">
import { computed } from 'vue'
import { useRouter } from 'vue-router'
import { ElAvatar, ElButton, ElCard, ElCol, ElEmpty, ElRow, ElSkeleton, ElTag } from 'element-plus'
import { useI18n } from '@/hooks/web/useI18n'
import { useUserStore } from '@/store/modules/user'
import type { getDashboardTemplates } from '@/api/dashboard/tg'
import { useTgDashboard, isActiveTask } from './useTgDashboard'

const { t } = useI18n()
const router = useRouter()
const userStore = useUserStore()
const { personal, bots, tasks, templates, statusLabel, loading, error, refresh } = useTgDashboard()
const accounts = computed(() => [...(personal.value?.list ?? []), ...(bots.value?.list ?? [])])
const stats = computed(() => [
  { label: t('analysis.telegramAccounts'), value: personal.value?.total },
  { label: t('analysis.botAccounts'), value: bots.value?.total },
  {
    label: t('workplace.activeTasks'),
    value: tasks.value?.filter(isActiveTask).length
  }
])
const accountName = (id: string) => accounts.value.find((account) => account.id === id)?.name || id
const taskStatusType = (status: string) => {
  if (status === 'error') return 'danger'
  if (status === 'completed' || status === 'monitoring') return 'success'
  if (status === 'running') return 'primary'
  if (status === 'pausing') return 'warning'
  return 'info'
}
const formatDate = (value: string) => {
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString()
}
const recentTasks = computed(() =>
  tasks.value?.slice(0, 6).map((task) => {
    const title = [accountName(task.account_id), task.peer_id, task.template_name]
      .filter(Boolean)
      .join(' · ')
    const details = [formatDate(task.created_at)]
    if (task.downloaded_count != null) {
      const counts = task.target_count
        ? [task.downloaded_count, task.target_count]
        : [task.downloaded_count]
      details.push(t('workplace.downloaded') + ' ' + counts.join(' / '))
    }
    return { id: task.task_id, title, details: details.join(' · '), status: task.status }
  })
)
type DashboardTemplate = Awaited<ReturnType<typeof getDashboardTemplates>>['list'][number]
const rangeLabel = (item: DashboardTemplate) => {
  if (item.download_mode === 'monitor') return t('workplace.monitorOnly')
  if (item.backfill_mode === 'all') return t('workplace.allHistory')
  if (item.backfill_mode === 'date')
    return t('workplace.since', { date: item.backfill_date || '—' })
  return t('workplace.recentCount', { count: item.initial_limit })
}
const shortcuts = computed(() =>
  [
    {
      name: 'TgAccountSettings',
      label: t('workplace.accountSettings'),
      icon: 'vi-tdesign:setting'
    },
    { name: 'TgDownloadMedia', label: t('workplace.openDownloads'), icon: 'vi-tdesign:download' },
    {
      name: 'TgDownloadTemplates',
      label: t('workplace.manageTemplates'),
      icon: 'vi-tdesign:template'
    }
  ].filter((item) => router.hasRoute(item.name))
)
</script>

<template>
  <div class="workplace">
    <ElCard shadow="never" class="mb-20px">
      <div class="summary">
        <div class="flex items-center gap-16px min-w-0">
          <ElAvatar :src="userStore.getUserAvatar" :size="56" class="avatar shrink-0">
            <Icon icon="vi-tdesign:user" :size="28" />
          </ElAvatar>
          <div class="min-w-0">
            <div class="truncate text-20px font-600">{{
              t('workplace.greeting', { name: userStore.getUserInfo?.username })
            }}</div>
            <div class="mt-6px secondary">{{ t('workplace.telegramOverview') }}</div>
          </div>
        </div>
        <div class="stats">
          <div v-for="stat in stats" :key="stat.label">
            <div class="secondary">{{ stat.label }}</div>
            <strong
              class="block mt-6px text-20px"
              :aria-label="stat.value == null ? t('workplace.dataUnavailable') : undefined"
              >{{ stat.value?.toLocaleString() ?? '—' }}</strong
            >
          </div>
        </div>
      </div>
    </ElCard>
    <div v-if="error" class="mb-16px text-[var(--el-color-danger)]" role="alert">{{ error }}</div>
    <ElRow :gutter="20">
      <ElCol :lg="16" :span="24" class="mb-20px">
        <ElCard shadow="never">
          <template #header>
            <div class="heading">
              <span>{{ t('workplace.recentTasks') }}</span>
              <ElButton link type="primary" :loading="loading" @click="refresh">{{
                error ? t('analysis.retry') : t('analysis.refreshAll')
              }}</ElButton>
            </div>
          </template>
          <ElSkeleton :loading="loading && !tasks" animated>
            <div v-if="recentTasks?.length">
              <div v-for="task in recentTasks" :key="task.id" class="item">
                <div class="min-w-0">
                  <div class="truncate font-600" :title="task.title">{{ task.title }}</div>
                  <div class="secondary mt-5px">{{ task.details }}</div>
                </div>
                <ElTag :type="taskStatusType(task.status)">{{ statusLabel(task.status) }}</ElTag>
              </div>
            </div>
            <ElEmpty
              v-else
              :description="tasks ? t('analysis.noTasks') : t('workplace.dataUnavailable')"
              :image-size="84"
            >
              <ElButton
                v-if="tasks && router.hasRoute('TgDownloadMedia')"
                link
                type="primary"
                @click="router.push({ name: 'TgDownloadMedia' })"
                >{{ t('workplace.openDownloads') }}</ElButton
              >
            </ElEmpty>
          </ElSkeleton>
        </ElCard>
        <ElCard shadow="never" class="mt-20px">
          <template #header>
            <div class="heading">
              <span>{{ t('workplace.accountOverview') }}</span>
              <ElButton
                v-if="router.hasRoute('TgAccountSettings')"
                link
                type="primary"
                @click="router.push({ name: 'TgAccountSettings' })"
                >{{ t('workplace.accountSettings') }}</ElButton
              >
            </div>
          </template>
          <ElSkeleton :loading="loading && !personal && !bots" animated>
            <ElRow v-if="accounts.length" :gutter="20">
              <ElCol v-for="account in accounts" :key="account.id" :lg="12" :span="24">
                <div class="item">
                  <div class="min-w-0">
                    <div class="truncate font-600">{{ account.name }}</div>
                    <div class="secondary mt-5px"
                      >{{
                        account.account_type === 'bot'
                          ? t('analysis.botAccounts')
                          : t('analysis.telegramAccounts')
                      }}<template v-if="account.account_type === 'tg'">
                        ·
                        {{
                          account.last_login_at
                            ? formatDate(account.last_login_at)
                            : t('workplace.noLogin')
                        }}</template
                      ></div
                    >
                  </div>
                  <ElTag v-if="account.status === '0'" type="success">{{
                    t('workplace.enabled')
                  }}</ElTag>
                  <ElTag v-else-if="account.status === '2'" type="warning">{{
                    t('workplace.unverified')
                  }}</ElTag>
                  <ElTag v-else type="info">{{ t('workplace.disabled') }}</ElTag>
                </div>
              </ElCol>
            </ElRow>
            <ElEmpty
              v-else
              :description="
                personal && bots ? t('workplace.noAccounts') : t('workplace.dataUnavailable')
              "
              :image-size="80"
            />
          </ElSkeleton>
        </ElCard>
      </ElCol>
      <ElCol :lg="8" :span="24" class="mb-20px">
        <ElCard v-if="shortcuts.length" shadow="never" class="mb-20px">
          <template #header>{{ t('workplace.shortcutOperation') }}</template>
          <div class="flex flex-col gap-10px">
            <ElButton
              v-for="shortcut in shortcuts"
              :key="shortcut.name"
              class="!ml-0 !justify-start"
              @click="router.push({ name: shortcut.name })"
            >
              <Icon :icon="shortcut.icon" class="mr-8px" />{{ shortcut.label }}
            </ElButton>
          </div>
        </ElCard>
        <ElCard shadow="never">
          <template #header>
            <div class="heading">
              <span>{{ t('analysis.downloadTemplates') }}</span>
              <ElButton
                v-if="router.hasRoute('TgDownloadTemplates')"
                link
                type="primary"
                @click="router.push({ name: 'TgDownloadTemplates' })"
                >{{ t('workplace.manageTemplates') }}</ElButton
              >
            </div>
          </template>
          <ElSkeleton :loading="loading && !templates" animated>
            <div v-if="templates?.list.length">
              <div v-for="item in templates.list" :key="item.id" class="item">
                <span class="truncate" :title="item.name">{{ item.name }}</span>
                <span class="secondary shrink-0">{{ rangeLabel(item) }}</span>
              </div>
            </div>
            <ElEmpty
              v-else
              :description="templates ? t('workplace.noTemplates') : t('workplace.dataUnavailable')"
              :image-size="80"
            />
          </ElSkeleton>
        </ElCard>
      </ElCol>
    </ElRow>
  </div>
</template>

<style scoped lang="less">
.avatar {
  color: var(--el-color-primary);
  background-color: var(--el-color-primary-light-9);
}
.summary,
.item,
.heading {
  display: flex;
  gap: 12px;
  align-items: center;
  justify-content: space-between;
}
.summary {
  flex-wrap: wrap;
  gap: 20px;
}
.secondary {
  font-size: 13px;
  color: var(--el-text-color-regular);
}
.item {
  padding: 9px 0;
  font-size: 14px;
}
.stats {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  text-align: center;
  > div {
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    padding: 0 16px;
    overflow-wrap: anywhere;
  }
  > div + div {
    border-left: 1px solid var(--el-border-color-light);
  }
}
@media (max-width: 991px) {
  .stats {
    width: 100%;
    > div {
      padding: 0 4px;
    }
  }
}
</style>
