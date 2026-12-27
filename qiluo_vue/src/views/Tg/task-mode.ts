import type { TgDownloadTask, TgTemplateRules } from '@/api/tgdownload'

export type TaskMode = 'download' | 'publish' | 'forward'

type Rules = TgTemplateRules | null | undefined

export const taskModes = [
  { value: 'download', label: '只下载' },
  { value: 'publish', label: '下载后发布' },
  { value: 'forward', label: '原样转发' }
]

// 旧模板使用 none + preview_enabled 表示只向预览目标发送。
export function taskMode(rules: Rules): TaskMode {
  if (rules?.publish_mode === 'forward') return 'forward'
  if (rules?.preview_enabled || (rules?.publish_mode && rules.publish_mode !== 'none')) {
    return 'publish'
  }
  return 'download'
}

export function modeLabel(rules: Rules) {
  const mode = taskMode(rules)
  if (mode === 'forward') return '原样转发'
  if (mode === 'download') return '只下载'
  if (rules?.publish_mode === 'none') return '仅发布视频预览'
  return rules?.preview_enabled ? '下载后发布 · 含预览' : '下载后发布'
}

export function usesHistoryCount(rules: Rules) {
  return rules?.download_mode !== 'monitor' && (rules?.backfill_mode ?? 'count') === 'count'
}

export const defaultDailyLimit = 50

export function dailyLimit(rules: Rules) {
  return taskMode(rules) === 'download' ? 0 : (rules?.daily_forward_limit ?? defaultDailyLimit)
}

export function dailySummary(task: TgDownloadTask) {
  const limit = dailyLimit(task.rules)
  if (!limit) return ''
  const { used = 0, queued = 0, next_group = 0 } = task.daily || {}
  const count = '今日已安排 ' + used + ' / ' + limit + ' 条'
  if (!queued) return count
  const line = count + ' · 排队 ' + queued + ' 条'
  if (next_group > limit)
    return line + ' · 相册有 ' + next_group + ' 条，请调高每日数量或按单条发送'
  if (['pending', 'monitoring'].includes(task.status) && next_group > limit - used) {
    return line + ' · 明日续发'
  }
  return line
}

export function rangeLabel(rules: Rules, limit?: number) {
  if (rules?.download_mode === 'monitor') return '仅监听新消息'
  let history = limit == null ? '历史消息' : `最近 ${limit} 条`
  if (rules?.backfill_mode === 'all') history = '全部历史'
  if (rules?.backfill_mode === 'date') history = `从 ${rules.backfill_date} 起`
  return rules?.download_mode === 'history' ? history : history + '，持续监听'
}

// Keep high-impact differences visible until the new version is acknowledged.
export function confirmationSummary(rules: Rules) {
  const preview = rules?.preview_enabled
    ? '预览目标 ' +
      rules.preview_target_chat_id +
      '（' +
      rules.preview_target_chat_type +
      '）' +
      (rules.upload_mode !== 'bot' && rules.preview_account_id
        ? '，预览账号 ' + rules.preview_account_id
        : '')
    : '不发送预览'
  const sender =
    taskMode(rules) === 'download'
      ? ''
      : rules?.upload_mode === 'bot'
        ? '，机器人发送'
        : '，个人账号发送'
  return (
    modeLabel(rules) +
    (dailyLimit(rules) ? '，每日最多 ' + dailyLimit(rules) + ' 条' : '') +
    sender +
    '，' +
    preview +
    (rules?.cleanup_local_files ? '，发布后清理文件' : '，保留文件')
  )
}
