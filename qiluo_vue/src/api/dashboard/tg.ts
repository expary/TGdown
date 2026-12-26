import { GetTgAccountList, type AccountType } from '@/api/tgaccount'
import { GetTgDownloadTasks, GetTgDownloadTemplates } from '@/api/tgdownload'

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
        name: display_name || name,
        hasLogin: Boolean(last_login_at || session_path),
        account_type,
        status,
        last_login_at
      })
    )
  }
}

export async function getDashboardTasks() {
  const { data } = await GetTgDownloadTasks()
  return requireList(data.list).map((task) => {
    const mode = task.rules?.publish_mode
    const forward = mode === 'forward'
    return {
      task_id: task.task_id,
      account_id: task.account_id,
      peer_id: task.peer_id,
      destination:
        mode === 'none' && task.rules?.preview_enabled
          ? task.rules.preview_target_chat_id
          : mode && mode !== 'none'
            ? task.target_chat_id
            : undefined,
      template_name: task.template_name,
      created_at: task.created_at,
      status: task.status,
      downloaded_count: task.downloaded_count,
      target_count: task.target_count,
      deduplicated_count: task.deduplicated_count,
      current_file_name: forward ? null : task.current_file_name,
      transfer_progress: task.transfer_progress,
      forwarded_count: task.forwarded_count,
      forward,
      sendsMessages: Boolean(task.rules?.preview_enabled || (mode && mode !== 'none'))
    }
  })
}

export type DashboardTask = Awaited<ReturnType<typeof getDashboardTasks>>[number]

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
