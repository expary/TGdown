import { computed, onUnmounted, ref, shallowRef, watch } from 'vue'
import { GetTgDownloadTaskDetail, GetTgTaskResources } from '@/api/tgdownload'
import type { TgDownloadRecord, TgDownloadTask, TgGroupResources } from '@/api/tgdownload'
import { taskMode } from '../task-mode'

/**
 * 详情中的任务摘要、相册和回执取自同一份记录快照。
 */
export function useTaskDetail() {
  const detailDialogVisible = ref(false)
  const detailLoading = ref(false)
  const detailTask = ref<TgDownloadTask | null>(null)
  // Detail rows are read-only snapshots, replaced as a whole by each response.
  const detailRecords = shallowRef<TgDownloadRecord[]>([])
  const detailRelationFilter = ref<{ type: 'album' | 'reply'; value: string | number } | null>(null)
  const detailError = ref('')
  const resources = shallowRef<TgGroupResources | null>()
  const resourcesLoading = ref(false)
  let resourceGeneration = 0
  let nextResourceCheck = 0
  let detailGeneration = 0
  let requestPending = false

  const detailIsForward = computed(() => taskMode(detailTask.value?.rules) === 'forward')
  const hasReceipt = (row: Partial<TgDownloadRecord>) =>
    Boolean(row.published_message_ids?.some((id) => id > 0))
  // Count source records, not the number of messages created for each one.
  const delivery = computed(() => {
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
        !row.cover_image_confirmed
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
  const albumGroups = computed(() => {
    const groups = new Map<string, TgDownloadRecord[]>()
    for (const record of detailRecords.value) {
      if (!record.grouped_id) continue
      const group = groups.get(record.grouped_id) || []
      group.push(record)
      groups.set(record.grouped_id, group)
    }
    return Array.from(groups, ([groupId, records]) => ({
      groupId,
      records,
      totalSize: records.reduce((total, record) => total + (record.size || 0), 0)
    }))
      .filter((group) => group.records.length > 1)
      .sort((left, right) => right.records.length - left.records.length)
  })
  const recordsByMessageId = computed(() => {
    const records = new Map<number, TgDownloadRecord>()
    for (const record of detailRecords.value) {
      if (!records.has(record.message_id)) records.set(record.message_id, record)
    }
    return records
  })
  const albumSizes = computed(
    () => new Map(albumGroups.value.map((g) => [g.groupId, g.records.length]))
  )
  const replyRelations = computed(() =>
    detailRecords.value
      .filter((record) => record.reply_to_message_id != null)
      .map((record) => ({
        record,
        target: recordsByMessageId.value.get(record.reply_to_message_id!)
      }))
  )
  const visibleDetailRecords = computed(() => {
    const filter = detailRelationFilter.value
    if (!filter) return detailRecords.value
    if (filter.type === 'album') {
      return detailRecords.value.filter((record) => record.grouped_id === filter.value)
    }
    const targetMessageId = Number(filter.value)
    return detailRecords.value.filter(
      (record) =>
        record.message_id === targetMessageId || record.reply_to_message_id === targetMessageId
    )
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
  const loadTaskDetail = async (task: TgDownloadTask) => {
    const generation = ++detailGeneration
    requestPending = true
    try {
      const { data } = await GetTgDownloadTaskDetail({ task_id: task.task_id })
      if (generation !== detailGeneration) return
      detailTask.value = data.task
      detailRecords.value = data.records
      detailError.value = ''
    } catch (e: any) {
      if (generation === detailGeneration) {
        detailError.value = e?.response?.data?.message || e?.message || '加载任务记录失败'
      }
    } finally {
      if (generation === detailGeneration) {
        requestPending = false
        detailLoading.value = false
      }
    }
  }
  const openTaskDetail = (task: TgDownloadTask) => {
    detailTask.value = task
    detailRecords.value = []
    detailRelationFilter.value = null
    detailError.value = ''
    detailDialogVisible.value = true
    detailLoading.value = true
    resources.value = undefined
    void loadResources(task)
    return loadTaskDetail(task)
  }
  const refreshTaskDetail = (tasks: TgDownloadTask[]) => {
    const previous = detailTask.value
    if (!detailDialogVisible.value || !previous || requestPending) return
    const current = tasks.find((item) => item.task_id === previous.task_id)
    if (!current) {
      detailDialogVisible.value = false
      return
    }
    if (Date.now() >= nextResourceCheck) void loadResources(current)
    // 发送过程中，回执的变化未必影响任务计数。空闲监听和已结束的任务则避免重复拉取整表。
    if (
      detailError.value ||
      current.record_version !== previous.record_version ||
      (current.record_version == null && ['running', 'pausing'].includes(current.status)) ||
      current.status !== previous.status ||
      current.target_count !== previous.target_count ||
      current.downloaded_count !== previous.downloaded_count ||
      current.deduplicated_count !== previous.deduplicated_count ||
      (current.forwarded_count != null && current.forwarded_count !== delivery.value.confirmed) ||
      current.error !== previous.error
    ) {
      void loadTaskDetail(current)
    }
  }

  const publishReceiptLabel = (row: Partial<TgDownloadRecord>) => {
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
  const replyTargetExists = (messageId: number) => recordsByMessageId.value.has(messageId)
  const albumGroupSize = (groupId?: string | null) =>
    groupId ? albumSizes.value.get(groupId) || 1 : 0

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
      detailRelationFilter.value = null
      detailRecords.value = []
      // The destroyed dialog won't read these lazy computed values again. Refresh
      // them on the empty array so they don't keep the previous rows alive.
      void albumSizes.value
      void recordsByMessageId.value
      void replyRelations.value
      void visibleDetailRecords.value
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
    publishReceiptLabel,
    recordStatus
  }
}
