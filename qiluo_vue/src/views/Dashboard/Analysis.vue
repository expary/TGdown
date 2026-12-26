<script setup lang="ts">
import { computed } from 'vue'
import { ElButton, ElCard, ElCol, ElEmpty, ElRow, ElSkeleton } from 'element-plus'
import type { EChartsOption } from 'echarts'
import { Echart } from '@/components/Echart'
import { useI18n } from '@/hooks/web/useI18n'
import { useAppStore } from '@/store/modules/app'
import { useTgDashboard } from './useTgDashboard'
import PanelGroup from './components/PanelGroup.vue'
import ServerTrends from './components/ServerTrends.vue'
import TaskActivity from './components/TaskActivity.vue'

const { t } = useI18n()
const app = useAppStore()
const {
  personal,
  bots,
  tasks,
  taskTotal,
  updatedAt,
  templates,
  statusLabel,
  loading,
  error,
  refresh,
  refreshTasks,
  tasksUnavailable
} = useTgDashboard(true)
const chartText = computed(() => (app.getIsDark ? '#cfd3dc' : '#606266'))
const accountTypeData = computed(() => {
  if (!personal.value || !bots.value) return []
  return [
    {
      name: t('analysis.personalAccounts'),
      value: personal.value.total,
      itemStyle: { color: '#409eff' }
    },
    { name: t('analysis.botAccounts'), value: bots.value.total, itemStyle: { color: '#8b5cf6' } }
  ].filter((item) => item.value > 0)
})
const accountTypeOptions = computed<EChartsOption>(() => ({
  tooltip: { trigger: 'item', renderMode: 'richText' },
  legend: { bottom: 0, textStyle: { color: chartText.value } },
  series: [
    {
      name: t('analysis.accountsByType'),
      type: 'pie',
      radius: ['44%', '70%'],
      center: ['50%', '45%'],
      minShowLabelAngle: 15,
      label: { position: 'inside', formatter: '{c}', fontSize: 15, color: '#fff' },
      data: accountTypeData.value
    }
  ]
}))
</script>

<template>
  <div>
    <PanelGroup
      :personal="personal?.total"
      :bots="bots?.total"
      :tasks="taskTotal"
      :templates="templates?.total"
      :loading="loading"
    />
    <div v-if="error" class="mb-16px text-[var(--el-color-danger)]" role="alert">{{ error }}</div>
    <ElRow :gutter="20">
      <ElCol :lg="10" :span="24" class="mb-20px">
        <ElCard shadow="hover">
          <template #header>
            <div class="flex items-center justify-between min-h-24px">
              <span>{{ t('analysis.accountsByType') }}</span>
              <ElButton link type="primary" :loading="loading" @click="refresh">{{
                error ? t('analysis.retry') : t('analysis.refreshAll')
              }}</ElButton>
            </div>
          </template>
          <ElSkeleton :loading="loading && (!personal || !bots)" animated>
            <Echart v-if="accountTypeData.length" :options="accountTypeOptions" :height="280" />
            <ElEmpty
              v-else
              class="h-280px"
              :description="
                personal && bots ? t('analysis.noAccounts') : t('workplace.dataUnavailable')
              "
              :image-size="90"
            />
          </ElSkeleton>
        </ElCard>
      </ElCol>
      <ElCol :lg="14" :span="24" class="mb-20px">
        <TaskActivity
          :tasks="tasks"
          :loading="loading"
          :unavailable="tasksUnavailable"
          :updated-at="updatedAt"
          :status-label="statusLabel"
          :refresh="refreshTasks"
        />
      </ElCol>
    </ElRow>
    <ServerTrends />
  </div>
</template>
