import {
  computed,
  onActivated,
  onBeforeUnmount,
  onDeactivated,
  onMounted,
  ref,
  shallowRef
} from 'vue'
import { getDashboardAccounts, getDashboardTasks, getDashboardTemplates } from '@/api/dashboard/tg'
import { useI18n } from '@/hooks/web/useI18n'

const statusKeys: Record<string, string> = {
  pending: 'analysis.pending',
  running: 'analysis.running',
  monitoring: 'analysis.monitoring',
  pausing: 'analysis.pausing',
  paused: 'analysis.paused',
  completed: 'analysis.completed',
  error: 'analysis.failed'
}

export function isActiveTask({ status }: { status: string }) {
  return ['running', 'monitoring', 'pausing'].includes(status)
}

export function useTgDashboard(liveTasks = false) {
  const { t } = useI18n()
  const statusLabel = (status: string) =>
    Object.hasOwn(statusKeys, status) ? t(statusKeys[status]) : status
  let active = false
  let generation = 0
  let timer: number | undefined
  const loading = ref(false)

  // Keep the last successful response for each source independently.
  function source<T>(label: string, request: () => Promise<T>) {
    const data = shallowRef<T>()
    const failed = ref(false)
    let sequence = 0
    const load = async (current: number) => {
      const requestId = ++sequence
      try {
        const result = await request()
        if (current === generation && requestId === sequence) {
          data.value = result
          failed.value = false
        }
      } catch {
        if (current === generation && requestId === sequence) failed.value = true
      }
    }
    return { data, load, label, failed }
  }

  const personal = source('analysis.telegramAccounts', () => getDashboardAccounts('tg'))
  const bots = source('analysis.botAccounts', () => getDashboardAccounts('bot'))
  const tasks = source('analysis.downloadTasks', getDashboardTasks)
  const templates = source('analysis.downloadTemplates', getDashboardTemplates)
  const sources = [personal, bots, tasks, templates]
  const error = computed(() => {
    const failed = sources.filter((item) => item.failed.value).map((item) => t(item.label))
    return failed.length ? t('analysis.loadFailed', { sources: failed.join(' / ') }) : ''
  })

  // Refresh controls separately from the summary cards, including tasks
  // started in another tab while this analysis page was idle.
  const scheduleTasks = (current: number) => {
    if (current !== generation || document.hidden || !active) return
    window.clearTimeout(timer)
    const list = tasks.data.value || []
    const busy = list.some(({ status }) => ['running', 'pausing', 'pending'].includes(status))
    const monitoring = list.some(({ status }) => status === 'monitoring')
    if (!liveTasks && (tasks.failed.value || (!busy && !monitoring))) return
    let delay = 15000
    if (liveTasks && !tasks.failed.value) {
      if (busy) delay = 2000
      else if (monitoring || list.some(({ status }) => status === 'paused')) delay = 5000
    }
    timer = window.setTimeout(refreshTasks, delay)
  }
  const refreshTasks = async () => {
    if (!active || document.hidden) return
    window.clearTimeout(timer)
    const current = generation
    await tasks.load(current)
    scheduleTasks(current)
  }
  const refresh = async () => {
    if (!active || loading.value) return
    window.clearTimeout(timer)
    const current = ++generation
    loading.value = true
    await Promise.all(sources.map((item) => item.load(current)))
    if (current !== generation) return
    loading.value = false
    scheduleTasks(current)
  }
  const onVisibilityChange = () => {
    if (document.hidden) window.clearTimeout(timer)
    else void refresh()
  }
  const activate = () => {
    if (active) return
    active = true
    document.addEventListener('visibilitychange', onVisibilityChange)
    void refresh()
  }
  const deactivate = () => {
    active = false
    generation++
    window.clearTimeout(timer)
    document.removeEventListener('visibilitychange', onVisibilityChange)
    loading.value = false
  }
  onMounted(activate)
  onActivated(activate)
  onDeactivated(deactivate)
  onBeforeUnmount(deactivate)

  return {
    personal: personal.data,
    bots: bots.data,
    tasks: tasks.data,
    templates: templates.data,
    statusLabel,
    refreshTasks,
    tasksUnavailable: tasks.failed,
    loading,
    error,
    refresh
  }
}
