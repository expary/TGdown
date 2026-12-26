<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import { ElCard } from 'element-plus'
import type { EChartsOption } from 'echarts'
import { ServerInfoApi, useSSE } from '@/api/serverinfo'
import { Echart } from '@/components/Echart'
import { useI18n } from '@/hooks/web/useI18n'
import { useAppStore } from '@/store/modules/app'
import ResourceGauges from './ResourceGauges.vue'
import { formatSpeed, metricSeries, smoothPoints, type Metric } from '../serverMetrics'
import {
  createHistory,
  ranges,
  speedScale,
  trendWindow,
  type TimeRange,
  type TrendHistory
} from '../serverHistory'

const { t } = useI18n('serverTrends')
const app = useAppStore()
const read = createHistory()
const live = shallowRef<TrendHistory>()
const archive = shallowRef<TrendHistory>()
const until = ref<number>()
const range = ref<TimeRange>(5)
const smooth = ref(true)
const visible = ref({ cpu: true, received: true, sent: true, disk_read: true, disk_write: true })
const { status, retry } = useSSE(ServerInfoApi.trends, (raw, first) => {
  const snapshot = read(raw, first)
  if (!snapshot) return false
  live.value = snapshot
  if (snapshot.legacy) {
    archive.value = undefined
    until.value = undefined
    range.value = 5
  }
  return true
})
watch(status, (state) => {
  if (state === 'denied') {
    live.value = undefined
    archive.value = undefined
    until.value = undefined
  }
})
const selected = computed(() => archive.value ?? live.value)
const view = computed(() => selected.value && trendWindow(selected.value, range.value, until.value))
const hasData = computed(() => !!view.value?.data.length)
const canBrowse = computed(() => !!(view.value?.latest && selected.value?.minutes.length))
const active = computed(() => status.value === 'online' && !!view.value?.current)
const currentSample = computed(() =>
  archive.value || active.value ? view.value?.current : undefined
)
const withResources = computed(() => {
  const history = selected.value
  const last = history?.recent.at(-1) ?? history?.minutes.at(-1)
  return !!last && 'disk_read' in last
})
const message = computed(() => {
  if (status.value === 'denied') return t('denied')
  if (status.value === 'offline') return t('offline')
  if (archive.value) return t('empty')
  return t('waiting')
})
const intervalLabel = computed(() => {
  if (selected.value?.legacy) return t('legacy')
  if (!archive.value && !active.value) return message.value
  return view.value?.raw ? t('seconds') : t('averages')
})
function browse() {
  if (archive.value) {
    archive.value = undefined
    until.value = undefined
  } else if (canBrowse.value) {
    archive.value = live.value
    until.value = view.value?.latest
  }
}
function seek(event: Event) {
  const slider = event.target as HTMLInputElement
  until.value = Number(slider.value)
  // Reset the thumb even when two successive inputs select the same bucket.
  if (view.value) slider.value = String(view.value.end)
}
function nudge(direction: number) {
  const current = view.value
  if (!current) return
  const step = current.raw ? 2000 : 60000
  until.value = Math.max(current.minEnd, Math.min(current.latest, current.end + direction * step))
}
function move(direction: number) {
  const current = view.value
  if (!current) return
  until.value = Math.max(
    current.minEnd,
    Math.min(current.latest, current.end + direction * range.value * 60000)
  )
}
function toggle(key: Metric) {
  if (
    visible.value[key] &&
    !lines.value.some((line) => line.key !== key && visible.value[line.key] && line.peak != null)
  )
    return
  visible.value[key] = !visible.value[key]
}
function duration(minutes: number) {
  return minutes < 60 ? t('minutes', { n: minutes }) : t('hours', { n: minutes / 60 })
}
const percent = (n: number) => Number(n.toFixed(1)) + '%'
const clock = (time: number) => new Date(time).toTimeString().slice(0, 8)
const stamp = (time: number) => {
  const date = new Date(time)
  return (
    [date.getMonth() + 1, date.getDate()].map((n) => String(n).padStart(2, '0')).join('/') +
    ' ' +
    clock(time)
  )
}
const period = computed(() => {
  if (!view.value) return ''
  const { start, end } = view.value
  return (
    stamp(start) +
    ' – ' +
    (new Date(start).getDate() === new Date(end).getDate() ? clock(end) : stamp(end))
  )
})

