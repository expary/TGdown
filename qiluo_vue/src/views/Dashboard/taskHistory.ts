import type { DashboardTask } from '@/api/dashboard/tg'

export const tasksPerPage = 5

export function historyPage(tasks: DashboardTask[], requested: number) {
  const last = Math.max(1, Math.ceil(tasks.length / tasksPerPage))
  const page = Math.min(Math.max(1, requested), last)
  const offset = (page - 1) * tasksPerPage
  return { page, offset, items: tasks.slice(offset, offset + tasksPerPage) }
}

function count(value?: number | null) {
  return value != null && Number.isSafeInteger(value) && value >= 0 ? value : undefined
}

// A partial batch must never round up to 100%.
function percentage(done?: number, total?: number) {
  if (done == null || !total) return null
  return Math.min(100, Math.floor((done * 1000) / total) / 10)
}

export function taskProgress(task: DashboardTask, stale: boolean) {
  const done = count(task.forward ? task.forwarded_count : task.downloaded_count)
  const skipped = task.forward ? 0 : (count(task.deduplicated_count) ?? 0)
  const total = count(task.target_count)
  const percent = percentage(done == null ? undefined : done + skipped, total)
  // File bytes describe the current transfer only. A completed upload may still lack a receipt.
  const current = !stale && task.status === 'running' ? task.transfer_progress : undefined
  const moving = current?.phase === 'downloading' || current?.phase === 'uploading'
  const transfer = moving
    ? {
        phase: current.phase,
        percent: percentage(count(current.transferred_bytes), count(current.total_bytes)),
        speed: count(current.bytes_per_second),
        files: count(current.active_files)
      }
    : null
  return { done, skipped, total, percent, transfer, queued: current?.phase === 'queued' }
}
