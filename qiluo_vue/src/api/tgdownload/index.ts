import request from '@/axios'

export enum TgDownloadApi {
  Scan = '/tg/download/scan',
  Download = '/tg/download/download',
  Tasks = '/tg/download/tasks',
  CreateTask = '/tg/download/tasks/create',
  DeleteTask = '/tg/download/tasks/delete',
  PauseTask = '/tg/download/tasks/pause',
  ResumeTask = '/tg/download/tasks/resume',
  TaskResources = '/tg/download/tasks/resources',
  TaskDetail = '/tg/download/tasks/detail',
  Templates = '/tg/download/templates',
  SaveTemplate = '/tg/download/templates/save',
  DeleteTemplate = '/tg/download/templates/delete',
  KeywordLibraries = '/tg/download/keyword-libraries',
  SaveKeywordLibrary = '/tg/download/keyword-libraries/save',
  DeleteKeywordLibrary = '/tg/download/keyword-libraries/delete'
}

/** Telegram offsets use UTF-16 units, as do JavaScript string slices. */
export interface TgCaptionEntity {
  offset: number
  length: number
  type:
    | 'bold'
    | 'italic'
    | 'underline'
    | 'strikethrough'
    | 'spoiler'
    | 'code'
    | 'pre'
    | 'text_link'
    | 'blockquote'
    | 'expandable_blockquote'
  language?: string
  url?: string
}

export interface TgMediaItem {
  message_id: number
  file_name: string
  media_type: string
  size?: number | null
  grouped_id?: string | null
  reply_to_message_id?: number | null
  caption: string
  caption_entities?: TgCaptionEntity[]
  date: string
  downloaded: boolean
}

export interface TgMediaQuery {
  account_id: string
  peer_id: string
  chat_type: string
  limit?: number
  /** desc (newest to oldest) is the server default; asc reverses the recent batch. */
  order?: 'asc' | 'desc'
  /** Compatibility alias for asc when set to true. */
  reverse?: boolean
}

export interface TgFileProgress {
  message_id: number
  primary_upload?: boolean
  phase:
    | 'queued'
    | 'downloading'
    | 'uploading'
    | 'transcoding'
    | 'audio_transcoding'
    | 'remuxing'
    | 'probing'
    | 'cover'
    | 'preview'
    | 'preview_frames'
    | 'converting'
    | 'preparing'
  percent?: number | null
}

export interface TgTransferProgress {
  phase: 'queued' | 'downloading' | 'uploading' | 'processing' | 'idle'
  files?: TgFileProgress[]
  active_files: number
  transferred_bytes: number
  total_bytes?: number | null
  bytes_per_second: number
  eta_seconds?: number | null
}

export interface TgDownloadTask {
  task_id: string
  account_name?: string | null
  account_id: string
  peer_id: string
  chat_type: string
  limit: number
  /** Parallel chunks used to download one file. */
  download_threads: number
  order: 'asc' | 'desc'
  monitor: boolean
  template_id?: string | null
  template_name?: string | null
  template_update?: { message: string; blocked: boolean } | null
  daily?: {
    day: string
    used: number
    queued: number
    next_group: number
    admitted: number
  } | null
  rules?: TgTemplateRules | null
  media_types?: string[]
  caption_keywords?: string[]
  status: string
  error?: string | null
  created_at: string
  target_chat_id?: string | null
  target_chat_type?: string | null
  upload_account_id?: string | null
  upload_mode?: 'account' | 'bot'
  target_count?: number
  downloaded_count?: number
  forwarded_count?: number
  record_version?: string
  deduplicated_count?: number
  current_message_id?: number | null
  current_file_name?: string | null
  transfer_progress?: TgTransferProgress | null
}

export type TgDownloadRecordStatus =
  'queued' | 'pending' | 'downloading' | 'downloaded' | 'skipped' | 'failed' | string

export interface TgDownloadRecord {
  record_id?: number
  forward_via_upload?: boolean
  message_id: number
  source_media?: { photo: string } | { document: string }
  source_tg_video?: boolean
  file_name: string
  media_type: string
  caption?: string
  caption_entities?: TgCaptionEntity[]
  size?: number | null
  grouped_id?: string | null
  reply_to_message_id?: number | null
  date: string
  status: TgDownloadRecordStatus
  error?: string | null
  deduplicated: boolean
  created_at: string
  original_file_name?: string | null
  local_path?: string | null
  checksum?: string | null
  checksum_algorithm?: string | null
  processed_path?: string | null
  publish_status?: string | null
  published_message_ids?: number[]
  published_album_id?: string
  vaultdash_import?: {
    request_id: string
    resource_id: number | null
    share_url: string | null
  } | null
  sent_as_document?: boolean
  publish_root_message_id?: number | null
  publish_in_progress?: boolean
  cover_published?: boolean
  cover_image_confirmed?: boolean
  cover_image_reply?: boolean
  cover_frames_sent?: number
  preview_published?: boolean
  preview_root_message_id?: number | null
  preview_album_id?: string
  preview_reply_to_message_id?: number
  preview_frames_sent?: number
}