function metric(key: Metric, color: string) {
  const window = view.value
  const { points, peak } = metricSeries(window?.data ?? [], key, window?.start)
  const current = currentSample.value?.[key]
  const format = key === 'cpu' ? percent : formatSpeed
  const path = smooth.value ? smoothPoints(points) : points
  return { key, label: t(key), color, format, points, path, peak, current }
}
const lines = computed(() => {
  const dark = app.getIsDark
  const result = [
    metric('cpu', dark ? '#b392ff' : '#8151de'),
    metric('received', dark ? '#51aaff' : '#1680e0'),
    metric('sent', dark ? '#21c6a0' : '#069579')
  ]
  if (withResources.value) {
    result.push(
      metric('disk_read', dark ? '#ffc365' : '#cf8208'),
      metric('disk_write', dark ? '#ff8297' : '#e04e6b')
    )
  }
  return result
})
// When moving to a period with missing counters keep at least one usable series.
watch(lines, (values) => {
  if (hasData.value && !values.some((line) => visible.value[line.key] && line.peak != null)) {
    visible.value.cpu = true
  }
})
const noNetwork = computed(
  () => hasData.value && lines.value.slice(1, 3).every((line) => line.peak == null)
)
const noDisk = computed(
  () => withResources.value && lines.value.slice(3).every((line) => line.peak == null)
)
const options = computed<EChartsOption>(() => {
  const color = app.getIsDark ? '#aeb4bf' : '#687283'
  const border = app.getIsDark ? '#363a40' : '#e4e7ed'
  const peak = lines.value
    .slice(1)
    .reduce(
      (max, line) =>
        visible.value[line.key]
          ? line.path.reduce((v, [, rate]) => Math.max(v, rate ?? 0), max)
          : max,
      0
    )
  const scale = speedScale(peak)
  const timeline = view.value!
  const minuteTicks = !timeline.raw || timeline.end - timeline.start >= 5 * 60000
  const compactClock = (time: number) => (minuteTicks ? clock(time).slice(0, 5) : clock(time))
  return {
    animation: false,
    grid: { top: 12, left: 0, right: 2, bottom: 2, containLabel: true },
    tooltip: {
      trigger: 'axis',
      confine: true,
      renderMode: 'richText',
      backgroundColor: app.getIsDark ? '#272a30' : '#ffffff',
      borderColor: border,
      textStyle: { color: app.getIsDark ? '#edeff3' : '#353b45', fontSize: 13 },
      axisPointer: { type: 'line', snap: true, lineStyle: { color, type: 'dashed' } }
    },
    xAxis: {
      type: 'time',
      min: timeline.start,
      max: timeline.end,
      minInterval: minuteTicks ? 60000 : 1000,
      splitNumber: 7,
      axisTick: { show: false },
      axisLine: { lineStyle: { color: border } },
      axisLabel: { color, formatter: compactClock, hideOverlap: true, margin: 12, fontSize: 11 },
      axisPointer: { label: { formatter: (point) => stamp(Number(point.value)) } }
    },
    yAxis: [
      {
        type: 'value',
        min: 0,
        max: 100,
        interval: 25,
        position: 'left',
        axisLabel: { color, formatter: percent, fontSize: 11, margin: 12, show: visible.value.cpu },
        splitLine: { lineStyle: { type: 'dashed', color: border } }
      },
      {
        type: 'value',
        min: 0,
        max: scale.max,
        interval: scale.max / 4,
        position: 'right',
        axisLabel: {
          color,
          formatter: scale.format,
          fontSize: 11,
          margin: 12,
          show: lines.value.slice(1).some((line) => visible.value[line.key] && line.peak != null)
        },
        splitLine: { show: false }
      }
    ],
    series: lines.value.map((line) => ({
      id: line.key,
      type: 'line',
      name: line.label,
      yAxisIndex: line.key === 'cpu' ? 0 : 1,
      data: visible.value[line.key] ? line.path : [],
      smooth: smooth.value ? 0.38 : false,
      connectNulls: false,
      showSymbol: false,
      itemStyle: { color: line.color },
      lineStyle: { width: 2, cap: 'round', join: 'round' },
      areaStyle: {
        color: {
          type: 'linear',
          x: 0,
          y: 0,
          x2: 0,
          y2: 1,
          colorStops: [
            { offset: 0, color: line.color + '32' },
            { offset: 1, color: line.color + '03' }
          ]
        }
      },
      tooltip: {
        valueFormatter: (_, index) => {
          const reading = line.points[index]?.[1]
          return reading == null ? '—' : line.format(reading)
        }
      }
    }))
  }
})
</script>

