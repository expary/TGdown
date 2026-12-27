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
import type { DashboardView } from '@/api/tgdownload'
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

export function useTgDashboard(liveTasks = false, view: DashboardView = 'analysis') {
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
    const updatedAt = ref('')
    let sequence = 0
    const load = async (current: number) => {
      const requestId = ++sequence
      try {
        const result = await request()
        if (current === generation && requestId === sequence) {
          data.value = result
          updatedAt.value = new Date().toLocaleTimeString([], { hour12: false })
          failed.value = false
        }
      } catch {
        if (current === generation && requestId === sequence) failed.value = true
      }
    }
    return { data, load, label, failed, updatedAt }
  }

  const personal = source('analysis.telegramAccounts', () => getDashboardAccounts('tg'))
  const bots = source('analysis.botAccounts', () => getDashboardAccounts('bot'))
  let requestedPage = 1
  const tasks = source('analysis.downloadTasks', () => getDashboardTasks(view, requestedPage))
  const taskList = computed(() => tasks.data.value?.list)
  const taskCount = (status: string) => tasks.data.value?.counts[status] ?? 0
  const activeCount = computed(
    () =>
      tasks.data.value &&
      ['running', 'monitoring', 'pausing'].reduce((sum, status) => sum + taskCount(status), 0)
  )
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
    requestedPage = tasks.data.value?.page ?? 1
    const busy = ['running', 'pausing', 'pending'].some((status) => taskCount(status) > 0)
    const monitoring = taskCount('monitoring') > 0
    if (!liveTasks && (tasks.failed.value || (!busy && !monitoring))) return
    let delay = 15000
    if (liveTasks && !tasks.failed.value) {
      if (busy) delay = 2000
      else if (monitoring || taskCount('paused') > 0) delay = 5000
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
  const changePage = (page: number) => {
    requestedPage = page
    return refreshTasks()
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
    tasks: taskList,
    taskTotal: computed(() => tasks.data.value?.total),
    taskPage: computed(() => tasks.data.value?.page ?? 1),
    updatedAt: tasks.updatedAt,
    activeCount,
    changePage,
    templates: templates.data,
    statusLabel,
    refreshTasks,
    tasksUnavailable: tasks.failed,
    loading,
    error,
    refresh
  }
}
