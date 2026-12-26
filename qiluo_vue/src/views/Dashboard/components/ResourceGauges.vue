<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from '@/hooks/web/useI18n'
import { capacityReading, type Interval } from '../serverMetrics'

const props = defineProps<{ sample?: Interval; cpuColor: string }>()
const { t } = useI18n('serverTrends')
const gauges = computed(() => {
  const resources = props.sample?.resources
  const cores = resources?.cores
  const threads = resources?.threads
  const processor = [
    cores && Number.isSafeInteger(cores) && cores > 0 ? t('cores', { n: cores }) : '',
    threads && Number.isSafeInteger(threads) && threads > 0 ? t('threads', { n: threads }) : ''
  ]
    .filter(Boolean)
    .join(' · ')
  const capacity = (key: 'memory' | 'storage', color: string) => {
    const reading = capacityReading(resources?.[key])
    return {
      key,
      color,
      label: t(key),
      percent: reading?.percent,
      text: reading?.text ?? t('noReading'),
      hint: reading
        ? [t('capacity'), reading.text, t('available', { size: reading.available })].join(' · ')
        : t('noReading')
    }
  }
  return [
    {
      key: 'cpu',
      color: props.cpuColor,
      label: 'CPU',
      percent: props.sample?.cpu,
      text: processor || t('noReading'),
      hint: t('cpu')
    },
    capacity('memory', '#18b69a'),
    capacity('storage', '#e8a034')
  ]
})
const display = (value?: number) => (value == null ? '—' : Number(value.toFixed(1)) + '%')
</script>

<template>
  <aside class="gauges" :aria-label="t('resources')">
    <div v-for="item in gauges" :key="item.key" class="resource" :title="item.hint">
      <div
        class="gauge"
        :role="item.percent == null ? 'img' : 'meter'"
        :aria-label="item.label + ' · ' + item.text"
        :aria-valuenow="item.percent == null ? undefined : Number(item.percent.toFixed(1))"
        :aria-valuemin="item.percent == null ? undefined : 0"
        :aria-valuemax="item.percent == null ? undefined : 100"
      >
        <svg viewBox="0 0 72 72" aria-hidden="true">
          <circle cx="36" cy="36" r="32" class="gauge-track" />
          <circle
            v-if="item.percent != null && item.percent > 0"
            cx="36"
            cy="36"
            r="32"
            pathLength="100"
            class="gauge-fill"
            :stroke="item.color"
            :stroke-dashoffset="100 - item.percent"
          />
        </svg>
        <strong>{{ display(item.percent) }}</strong>
      </div>
      <div class="resource-info">
        <b>{{ item.label }}</b>
        <span>{{ item.text }}</span>
      </div>
    </div>
  </aside>
</template>

<style scoped>
.gauges {
  display: grid;
  gap: 16px;
  align-content: space-evenly;
  padding-left: 24px;
  border-left: 1px solid var(--el-border-color-light);
  font-variant-numeric: tabular-nums;
}
.resource {
  display: flex;
  align-items: center;
  gap: 14px;
  color: var(--el-text-color-primary);
}
.gauge {
  position: relative;
  display: grid;
  place-items: center;
  flex: none;
  width: 70px;
  height: 70px;
  font-size: 14px;
}
.gauge svg {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  fill: none;
  stroke-width: 6;
  transform: rotate(-90deg);
}
.gauge-track {
  stroke: var(--el-fill-color-darker);
}
.gauge-fill {
  stroke-linecap: round;
  stroke-dasharray: 100;
}
@media (prefers-reduced-motion: no-preference) {
  .gauge-fill {
    transition: stroke-dashoffset 0.45s ease;
  }
}
.resource-info {
  display: grid;
  gap: 5px;
  line-height: 1.45;
}
.resource-info b {
  font-size: 14px;
  font-weight: 600;
}
.resource-info span {
  font-size: 12px;
  color: var(--text);
  text-wrap: balance;
}
@container (max-width: 900px) {
  .gauges {
    grid-template-columns: repeat(3, minmax(0, 1fr));
    border-left: none;
    border-top: 1px solid var(--el-border-color-light);
    padding: 16px 0 0;
    gap: 8px;
  }
  .resource {
    justify-content: center;
    gap: 10px;
  }
  .gauge {
    width: 64px;
    height: 64px;
    font-size: 13px;
  }
}
@container (max-width: 670px) {
  .resource {
    flex-direction: column;
    justify-content: start;
    gap: 8px;
    text-align: center;
  }
  .resource-info {
    gap: 2px;
  }
  .resource-info b {
    font-size: 13px;
  }
  .resource-info span {
    font-size: 11px;
  }
}
</style>