<template>
  <ElCard class="server-trends" shadow="hover">
    <section :aria-label="t('title')">
      <header class="trend-heading">
        <div class="trend-title">
          <h3>{{ t('title') }}</h3>
          <span v-if="active && !archive" class="trend-live">{{ t('live') }}</span>
          <span v-if="hasData" class="trend-meta">{{ intervalLabel }}</span>
          <button
            v-if="hasData"
            type="button"
            class="trend-smooth"
            :aria-pressed="smooth"
            :title="t('smoothHint')"
            @click="smooth = !smooth"
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M2 12c2.5 0 2.5-7 5-7s2.5 14 5 14 2.5-7 5-7h5" />
            </svg>
            {{ t('smooth') }}
          </button>
          <button
            v-if="hasData && status === 'offline' && !archive"
            class="trend-retry"
            @click="retry"
            >{{ t('retry') }}</button
          >
        </div>
        <div class="trend-controls">
          <div class="trend-ranges" role="group" :aria-label="t('window')">
            <button
              v-for="span in ranges"
              :key="span"
              type="button"
              :disabled="!!selected?.legacy && span !== 5"
              :aria-pressed="range === span"
              @click="range = span"
              >{{ duration(span) }}</button
            >
          </div>
          <button
            type="button"
            class="trend-history"
            :aria-pressed="!!archive"
            :disabled="!canBrowse"
            @click="browse"
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M3 4v6h6M3.6 9a9 9 0 1 1 .6 7M12 7v5l3 2" />
            </svg>
            {{ archive ? t('resume') : t('history') }}
          </button>
        </div>
      </header>
      <div v-if="archive && view" class="trend-playback">
        <span>{{ period }}</span>
        <span v-if="view.minEnd >= view.latest" class="trend-meta">{{ t('all') }}</span>
        <div v-else>
          <button
            type="button"
            :aria-label="t('earlier')"
            :disabled="view.end <= view.minEnd"
            @click="move(-1)"
          >
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m15 6-6 6 6 6" /></svg>
          </button>
          <input
            :aria-label="t('browse')"
            :aria-valuetext="period"
            type="range"
            :min="view.minEnd"
            :max="view.latest"
            step="any"
            :value="view.end"
            @input="seek"
            @keydown.left.prevent="nudge(-1)"
            @keydown.right.prevent="nudge(1)"
          />
          <button
            type="button"
            :aria-label="t('later')"
            :disabled="view.end >= view.latest"
            @click="move(1)"
          >
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m9 6 6 6-6 6" /></svg>
          </button>
        </div>
      </div>
      <div v-if="hasData" class="trend-body" :class="{ 'has-resources': withResources }">
        <div class="trend-main">
          <div class="trend-values">
            <button
              v-for="line in lines"
              :key="line.key"
              type="button"
              class="trend-value"
              :data-metric="line.key"
              :aria-pressed="visible[line.key]"
              :disabled="line.peak == null"
              :title="t('toggle', { metric: line.label })"
              :style="{ '--series-color': line.color }"
              @click="toggle(line.key)"
            >
              <span class="metric-name"><i aria-hidden="true"></i>{{ line.label }}</span>
              <span class="metric-current"
                ><small v-if="archive">{{ t('endValue') }}</small>
                <strong>{{ line.current == null ? '—' : line.format(line.current) }}</strong>
              </span>
              <span class="metric-peak"
                >{{ t('peak') }} {{ line.peak == null ? '—' : line.format(line.peak) }}</span
              >
            </button>
          </div>
          <div v-if="noNetwork || noDisk" class="trend-meta trend-missing">
            <span v-if="noNetwork">{{ t('noNetwork') }}</span>
            <span v-if="noDisk">{{ t('noDisk') }}</span>
          </div>
          <Echart :key="lines.length" class="trend-chart" :options="options" :height="178" />
        </div>
        <ResourceGauges v-if="withResources" :sample="currentSample" :cpu-color="lines[0].color" />
      </div>
      <div v-else class="trend-empty" role="status">
        {{ message }}
        <button v-if="status === 'offline'" type="button" class="trend-retry" @click="retry">{{
          t('retry')
        }}</button>
      </div>
    </section>
  </ElCard>