export interface TgResourceCounts {
  photos: number
  videos: number
  documents: number
  inexact: boolean
}

export interface TgGroupResources {
  source_title?: string | null
  target_title?: string | null
  source_counts?: TgResourceCounts | null
  /** The destination, or the source for local-only tasks. */
  counts: TgResourceCounts | null
  source_error?: string | null
  target_error?: string | null
  source_protected?: boolean | null
  target_protected?: boolean | null
  target_read_only?: boolean | null
  sender_can_reference_source?: boolean | null
  checked_at?: number
}

export interface TaskDelivery {
  confirmed: number
  excluded: number
  videos: number
  previews: number
  failed: number
  uncertain: number
  upload: { total: number; downloaded: number; confirmed: number }
}

export interface TaskRecordPage {
  page: number
  total: number
  matched: number
  delivery: TaskDelivery
  albums: { group_id: string; count: number; total_size: number }[]
  album_page: number
  album_total: number
  album_items: number
  album_sizes: Record<string, number>
  replies: { message_id: number; reply_to_message_id: number; target_exists: boolean }[]
  reply_page: number
  reply_total: number
  reply_targets: number[]
}

export interface TgDownloadTaskDetail extends Partial<TaskRecordPage> {
  task: TgDownloadTask
  records: TgDownloadRecord[]
}

export interface TgDownloadTaskPayload extends Pick<
  TgMediaQuery,
  'account_id' | 'peer_id' | 'chat_type'
> {
  /** Per-task parallel chunks for each downloaded file, from 1 to 16. */
  download_threads: number
  /** Only sent for a task without a template. */
  monitor?: boolean
  template_id?: string
  template_revision?: string
  upload_account_id?: string
  bot_id?: string
  target_chat_id?: string
  target_chat_type?: string
}

export interface InvalidTemplate {
  id: string
  name: string
  reason: string
}

export interface TgDownloadTemplate {
  revision: string
  unavailable_reason?: string
  id: string
  name: string
  remark?: string | null
  initial_limit: number
  order: 'asc' | 'desc'
  media_types: string[]
  caption_keywords: string[]
  rules?: TgTemplateRules | null
  created_at: string
  updated_at: string
}

export type TgDownloadTemplatePayload = Omit<
  TgDownloadTemplate,
  'id' | 'created_at' | 'updated_at' | 'revision' | 'unavailable_reason'
> & { id?: string }

export interface TgCaptionReplacement {
  from: string
  to: string
}

export interface TgKeywordLibrary {
  id: string
  name: string
  keywords: string[]
  created_at: string
  updated_at: string
}

export interface TgTemplateRules {
  version: 1
  download_mode: 'history' | 'monitor' | 'both'
  backfill_mode?: 'count' | 'all' | 'date'
  daily_forward_limit?: number
  backfill_date?: string | null
  group_mode: 'auto' | 'album' | 'message'
  keyword_scope: 'group' | 'message'
  include_album_siblings: boolean
  exclude_keywords: string[]
  min_size_mb: number
  max_size_mb: number
  filename_mode: 'original' | 'template'
  filename_template: string
  video_mode: 'original' | 'compatible' | 'remux' | 'transcode'
  video_width: number
  video_crf: number
  image_format: 'original' | 'jpg' | 'png' | 'webp'
  image_quality: number
  image_max_width: number
  checksum: 'none' | 'sha256' | 'md5'
  checksum_mode?: 'none' | 'record' | 'sha256' | 'md5'
  checksum_rewrite?: boolean
  cleanup_local_files?: boolean
  keyword_library_id?: string | null
  block_links?: boolean
  caption_mode: 'original' | 'template'
  caption_template: string
  caption_replacements: TgCaptionReplacement[]
  hashtag_mode?: 'preserve' | 'remove' | 'only' | 'normalize'
  upload_mode?: 'account' | 'bot'
  cover_source: 'original' | 'video' | 'auto' | 'none' | 'video_reply'
  cover_layout?: 'landscape' | 'square' | 'portrait' | 'original'
  cover_count: number
  cover_reply_image_limit?: number
  publish_mode: 'none' | 'album' | 'individual' | 'cover_reply' | 'text_reply' | 'forward'
  video_send_mode: 'video' | 'document'
  image_send_mode: 'photo' | 'document'
  bot_api_url: string
  send_interval_secs: number
  vaultdash_enabled?: boolean
  vaultdash_api_id?: string | null
  retry_limit: number
  /** Generate and publish a short preview for every downloaded video. */
  preview_enabled?: boolean
  preview_duration_secs?: number
  preview_frame_count?: number
  preview_account_id?: string | null
  preview_target_chat_id?: string | null
  preview_target_chat_type?: 'group' | 'supergroup' | 'channel' | null
  preview_caption_mode?: 'original' | 'none'
  preview_send_interval_secs?: number
  frame_mode?: 'count' | 'interval'
  frame_interval_secs?: number
}

