import type { TgTemplateRules } from '@/api/tgdownload'
import { defaultDailyLimit, taskMode } from '../task-mode'

export const defaultRules = (): TgTemplateRules => ({
  version: 1,
  download_mode: 'both',
  daily_forward_limit: defaultDailyLimit,
  backfill_mode: 'count',
  backfill_date: null,
  group_mode: 'auto',
  keyword_scope: 'group',
  include_album_siblings: true,
  exclude_keywords: [],
  min_size_mb: 0,
  max_size_mb: 0,
  filename_mode: 'original',
  filename_template: '{date}_{index}_{original_filename}',
  video_mode: 'original',
  video_width: 0,
  video_crf: 23,
  image_format: 'original',
  image_quality: 90,
  image_max_width: 0,
  checksum: 'none',
  checksum_mode: 'none',
  checksum_rewrite: false,
  cleanup_local_files: false,
  keyword_library_id: null,
  block_links: false,
  caption_mode: 'original',
  caption_template: '{original_caption}',
  caption_replacements: [],
  hashtag_mode: 'preserve',
  cover_source: 'auto',
  cover_layout: 'landscape',
  cover_count: 4,
  publish_mode: 'none',
  upload_mode: 'account',
  video_send_mode: 'video',
  image_send_mode: 'photo',
  bot_api_url: 'https://api.telegram.org',
  send_interval_secs: 1,
  vaultdash_enabled: false,
  vaultdash_api_id: null,
  retry_limit: 3,
  preview_enabled: false,
  preview_duration_secs: 10,
  preview_frame_count: 9,
  preview_account_id: null,
  preview_target_chat_id: null,
  preview_target_chat_type: 'channel',
  preview_caption_mode: 'original',
  preview_send_interval_secs: 2,
  frame_mode: 'count',
  frame_interval_secs: 60
})

const checksumMode = (value?: TgTemplateRules | null): TgTemplateRules['checksum'] => {
  const mode = value?.checksum_mode || value?.checksum || 'none'
  return mode === 'record' ? value?.checksum || 'none' : mode
}
export const normalizeRules = (value?: TgTemplateRules | null): TgTemplateRules => ({
  ...defaultRules(),
  ...(value || {}),
  daily_forward_limit: value?.daily_forward_limit ?? defaultDailyLimit,
  backfill_mode: value?.backfill_mode || 'count',
  backfill_date: value?.backfill_date || null,
  group_mode: value?.group_mode || 'auto',
  exclude_keywords: [...(value?.exclude_keywords || [])],
  checksum_mode: checksumMode(value),
  checksum_rewrite: false,
  cleanup_local_files:
    Boolean(value?.publish_mode && !['none', 'forward'].includes(value.publish_mode)) &&
    Boolean(value?.cleanup_local_files),
  keyword_library_id: value?.keyword_library_id || null,
  block_links: value?.block_links || false,
  hashtag_mode: value?.hashtag_mode || 'preserve',
  cover_layout: value?.cover_layout || 'landscape',
  upload_mode: value?.publish_mode === 'forward' ? 'account' : value?.upload_mode || 'account',
  preview_enabled: value?.publish_mode !== 'forward' && Boolean(value?.preview_enabled),
  preview_duration_secs: value?.preview_duration_secs ?? 10,
  preview_frame_count: value?.preview_frame_count ?? 9,
  preview_account_id: value?.preview_account_id ?? null,
  preview_target_chat_id: value?.preview_target_chat_id ?? null,
  preview_target_chat_type: value?.preview_target_chat_type ?? 'channel',
  preview_caption_mode: value?.preview_caption_mode ?? 'original',
  preview_send_interval_secs: value?.preview_send_interval_secs ?? 2,
  frame_mode: value?.frame_mode ?? 'count',
  frame_interval_secs: value?.frame_interval_secs ?? 60,
  caption_replacements: value?.caption_replacements?.map((item) => ({ ...item })) || [],
  vaultdash_enabled: Boolean(value?.vaultdash_enabled),
  vaultdash_api_id: value?.vaultdash_api_id || null
})

