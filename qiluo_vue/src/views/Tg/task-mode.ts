import type { TgTemplateRules } from '@/api/tgdownload'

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

export function rangeLabel(rules: Rules, limit: number) {
  if (rules?.download_mode === 'monitor') return '仅监听新消息'
  let history = `最近 ${limit} 条`
  if (rules?.backfill_mode === 'all') history = '全部历史'
  if (rules?.backfill_mode === 'date') history = `从 ${rules.backfill_date} 起`
  return rules?.download_mode === 'history' ? history : history + '，持续监听'
}
