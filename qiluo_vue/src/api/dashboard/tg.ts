import { GetTgAccountList, type AccountType } from '@/api/tgaccount'
import { accountTitle } from '@/api/tgaccount/names'
import { GetTgTaskSummary, GetTgDownloadTemplates, type DashboardView } from '@/api/tgdownload'

function requireList<T>(list: T[]) {
  if (!Array.isArray(list)) throw new Error('Invalid dashboard list')
  return list
}

// Use the server totals even when the workplace only needs a few account names.
export async function getDashboardAccounts(account_type: AccountType) {
  const { data } = await GetTgAccountList({ account_type, page_num: 1, page_size: 3 })
  if (!Number.isSafeInteger(data.total) || data.total < 0) throw new Error('Invalid account total')
  return {
    total: data.total,
    list: requireList(data.list).map(
      ({ id, name, display_name, status, last_login_at, session_path }) => ({
        id,
        name: accountTitle({ id, name, display_name, account_type, last_login_at }),
        hasLogin: Boolean(last_login_at || session_path),
        account_type,
        status,
        last_login_at
      })
    )
  }
}

export const tasksPerPage = 5

export async function getDashboardTasks(view: DashboardView = 'analysis', requested = 1) {
  const { data } = await GetTgTaskSummary({ view, page: requested })
  const list = requireList(data.list).map((task) => {
    const mode = task.publish_mode ?? task.rules?.publish_mode
    const preview = task.preview_enabled ?? task.rules?.preview_enabled
    const forward = mode === 'forward'
    return {
      task_id: task.task_id,
      account_id: task.account_id,
      account_name: task.account_name,
      peer_id: task.peer_id,
      destination:
        task.destination ??
        (mode === 'none' && preview
          ? task.rules?.preview_target_chat_id
          : mode && mode !== 'none'
            ? task.target_chat_id
            : undefined),
      template_name: task.template_name,
      created_at: task.created_at,
      status: task.status,
      downloaded_count: task.downloaded_count,
      target_count: task.target_count,
      deduplicated_count: task.deduplicated_count,
      current_file_name: forward ? null : task.current_file_name,
      transfer_progress: task.transfer_progress,
      forwarded_count: task.forwarded_count,
      published_count: task.published_count,
      publish_total: task.publish_total,
      preview_count: task.preview_count,
      preview_total: task.preview_total,
      forward,
      sendsMessages: Boolean(preview || (mode && mode !== 'none'))
    }
  })
  if (data.counts != null || data.page != null) {
    const { total, counts, page } = data
    if (
      typeof total !== 'number' ||
      !Number.isSafeInteger(total) ||
      total < list.length ||
      !counts ||
      typeof counts !== 'object' ||
      Array.isArray(counts) ||
      Object.values(counts).some((n) => !Number.isSafeInteger(n) || n < 0) ||
      Object.values(counts).reduce((sum, n) => sum + n, 0) !== total ||
      typeof page !== 'number' ||
      !Number.isSafeInteger(page) ||
      page < 1 ||
      page > Math.max(1, Math.ceil(total / tasksPerPage)) ||
      (view === 'workplace' &&
        list.length !== Math.min(tasksPerPage, total - (page - 1) * tasksPerPage))
    ) {
      throw new Error('Invalid task summary')
    }
    return { list, total, counts, page }
  }
  // Older servers ignore query parameters and return the complete task list.
  const counts: Record<string, number> = Object.create(null)
  for (const task of list) counts[task.status] = (counts[task.status] ?? 0) + 1
  const total = list.length
  if (view === 'analysis') return { list, total, counts, page: 1 }
  const page = Math.max(1, Math.min(requested, Math.ceil(total / tasksPerPage)))
  const start = (page - 1) * tasksPerPage
  const instant = (value: string) =>
    Number.isFinite(Date.parse(value)) ? Date.parse(value) : -Infinity
  list.sort(
    (a, b) =>
      instant(b.created_at) - instant(a.created_at) ||
      String(b.task_id).localeCompare(String(a.task_id), 'en', { numeric: true })
  )
  return { list: list.slice(start, start + tasksPerPage), total, counts, page }
}

export type DashboardTask = Awaited<ReturnType<typeof getDashboardTasks>>['list'][number]

export async function getDashboardTemplates() {
  const { data } = await GetTgDownloadTemplates()
  const templates = requireList(data.list)
  return {
    total: templates.length,
    list: templates.slice(0, 5).map(({ id, name, rules, initial_limit }) => ({
      id,
      name,
      initial_limit,
      download_mode: rules?.download_mode,
      backfill_mode: rules?.backfill_mode,
      backfill_date: rules?.backfill_date
    }))
  }
}
