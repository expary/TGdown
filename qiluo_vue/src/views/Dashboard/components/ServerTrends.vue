<script setup lang="ts">
import { computed, shallowRef } from 'vue'
import { ElButton, ElCard, ElCol, ElRow } from 'element-plus'
import type { EChartsOption } from 'echarts'
import { ServerInfoApi, useSSE } from '@/api/serverinfo'
import { Echart } from '@/components/Echart'
import { useI18n } from '@/hooks/web/useI18n'
import { useAppStore } from '@/store/modules/app'
import {
  createMetrics,
  formatSpeed,
  metricSeries,
  type Interval,
  type Metric
} from '../serverMetrics'

const { t } = useI18n()
const app = useAppStore()
const collect = createMetrics()
const history = shallowRef<Interval[]>([])
const { status, retry } = useSSE(ServerInfoApi.server_update, (raw, first) => {
  const now = Date.now()
  const values = collect(raw, first, now)
  if (!values) return false
  history.value = values.at(-1)?.to === now ? values : []
  return true
})
const ready = computed(() => status.value === 'online' && history.value.length > 0)
const message = computed(() => {
  if (status.value === 'denied') return t('analysis.metricsDenied')
  if (status.value === 'offline') return t('analysis.metricsOffline')
  return t('analysis.sampling')
})
const percent = (n: number) => Number(n.toFixed(1)) + '%'
const clock = (time: number) => new Date(time).toTimeString().slice(0, 8)

function metric(key: Metric, label: string, color: string) {
  return { key, label, color, ...metricSeries(history.value, key) }
}
function panel(title: string, lines: ReturnType<typeof metric>[], cpu = false) {
  const format = cpu ? percent : formatSpeed
  const color = app.getIsDark ? '#a3a6ad' : '#606266'
  const options: EChartsOption = {
    animation: false,
    grid: { top: 10, left: 0, right: 9, bottom: 0, containLabel: true },
    tooltip: {
      trigger: 'axis',
      confine: true,
      renderMode: 'richText',
      axisPointer: { type: 'line', snap: true },
      valueFormatter: (value) => (typeof value === 'number' ? format(value) : '—')
    },
    xAxis: {
      type: 'time',
      min: 'dataMin',
      max: 'dataMax',
      minInterval: 1000,
      splitNumber: 5,
      axisTick: { show: false },
      axisLine: { show: false },
      axisLabel: { color, formatter: clock, hideOverlap: true, margin: 10 },
      axisPointer: { label: { formatter: (point) => clock(Number(point.value)) } }
    },
    yAxis: {
      type: 'value',
      min: 0,
      max: cpu ? 100 : undefined,
      interval: cpu ? 25 : undefined,
      minInterval: 1,
      splitNumber: cpu ? 4 : 3,
      axisLabel: { color, formatter: format, hideOverlap: true },
      splitLine: { lineStyle: { type: 'dashed', color: app.getIsDark ? '#383a3e' : '#e4e7ed' } }
    },
    series: lines.map((line) => ({
      type: 'line',
      name: line.label,
      data: line.points,
      step: 'start',
      connectNulls: false,
      showSymbol: false,
      itemStyle: { color: line.color },
      lineStyle: { width: 2 },
      areaStyle: { opacity: 0.09 }
    }))
  }
  return { title, width: cpu ? 10 : 14, lines, format, options }
}
const panels = computed(() => [
  panel(t('analysis.cpuUsage'), [metric('cpu', t('analysis.current'), '#ab86ff')], true),
  panel(t('analysis.network'), [
    metric('received', t('analysis.receive'), '#409eff'),
    metric('sent', t('analysis.send'), '#13b997')
  ])
])
</script>

<template>
  <ElRow :gutter="20" class="server-trends">
    <ElCol v-for="item in panels" :key="item.title" :lg="item.width" :span="24">
      <ElCard shadow="hover">
        <div class="trend-heading">
          <span>{{ item.title }}</span>
          <span class="trend-meta" :class="{ live: ready }">{{ t('analysis.sampleWindow') }}</span>
        </div>
        <div class="trend-values">
          <div v-for="line in item.lines" :key="line.key" class="trend-value">
            <span class="trend-dot" :style="{ backgroundColor: line.color }"></span>
            <span>{{ line.label }}</span>
            <strong>{{ ready && line.current != null ? item.format(line.current) : '—' }}</strong>
            <span class="trend-peak"
              >{{ t('analysis.peak') }}
              {{ ready && line.peak != null ? item.format(line.peak) : '—' }}</span
            >
          </div>
        </div>
        <Echart
          v-if="ready && item.lines.some((line) => line.peak != null)"
          :options="item.options"
          :height="142"
        />
        <div v-else class="trend-empty" role="status">
          {{ ready ? t('analysis.noNetwork') : message }}
          <ElButton v-if="status === 'offline'" link type="primary" @click="retry">{{
            t('analysis.retry')
          }}</ElButton>
        </div>
      </ElCard>
    </ElCol>
  </ElRow>
</template>

<style scoped>
.server-trends {
  row-gap: 20px;
}
.server-trends :deep(.el-card__body) {
  padding: 16px 20px;
}
.trend-heading,
.trend-values,
.trend-value,
.trend-empty,
.trend-meta {
  display: flex;
  align-items: center;
}
.trend-heading,
.trend-values {
  flex-wrap: wrap;
  justify-content: space-between;
  gap: 8px 16px;
}
.trend-heading {
  min-height: 22px;
}
.trend-meta,
.trend-peak,
.trend-empty {
  font-size: 12px;
  color: var(--el-text-color-regular);
}
.trend-dot,
.live::before {
  display: inline-block;
  width: 8px;
  height: 8px;
  border-radius: 50%;
}
.live::before {
  margin-right: 6px;
  background-color: #13b997;
  content: '';
}
.trend-values {
  margin: 10px 0 6px;
  font-variant-numeric: tabular-nums;
}
.trend-value {
  flex-wrap: wrap;
  gap: 4px 7px;
  font-size: 13px;
}
.trend-value strong {
  font-size: 17px;
  line-height: 24px;
}
.trend-peak {
  margin-left: 5px;
}
.trend-empty {
  justify-content: center;
  height: 142px;
  gap: 10px;
}
</style>