export const ScanTgMedia = (data: TgMediaQuery) =>
  request.post<IResponse<TgMediaItem[]>>({
    url: TgDownloadApi.Scan,
    data,
    timeout: 120000
  })

export const DownloadTgMedia = (data: TgMediaQuery & { message_id: number; file_name?: string }) =>
  request.post<IResponse<TgMediaItem>>({ url: TgDownloadApi.Download, data, timeout: 120000 })

export type DashboardView = 'analysis' | 'workplace'
type SummaryTask = Pick<
  TgDownloadTask,
  | 'task_id'
  | 'account_id'
  | 'account_name'
  | 'peer_id'
  | 'template_name'
  | 'created_at'
  | 'status'
  | 'target_count'
  | 'downloaded_count'
  | 'deduplicated_count'
  | 'forwarded_count'
  | 'current_file_name'
  | 'transfer_progress'
  | 'rules'
  | 'target_chat_id'
> & {
  publish_mode?: string
  preview_enabled?: boolean
  destination?: string | null
  published_count?: number
  publish_total?: number
  preview_count?: number
  preview_total?: number
}

export const GetTgTaskSummary = (params: { view: DashboardView; page: number }) =>
  request.get<
    IResponse<{
      list: SummaryTask[]
      total?: number
      counts?: Record<string, number>
      page?: number
    }>
  >({
    url: TgDownloadApi.Tasks,
    params,
    timeout: 15000
  })

export const GetTgDownloadTasks = (params?: {
  view: 'download'
  page: number
  keyword?: string
  account_ids?: string
  selected_task_id?: string
}) =>
  request.get<
    IResponse<{ list: TgDownloadTask[]; page?: number; total?: number; selected?: TgDownloadTask }>
  >({ url: TgDownloadApi.Tasks, params, timeout: 15000 })

export const CreateTgDownloadTask = (data: TgDownloadTaskPayload) =>
  request.post<IResponse<TgDownloadTask>>({ url: TgDownloadApi.CreateTask, data, timeout: 30000 })

export const DeleteTgDownloadTask = (params: { task_id: string }) =>
  request.delete<IResponse<unknown>>({ url: TgDownloadApi.DeleteTask, params, timeout: 15000 })

export const PauseTgDownloadTask = (data: { task_id: string }) =>
  request.post<IResponse<TgDownloadTask>>({ url: TgDownloadApi.PauseTask, data, timeout: 15000 })

export const ResumeTgDownloadTask = (data: { task_id: string }) =>
  request.post<IResponse<TgDownloadTask>>({ url: TgDownloadApi.ResumeTask, data, timeout: 15000 })

export const GetTgTaskResources = (params: { task_id: string; refresh?: boolean }) =>
  request.get<IResponse<TgGroupResources | null>>({
    url: TgDownloadApi.TaskResources,
    params,
    timeout: 12000
  })

export const GetTgDownloadTaskDetail = (params: {
  task_id: string
  page?: number
  album_page?: number
  reply_page?: number
  grouped_id?: string
  reply_to_message_id?: number
}) =>
  request.get<IResponse<TgDownloadTaskDetail>>({
    url: TgDownloadApi.TaskDetail,
    params,
    timeout: 15000
  })

export const GetTgDownloadTemplates = () =>
  request.get<IResponse<{ list: TgDownloadTemplate[]; invalid: InvalidTemplate[] }>>({
    url: TgDownloadApi.Templates,
    timeout: 15000
  })

export const SaveTgDownloadTemplate = (data: TgDownloadTemplatePayload) =>
  request.post<IResponse<TgDownloadTemplate>>({
    url: TgDownloadApi.SaveTemplate,
    data,
    timeout: 15000
  })

export const DeleteTgDownloadTemplate = (params: { id: string }) =>
  request.delete<IResponse<unknown>>({
    url: TgDownloadApi.DeleteTemplate,
    params,
    timeout: 15000
  })

export const GetTgKeywordLibraries = () =>
  request.get<IResponse<{ list: TgKeywordLibrary[] }>>({
    url: TgDownloadApi.KeywordLibraries,
    timeout: 15000
  })

export const SaveTgKeywordLibrary = (data: { id?: string; name: string; keywords: string[] }) =>
  request.post<IResponse<TgKeywordLibrary>>({
    url: TgDownloadApi.SaveKeywordLibrary,
    data,
    timeout: 15000
  })

export const DeleteTgKeywordLibrary = (params: { id: string }) =>
  request.delete<IResponse<unknown>>({
    url: TgDownloadApi.DeleteKeywordLibrary,
    params,
    timeout: 15000
  })