export const canMixReplies = (rules: TgTemplateRules) =>
  rules.group_mode !== 'message' &&
  (rules.video_send_mode === 'document') === (rules.image_send_mode === 'document')

export const coverSummary = (rules: TgTemplateRules) => {
  const count = rules.cover_count
  switch (rules.cover_source) {
    case 'none':
      return '不使用图片封面'
    case 'original':
      return '仅用原图 · 最多 ' + count + ' 张'
    case 'video':
      return '生成 ' + count + ' 张新封面 · 不发原图'
    case 'video_reply': {
      const photos = rules.cover_reply_image_limit
        ? '前 ' + rules.cover_reply_image_limit + ' 张原图'
        : '全部原图'
      return (
        '生成 ' +
        count +
        ' 张新封面 · ' +
        (canMixReplies(rules) ? '视频与' + photos + '同组回复' : '保留' + photos)
      )
    }
    default:
      return '优先原图 · 最多 ' + count + ' 张 · 无图时从视频取帧'
  }
}

// 表单保留各用途的草稿。保存时只带上当前用途实际使用的设置。
export function rulesForSave(draft: TgTemplateRules): TgTemplateRules {
  const mode = taskMode(draft)
  const defaults = defaultRules()
  const backfillMode = draft.download_mode === 'monitor' ? 'count' : draft.backfill_mode
  const common = {
    download_mode: draft.download_mode,
    daily_forward_limit: mode === 'download' ? undefined : draft.daily_forward_limit,
    backfill_mode: backfillMode,
    backfill_date: backfillMode === 'date' ? draft.backfill_date : null,
    group_mode: draft.group_mode,
    keyword_scope: draft.keyword_scope,
    include_album_siblings: draft.include_album_siblings,
    exclude_keywords: [...draft.exclude_keywords],
    keyword_library_id: draft.keyword_library_id || null,
    min_size_mb: draft.min_size_mb,
    max_size_mb: draft.max_size_mb
  }
  if (mode === 'forward') {
    return {
      ...defaults,
      ...common,
      publish_mode: 'forward',
      send_interval_secs: draft.send_interval_secs
    }
  }
  if (mode === 'download') {
    return {
      ...defaults,
      ...common,
      filename_mode: draft.filename_mode,
      filename_template: draft.filename_template,
      video_mode: draft.video_mode === 'compatible' ? 'original' : draft.video_mode,
      video_width: draft.video_width,
      video_crf: draft.video_crf,
      image_format: draft.image_format,
      image_quality: draft.image_quality,
      image_max_width: draft.image_max_width,
      checksum: checksumMode(draft),
      checksum_mode: checksumMode(draft),
      checksum_rewrite: false,
      retry_limit: draft.retry_limit
    }
  }
  const rules = normalizeRules(draft)
  if (rules.publish_mode !== 'cover_reply' || rules.cover_source !== 'video_reply') {
    delete rules.cover_reply_image_limit
  }
  rules.checksum = checksumMode(draft)
  if (rules.upload_mode !== 'bot') rules.bot_api_url = defaults.bot_api_url
  if (rules.publish_mode !== 'cover_reply' || rules.cover_source === 'none') {
    rules.cover_count ??= defaults.cover_count
  }
  if (rules.publish_mode === 'none') rules.send_interval_secs = defaults.send_interval_secs
  if (rules.publish_mode === 'none' || !rules.vaultdash_enabled) {
    rules.vaultdash_enabled = false
    rules.vaultdash_api_id = null
  }
  if (rules.preview_enabled && rules.frame_mode === 'interval') {
    rules.preview_frame_count ??= defaults.preview_frame_count
  }
  if (!rules.preview_enabled) {
    rules.preview_account_id = null
    rules.preview_target_chat_id = null
    rules.preview_send_interval_secs = defaults.preview_send_interval_secs
  }
  return { ...rules, ...common }
}