</template>

<style scoped>
.server-trends {
  --text: var(--el-text-color-regular);
  --muted: #687283;
  --accent: var(--el-color-primary);
  font-family: var(--el-font-family);
  container-type: inline-size;
}
:global(.dark .server-trends) {
  --muted: #aeb4bf;
}
.server-trends :deep(.el-card__body) {
  padding: 16px 20px;
}
button {
  border: 0;
  padding: 0;
  font: inherit;
  color: inherit;
  background: none;
  cursor: pointer;
}
button:disabled {
  cursor: default;
  opacity: 0.5;
}
button:focus-visible,
input:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
svg {
  width: 16px;
  height: 16px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.trend-heading,
.trend-title,
.trend-controls,
.trend-ranges,
.trend-history,
.trend-smooth,
.trend-live,
.trend-value,
.metric-name,
.metric-current,
.trend-playback,
.trend-playback div,
.trend-empty {
  display: flex;
  align-items: center;
}
.trend-heading,
.trend-title,
.trend-controls,
.trend-playback {
  flex-wrap: wrap;
  gap: 10px 14px;
}
.trend-heading,
.trend-playback {
  justify-content: space-between;
}
h3 {
  margin: 0;
  font-size: 16px;
  line-height: 24px;
  font-weight: 600;
  color: var(--el-text-color-primary);
}
.trend-title {
  gap: 6px 10px;
}
.trend-live {
  gap: 5px;
  color: #079575;
  font-size: 12px;
}
.trend-smooth {
  gap: 4px;
  color: var(--muted);
  font-size: 12px;
  line-height: 24px;
  padding: 0 7px;
  border-radius: 5px;
  background: var(--el-fill-color-light);
}
.trend-smooth[aria-pressed='true'] {
  color: var(--accent);
  background: var(--el-color-primary-light-9);
}
:global(.dark .server-trends .trend-live) {
  color: #25c59b;
}
.trend-live::before,
.metric-name i {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: currentColor;
  content: '';
}
.trend-meta,
.trend-empty,
.trend-playback,
.metric-peak,
.metric-current small {
  font-size: 12px;
  color: var(--muted);
}
.trend-controls {
  gap: 8px;
  font-size: 12px;
  color: var(--text);
}
.trend-ranges {
  padding: 3px;
  border-radius: 7px;
  background: var(--el-fill-color);
}
.trend-ranges button {
  padding: 0 12px;
  line-height: 26px;
  white-space: nowrap;
  border-radius: 5px;
}
.trend-ranges button[aria-pressed='true'] {
  color: var(--accent);
  background: var(--el-bg-color-overlay);
  box-shadow: 0 1px 4px rgb(0 0 0 / 9%);
  font-weight: 600;
}
.trend-history {
  height: 32px;
  gap: 6px;
  padding: 0 11px;
  border: 1px solid var(--el-border-color);
  border-radius: 6px;
  white-space: nowrap;
}
.trend-history[aria-pressed='true'],
.trend-history:hover:enabled {
  color: var(--accent);
  background: var(--el-color-primary-light-9);
  border-color: var(--el-color-primary-light-5);
}
.trend-ranges button:hover:enabled,
.trend-retry,
.trend-playback button:hover:enabled {
  color: var(--accent);
}
.trend-playback {
  margin-top: 14px;
  gap: 8px 20px;
  color: var(--text);
  font-variant-numeric: tabular-nums;
}
.trend-playback div {
  flex: 1 1 190px;
  gap: 10px;
}
.trend-playback input {
  flex: 1;
  min-width: 0;
  height: 5px;
  accent-color: var(--accent);
  cursor: pointer;
}
.trend-playback button {
  display: grid;
  place-items: center;
  width: 24px;
  height: 24px;
  border: 1px solid var(--el-border-color);
  border-radius: 5px;
}
.trend-body {
  margin-top: 18px;
}
.trend-body.has-resources {
  display: grid;
  grid-template-columns: minmax(0, 1fr) clamp(215px, 23%, 278px);
  gap: 22px;
}
.trend-main {
  min-width: 0;
}
.trend-missing {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 16px;
}
.trend-values {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  margin-bottom: 9px;
  font-variant-numeric: tabular-nums;
}
.has-resources .trend-values {
  grid-template-columns: repeat(5, minmax(0, 1fr));
}
.has-resources .trend-value {
  flex-direction: column;
  gap: 4px;
  padding: 0 5px;
}
.has-resources .metric-current {
  flex-wrap: wrap;
  justify-content: center;
}
.trend-value {
  justify-content: center;
  gap: 4px 12px;
  flex-wrap: wrap;
  min-height: 26px;
  padding: 0 10px;
}
.trend-value + .trend-value {
  border-left: 1px solid var(--el-border-color-lighter);
}
.metric-name {
  gap: 7px;
  color: var(--text);
  font-size: 13px;
}
.metric-name i {
  width: 9px;
  height: 9px;
  background: var(--series-color);
}
.trend-value[aria-pressed='false'] {
  opacity: 0.55;
}
.trend-value[aria-pressed='false'] i {
  background: none;
  box-shadow: inset 0 0 0 1.5px var(--series-color);
}
.trend-value:hover .metric-name {
  color: var(--series-color);
}
.metric-current {
  gap: 6px;
}
.metric-current strong {
  font-size: 19px;
  line-height: 24px;
  font-weight: 600;
  color: var(--el-text-color-primary);
}
.trend-empty {
  min-height: 230px;
  justify-content: center;
  gap: 12px;
}
@container (max-width: 1120px) {
  .has-resources .metric-current strong {
    font-size: 16px;
  }
  .has-resources .metric-peak {
    font-size: 11px;
  }
}
@container (max-width: 900px) {
  .trend-body.has-resources {
    grid-template-columns: minmax(0, 1fr);
    gap: 14px;
  }
}
@container (max-width: 980px) {
  .metric-peak {
    width: 100%;
  }
  .trend-value {
    column-gap: 8px;
  }
  .metric-current strong {
    font-size: 17px;
  }
}
@container (max-width: 850px) {
  .trend-controls {
    width: 100%;
    justify-content: space-between;
  }
  .trend-ranges {
    flex: 1;
  }
  .trend-ranges button {
    padding: 0 4px;
    flex: 1;
  }
  .trend-value {
    flex-direction: column;
    padding: 0 4px;
  }
  .metric-current {
    flex-wrap: wrap;
    justify-content: center;
  }
}
@container (max-width: 720px) {
  .has-resources .metric-current strong {
    font-size: 15px;
  }
  .has-resources .metric-current small {
    display: none;
  }
}
@container (max-width: 555px) {
  .has-resources .trend-values {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    row-gap: 12px;
  }
  .has-resources .trend-value:first-child {
    grid-column: 1 / -1;
    flex-direction: row;
    gap: 4px 10px;
  }
  .has-resources .trend-value:first-child .metric-peak {
    width: auto;
  }
  .has-resources .trend-value:nth-child(even) {
    border-left: none;
  }
}
@container (max-width: 465px) {
  .server-trends :deep(.el-card__body) {
    padding: 14px 10px;
  }
  .trend-ranges {
    width: 100%;
    flex: 1 1 100%;
  }
  .trend-heading {
    position: relative;
  }
  .trend-history {
    position: absolute;
    top: -2px;
    right: 0;
    padding: 0 7px;
    gap: 4px;
    height: 29px;
  }
  .trend-title {
    display: grid;
    grid-template-columns: auto 1fr auto;
    width: 100%;
    min-height: 30px;
  }
  .trend-title .trend-meta {
    grid-row: 2;
    grid-column: 1 / 3;
  }
  .trend-smooth {
    grid-row: 2;
    grid-column: 3;
  }
  .trend-retry {
    grid-row: 3;
    justify-self: start;
  }
  .metric-current strong {
    font-size: 14px;
  }
  .metric-peak {
    font-size: 11px;
  }
  .metric-name {
    font-size: 12px;
    gap: 4px;
  }
  .metric-current small {
    display: none;
  }
}
</style>
