import type { DashboardTask } from '@/api/dashboard/tg'

// Preserve ambiguous wall times from older services instead of interpreting
// them as the browser's timezone.
export function dashboardDate(value: string, unknownZone: string) {
  if (!value) return '—'
  if (!/(?:Z|[+-]\d{2}:\d{2})$/i.test(value)) return value + ' · ' + unknownZone
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString()
}

export function receiptLabels(task: DashboardTask, published: string, previewed: string) {
  const labels: string[] = []
  for (const [label, confirmed, total] of [
    [published, task.published_count, task.publish_total],
    [previewed, task.preview_count, task.preview_total]
  ] as const) {
    if (count(confirmed) != null && count(total) != null)
      labels.push(label + ' ' + confirmed + ' / ' + total)
  }
  return labels
}

function count(value?: number | null) {
  return value != null && Number.isSafeInteger(value) && value >= 0 ? value : undefined
}

// A partial batch must never round up to 100%.
function percentage(done?: number, total?: number) {
  if (done == null || !total || !Number.isSafeInteger(done)) return null
  if (done >= total) return 100
  const tenths = Number.isSafeInteger(done * 1000)
    ? Math.floor((done * 1000) / total)
    : Number((BigInt(done) * BigInt(1000)) / BigInt(total))
  return Math.min(999, tenths) / 10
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
