import { computed, onUnmounted, ref, shallowRef, watch } from 'vue'
import { GetTgDownloadTaskDetail, GetTgTaskResources } from '@/api/tgdownload'
import type {
  TgDownloadRecord,
  TgDownloadTask,
  TgGroupResources,
  TgDownloadTaskDetail
} from '@/api/tgdownload'
import { taskMode } from '../task-mode'

/**
 * 任务摘要独立刷新，明细、相册和回执按同一版本分页读取。
 */
export function useTaskDetail() {
  const detailDialogVisible = ref(false)
  const detailLoading = ref(false)
  const detailTask = ref<TgDownloadTask | null>(null)
  // Detail rows are read-only snapshots, replaced as a whole by each response.
  const detailRecords = shallowRef<TgDownloadRecord[]>([])
  const windowData = shallowRef<TgDownloadTaskDetail>()
  const pageSize = 10
  const recordPage = ref(1)
  const albumPage = ref(1)
  const replyPage = ref(1)
  const repliesOpen = ref(false)
  const recordTotal = computed(() => windowData.value?.total ?? detailRecords.value.length)
  const matchedTotal = computed(
    () => windowData.value?.matched ?? visibleDetailRecords.value.length
  )
  const albumTotal = computed(() => windowData.value?.album_total ?? albumGroups.value.length)
  const albumItems = computed(
    () => windowData.value?.album_items ?? albumGroups.value.reduce((n, g) => n + g.count, 0)
  )
  const replyTotal = computed(() => windowData.value?.reply_total ?? replyRelations.value.length)
  const detailRelationFilter = ref<{ type: 'album' | 'reply'; value: string | number } | null>(null)
  const detailError = ref('')
  const resources = shallowRef<TgGroupResources | null>()
  const resourcesLoading = ref(false)
  let resourceGeneration = 0
  let nextResourceCheck = 0
  let detailGeneration = 0
  let requestPending = false
  let summaryRevision = 0
  let settledDetail = 0
  const detailRevision = () => settledDetail
  let recordsSnapshot: TgDownloadTask | undefined
  let latestSummary: TgDownloadTask | undefined
  let summaryOffline = false

  const detailIsForward = computed(() => taskMode(detailTask.value?.rules) === 'forward')
  const hasReceipt = (row: Partial<TgDownloadRecord>) =>
    Boolean(row.published_message_ids?.some((id) => id > 0))
  // Count source records, not the number of messages created for each one.
  const delivery = computed(() => {
    if (windowData.value?.delivery) return windowData.value.delivery
    const rules = detailTask.value?.rules
    let confirmed = 0
    let excluded = 0
    let videos = 0
    let previews = 0
    let failed = 0
    let uncertain = 0
    const upload = { total: 0, downloaded: 0, confirmed: 0 }
    for (const row of detailRecords.value) {
      if (row.media_type === 'video') {
        videos++
        if (row.preview_published) previews++
      }
      const coverOnly =
        rules?.publish_mode === 'cover_reply' &&
        row.media_type !== 'video' &&
        row.cover_published &&
        !row.cover_image_confirmed &&
        !row.cover_image_reply
      if (coverOnly) excluded++
      else if (hasReceipt(row)) confirmed++
      if (row.forward_via_upload) {
        upload.total++
        if (row.status === 'downloaded' || row.status === 'skipped' || hasReceipt(row)) {
          upload.downloaded++
        }
        if (hasReceipt(row)) upload.confirmed++
      }
      if (row.publish_in_progress && !hasReceipt(row)) uncertain++
      else if (!hasReceipt(row) && (row.status === 'failed' || row.error)) failed++
    }
    return { confirmed, excluded, videos, previews, failed, uncertain, upload }
  })
  // The fallback keeps older servers' full responses usable during upgrades.
  const albumGroups = computed(() => {
    if (windowData.value?.albums)
      return windowData.value.albums.map((a) => ({
        groupId: a.group_id,
        count: a.count,
        totalSize: a.total_size
      }))
    const groups = new Map<string, TgDownloadRecord[]>()
    for (const record of detailRecords.value) {
      if (!record.grouped_id) continue
      const group = groups.get(record.grouped_id) || []
      group.push(record)
      groups.set(record.grouped_id, group)
    }
    return Array.from(groups, ([groupId, records]) => ({
      groupId,
      count: records.length,
      totalSize: records.reduce((total, record) => total + (record.size || 0), 0)
    }))
      .filter((group) => group.count > 1)
      .sort((left, right) => right.count - left.count)
  })
  const recordsByMessageId = computed(() => {
    const records = new Map<number, TgDownloadRecord>()
    for (const record of detailRecords.value) {
      if (!records.has(record.message_id)) records.set(record.message_id, record)
    }
    return records
  })
  const albumSizes = computed(() => new Map(albumGroups.value.map((g) => [g.groupId, g.count])))
  const replyRelations = computed(
    () =>
      windowData.value?.replies?.map((r) => ({
        record: r,
        target: r.target_exists ? { message_id: r.reply_to_message_id } : undefined
      })) ??
      detailRecords.value
        .filter((record) => record.reply_to_message_id != null)
        .map((record) => ({
          record,
          target: recordsByMessageId.value.get(record.reply_to_message_id!)
        }))
  )
  const visibleDetailRecords = computed(() => {
    const filter = detailRelationFilter.value
    if (windowData.value || !filter) return detailRecords.value
    if (filter.type === 'album') {
      return detailRecords.value.filter((record) => record.grouped_id === filter.value)
    }
    const targetMessageId = Number(filter.value)
    return detailRecords.value.filter(
      (record) =>
        record.message_id === targetMessageId || record.reply_to_message_id === targetMessageId
    )
  })

  const pageRecords = computed(() => {
    if (windowData.value) return detailRecords.value
    const start = (recordPage.value - 1) * pageSize
    return visibleDetailRecords.value.slice(start, start + pageSize)
  })
  const pageAlbums = computed(() =>
    windowData.value
      ? albumGroups.value
      : albumGroups.value.slice((albumPage.value - 1) * pageSize, albumPage.value * pageSize)
  )
  const pageReplies = computed(() =>
    windowData.value
      ? replyRelations.value
      : replyRelations.value.slice((replyPage.value - 1) * pageSize, replyPage.value * pageSize)
  )
  watch(matchedTotal, (total) => {
    if (!windowData.value)
      recordPage.value = Math.min(recordPage.value, Math.max(1, Math.ceil(total / pageSize)))
  })

  // Resource lookup can be slow or unavailable. Keep it off the record refresh path.
  const loadResources = async (task: TgDownloadTask, refresh = false) => {
    const generation = ++resourceGeneration
    resourcesLoading.value = true
    nextResourceCheck = Infinity
    try {
      const { data } = await GetTgTaskResources({ task_id: task.task_id, refresh })
      if (generation === resourceGeneration) resources.value = data ?? null
    } catch {
      if (generation === resourceGeneration) resources.value = null
    } finally {
      if (generation === resourceGeneration) {
        resourcesLoading.value = false
        const info = resources.value
        const retry =
          !info || info.source_error || (info.target_error && task.upload_mode !== 'bot')
        nextResourceCheck = Date.now() + (retry ? 15000 : 60000)
      }
    }
  }
  const refreshResources = () => {
    if (detailDialogVisible.value && detailTask.value && !resourcesLoading.value) {
      return loadResources(detailTask.value, true)
    }
  }
  const applySummary = (base: TgDownloadTask, summary: TgDownloadTask) => ({
    ...base,
    ...summary,
    // Download cards carry only mode flags. Keep detail-only configuration.
    rules:
      base.rules && summary.rules
        ? { ...base.rules, ...summary.rules }
        : (summary.rules ?? base.rules),
    template_update: summary.template_update ?? null,
    error: summary.error ?? null,
    current_file_name: summary.current_file_name ?? null,
    transfer_progress:
      !summaryOffline && summary.status === 'running' ? (summary.transfer_progress ?? null) : null
  })
  const loadTaskDetail = async (task: TgDownloadTask) => {
    const generation = ++detailGeneration
    const revision = summaryRevision
    const filter = detailRelationFilter.value
    requestPending = true
    try {
      const { data } = await GetTgDownloadTaskDetail({
        task_id: task.task_id,
        page: recordPage.value,
        album_page: albumPage.value,
        reply_page: replyPage.value,
        grouped_id: filter?.type === 'album' ? String(filter.value) : undefined,
        reply_to_message_id: filter?.type === 'reply' ? Number(filter.value) : undefined
      })
      if (generation !== detailGeneration) return
      if (data.task.task_id !== task.task_id) throw new Error('任务记录与当前任务不匹配')
      const newer = revision !== summaryRevision && latestSummary
      // A slow page response cannot restore an obsolete running state or ETA.
      detailTask.value = applySummary(data.task, newer || data.task)
      recordsSnapshot = data.task
      settledDetail++
      windowData.value = data.page == null ? undefined : data
      if (data.page != null) {
        recordPage.value = data.page
        albumPage.value = data.album_page ?? 1
        replyPage.value = data.reply_page ?? 1
      }
      detailRecords.value = data.records
      detailError.value = ''
      if (
        newer &&
        newer.record_version != null &&
        data.task.record_version !== newer.record_version
      ) {
        detailError.value = '任务已有更新，正在刷新明细'
        void loadTaskDetail(newer)
      }
    } catch (e: any) {
      if (generation === detailGeneration) {
        const reason = e?.response?.data?.message || e?.message || '加载任务记录失败'
        detailError.value = '明细未刷新，' + reason
        if (windowData.value) {
          recordPage.value = windowData.value.page ?? 1
          albumPage.value = windowData.value.album_page ?? 1
          replyPage.value = windowData.value.reply_page ?? 1
        }
      }
    } finally {
      if (generation === detailGeneration) {
        requestPending = false
        detailLoading.value = false
      }
    }
  }
  const retryDetail = () => {
    if (!detailTask.value || !detailDialogVisible.value) return
    detailLoading.value = true
    return loadTaskDetail(detailTask.value)
  }
  const changeDetailPage = (kind: 'record' | 'album' | 'reply', value: number) => {
    const page = { record: recordPage, album: albumPage, reply: replyPage }[kind]
    if (page.value === value) return
    page.value = value
    if (windowData.value) return retryDetail()
  }
  watch(
    detailRelationFilter,
    () => {
      recordPage.value = 1
      if (windowData.value) {
        detailRecords.value = []
        void retryDetail()
      }
    },
    { flush: 'sync' }
  )
  const openTaskDetail = (task: TgDownloadTask) => {
    windowData.value = undefined
    recordsSnapshot = undefined
    latestSummary = task
    detailTask.value = applySummary(task, task)
    detailRecords.value = []
    detailRelationFilter.value = null
    recordPage.value = albumPage.value = replyPage.value = 1
    repliesOpen.value = false
    detailError.value = ''
    detailDialogVisible.value = true
    detailLoading.value = true
    resources.value = undefined
    void loadResources(task)
    return loadTaskDetail(task)
  }
  const staleTaskSummary = () => {
    summaryOffline = true
    summaryRevision++
    if (detailTask.value) {
      detailTask.value = { ...detailTask.value, transfer_progress: null }
      latestSummary = detailTask.value
    }
  }
  const refreshTaskDetail = (tasks: TgDownloadTask[], selected?: string, since = settledDetail) => {
    summaryOffline = false
    const previous = detailTask.value
    if (!detailDialogVisible.value || !previous) return
    const current = tasks.find((item) => item.task_id === previous.task_id)
    if (!current) {
      // A paged list may have been requested before the dialog was opened.
      if (selected === undefined || selected === previous.task_id) detailDialogVisible.value = false
      return
    }
    // A list poll started before a more recent detail read can finish late.
    if (since !== settledDetail && previous.status !== 'running' && current.status === 'running')
      return
    latestSummary = current
    summaryRevision++
    detailTask.value = applySummary(previous, current)
    if (Date.now() >= nextResourceCheck) void loadResources(current)
    if (requestPending) return
    const snapshot = recordsSnapshot
    const changed =
      !snapshot ||
      current.record_version !== snapshot.record_version ||
      (current.record_version == null &&
        (['running', 'pausing'].includes(current.status) ||
          current.status !== snapshot.status ||
          current.target_count !== snapshot.target_count ||
          current.downloaded_count !== snapshot.downloaded_count ||
          current.deduplicated_count !== snapshot.deduplicated_count ||
          current.error !== snapshot.error)) ||
      (current.forwarded_count != null && current.forwarded_count !== delivery.value.confirmed)
    if (detailError.value || changed) void loadTaskDetail(current)
  }

  const publishReceiptLabel = (row: Partial<TgDownloadRecord>) => {
    if (row.status === 'queued') return '—'
    if (row.cover_image_reply) {
      if (hasReceipt(row)) return '原图回复 ' + row.published_message_ids?.join('、')
      return row.publish_in_progress ? '待核对' : '原图待回复'
    }
    if (detailIsForward.value) return row.published_message_ids?.join('、') || '—'
    if (
      detailTask.value?.rules?.publish_mode === 'cover_reply' &&
      row.media_type !== 'video' &&
      !row.cover_image_confirmed &&
      row.cover_published
    ) {
      return row.published_message_ids?.length ? '历史封面，待核对' : '未单独发布'
    }
    if (row.published_message_ids?.length) return row.published_message_ids.join('、')
    if (row.publish_in_progress) return '待核对'
    return row.cover_published ? '仅确认封面或标题' : '未确认'
  }
  // 转发任务在发送前就会将记录置为 downloaded，只有目标消息 ID 才是成功回执。
  const recordStatus = (row: Partial<TgDownloadRecord>) => {
    if (row.status === 'queued') return 'queued'
    if (!detailIsForward.value) return row.status ?? 'pending'
    if (hasReceipt(row)) return row.forward_via_upload ? 'uploaded' : 'forwarded'
    if (row.publish_in_progress) return 'unconfirmed'
    if (row.status === 'failed' || row.error) return 'failed'
    if (row.forward_via_upload) {
      if (row.status === 'downloading') return 'downloading'
      return row.status === 'pending' ? 'pending_download' : 'pending_upload'
    }
    if (row.status === 'skipped') return row.status
    return 'pending_forward'
  }
  const filterByAlbum = (groupId: string) => {
    detailRelationFilter.value = { type: 'album', value: groupId }
  }
  const filterByReply = (messageId: number) => {
    detailRelationFilter.value = { type: 'reply', value: messageId }
  }
  const replyTargetExists = (messageId: number) =>
    windowData.value?.reply_targets?.includes(messageId) ?? recordsByMessageId.value.has(messageId)
  const albumGroupSize = (groupId?: string | null) =>
    groupId ? (windowData.value?.album_sizes?.[groupId] ?? albumSizes.value.get(groupId) ?? 1) : 0

  watch(
    detailDialogVisible,
    (visible) => {
      if (visible) return
      detailGeneration += 1
      resourceGeneration += 1
      resources.value = undefined
      resourcesLoading.value = false
      requestPending = false
      detailError.value = ''
      detailLoading.value = false
      detailTask.value = null
      windowData.value = undefined
      recordsSnapshot = undefined
      latestSummary = undefined
      repliesOpen.value = false
      recordPage.value = albumPage.value = replyPage.value = 1
      detailRelationFilter.value = null
      detailRecords.value = []
      // The destroyed dialog won't read these lazy computed values again. Refresh
      // them on the empty array so they don't keep the previous rows alive.
      void albumSizes.value
      void recordsByMessageId.value
      void replyRelations.value
      void visibleDetailRecords.value
      void pageRecords.value
      void pageAlbums.value
      void pageReplies.value
    },
    { flush: 'sync' }
  )
  onUnmounted(() => {
    resourceGeneration += 1
    detailGeneration += 1
  })

  return {
    detailDialogVisible,
    detailLoading,
    detailError,
    detailTask,
    detailRecords,
    recordTotal,
    matchedTotal,
    albumTotal,
    albumItems,
    replyTotal,
    pageSize,
    recordPage,
    albumPage,
    replyPage,
    repliesOpen,
    pageRecords,
    pageAlbums,
    pageReplies,
    changeDetailPage,
    retryDetail,
    staleTaskSummary,
    detailRelationFilter,
    detailIsForward,
    delivery,
    resources,
    resourcesLoading,
    refreshResources,
    albumGroups,
    replyRelations,
    visibleDetailRecords,
    filterByAlbum,
    filterByReply,
    replyTargetExists,
    albumGroupSize,
    openTaskDetail,
    refreshTaskDetail,
    detailRevision,
    publishReceiptLabel,
    recordStatus
  }
}
