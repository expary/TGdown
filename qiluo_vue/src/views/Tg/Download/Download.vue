<script setup lang="tsx">
import {
  computed,
  onActivated,
  onDeactivated,
  onMounted,
  onUnmounted,
  ref,
  shallowRef,
  watch
} from 'vue'
import { useRouter } from 'vue-router'
import {
  ElAlert,
  ElAvatar,
  ElDialog,
  ElEmpty,
  ElInput,
  ElInputNumber,
  ElMessage,
  ElMessageBox,
  ElOption,
  ElPagination,
  ElSelect,
  ElTable,
  ElTableColumn,
  ElTag
} from 'element-plus'
import { ContentWrap } from '@/components/ContentWrap'
import TaskBoard from './components/TaskBoard.vue'
import FileProgress from './components/FileProgress.vue'
import SourceCaption from './components/SourceCaption.vue'
import ProgressMeter from './components/ProgressMeter.vue'
import TransferProgress from './components/TransferProgress.vue'
import { useTaskDetail } from './useTaskDetail'
import { confirmationSummary, dailySummary, modeLabel, rangeLabel, taskMode } from '../task-mode'
import { BaseButton } from '@/components/Button'
import { GetTgAccountList } from '@/api/tgaccount'
import type { TgAccountType } from '@/api/tgaccount'
import { accountTitle } from '@/api/tgaccount/names'
import { selectableAccount, selectionPages } from '../selection-pages'
import TgIdentitySelect from '../components/TgIdentitySelect.vue'
import { useSourceAvatar } from './useSourceAvatar'
import { GetTgGroups } from '@/api/tglogin'
import type { TgChatItem } from '@/api/tglogin'
import { GetTgBotChatList } from '@/api/tgbotchat'
import type { TgBotChatType } from '@/api/tgbotchat'
import {
  CreateTgDownloadTask,
  DeleteTgDownloadTask,
  GetTgDownloadTasks,
  PauseTgDownloadTask,
  ResumeTgDownloadTask,
  GetTgDownloadTemplates
} from '@/api/tgdownload'
import type { InvalidTemplate, TgDownloadTask, TgDownloadTemplate } from '@/api/tgdownload'

const accounts = ref<TgAccountType[]>([])
const router = useRouter()
const taskSearch = ref('')
const loading = ref(false)
const accountsError = ref('')
const botAccountsError = ref('')
const botAccountsLoading = ref(false)
const invalidTemplates = ref<InvalidTemplate[]>([])
const changedSettings = ref('')
const tasksError = ref('')
const templatesError = ref('')
const taskSetupError = computed(() => accountsError.value || templatesError.value)
const error = computed(() => tasksError.value || taskSetupError.value)
const needsTgAccount = computed(
  () => !loading.value && !accountsError.value && !accounts.value.length
)
const taskDialogVisible = ref(false)
const taskDialogInitializing = ref(false)
const taskAccountId = ref('')
const taskDownloadThreads = ref(4)
const validDownloadThreads = computed(
  () =>
    Number.isInteger(taskDownloadThreads.value) &&
    taskDownloadThreads.value >= 1 &&
    taskDownloadThreads.value <= 16
)
const taskGroups = ref<TgChatItem[]>([])
const taskGroupKey = ref('')
const targetGroupKey = ref('')
const taskGroupsLoading = ref(false)
const uploadAccountId = ref('')
const uploadGroups = ref<TgChatItem[]>([])
const uploadGroupsLoading = ref(false)
const templates = ref<TgDownloadTemplate[]>([])
const selectedTemplateId = ref('')
const creatingTask = ref(false)
const tasksLoading = ref(false)
const tasks = shallowRef<TgDownloadTask[]>([])
const taskPage = ref(1)
const taskPageSize = 20
const serverTotal = ref<number>()
let searchTimer: ReturnType<typeof setTimeout> | undefined
const deletingTask = ref<string | null>(null)
const taskActionId = ref<string | null>(null)
const taskDetail = useTaskDetail()
const {
  detailDialogVisible,
  detailLoading,
  detailError,
  detailTask,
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
  filterByAlbum,
  filterByReply,
  replyTargetExists,
  albumGroupSize,
  openTaskDetail,
  refreshTaskDetail,
  detailRevision,
  publishReceiptLabel,
  recordStatus
} = taskDetail
const pendingGroups = new Map<string, ReturnType<typeof GetTgGroups>>()
let componentActive = true
let accountsGeneration = 0
let botAccountsGeneration = 0
let templatesGeneration = 0
let tasksGeneration = 0
let taskDialogGeneration = 0
let taskGroupsGeneration = 0
let uploadGroupsGeneration = 0
let targetChatsGeneration = 0
let taskPollTimer: number | undefined

const taskSelectedGroup = computed(() => {
  const [peerId, chatType] = taskGroupKey.value.split(':')
  return taskGroups.value.find((item) => item.peer_id === peerId && item.chat_type === chatType)
})
const sourceAvatar = useSourceAvatar(taskDialogVisible, taskAccountId, taskSelectedGroup)
const targetSelectedGroup = computed(() => {
  const [peerId, chatType] = targetGroupKey.value.split(':')
  return uploadGroups.value.find((item) => item.peer_id === peerId && item.chat_type === chatType)
})
const botAccounts = ref<TgAccountType[]>([])
const targetChats = ref<TgBotChatType[]>([])
const selectedBotId = ref('')
const selectedTargetChatId = ref('')
const targetChatsLoading = ref(false)
const selectedTemplate = computed(() =>
  templates.value.find((template) => template.id === selectedTemplateId.value)
)
const templateMissing = computed(() => Boolean(selectedTemplateId.value && !selectedTemplate.value))
const templateRules = computed(() => selectedTemplate.value?.rules)
const selectedMode = computed(() => taskMode(templateRules.value))
const isForwardMode = computed(() => selectedMode.value === 'forward')
const forwardsToSource = computed(
  () =>
    isForwardMode.value &&
    Boolean(taskSelectedGroup.value) &&
    taskSelectedGroup.value?.peer_id === targetSelectedGroup.value?.peer_id
)
const needsTarget = computed(() => (templateRules.value?.publish_mode ?? 'none') !== 'none')
const needsSender = computed(() => selectedMode.value !== 'download')
const usesAccountSender = computed(
  () => isForwardMode.value || templateRules.value?.upload_mode !== 'bot'
)
const previewAccountId = computed(
  () => templateRules.value?.preview_account_id || uploadAccountId.value
)
const fixedPreviewOnly = computed(
  () =>
    usesAccountSender.value &&
    !needsTarget.value &&
    templateRules.value?.preview_enabled &&
    !!templateRules.value.preview_account_id
)
const effectiveAccountId = computed(() =>
  fixedPreviewOnly.value ? previewAccountId.value : uploadAccountId.value
)
const previewAccountMissing = computed(
  () =>
    usesAccountSender.value &&
    templateRules.value?.preview_enabled &&
    !accounts.value.some((account) => account.id === previewAccountId.value)
)
const taskMonitors = computed(() => templateRules.value?.download_mode !== 'history')
const taskModeDescription = computed(() => {
  const range = rangeLabel(templateRules.value)
  const ending = !taskMonitors.value
    ? '处理完成后结束，不监听新消息'
    : templateRules.value?.download_mode === 'monitor'
      ? '仅处理启动后收到的消息'
      : '完成回溯后每 15 秒检查新消息'
  return `${modeLabel(templateRules.value)} · ${range}，${ending}。`
})
const isForwardTask = (task: TgDownloadTask | null) => taskMode(task?.rules) === 'forward'
const isPublishChatType = (type?: string) =>
  type === 'group' || type === 'supergroup' || type === 'channel'
const selectedTargetChat = computed(() =>
  targetChats.value.find(
    (chat) => chat.chat_id === selectedTargetChatId.value && isPublishChatType(chat.chat_type)
  )
)
const monitorConflict = computed(() => {
  const source = taskSelectedGroup.value?.peer_id
  if (!taskMonitors.value || !source) return ''
  const target = usesAccountSender.value
    ? targetSelectedGroup.value?.peer_id
    : selectedTargetChat.value?.chat_id
  if (needsTarget.value && !isForwardMode.value && source === target) {
    return '持续监听不能向来源会话发布媒体或封面，请更换发布目标或使用仅历史模板。'
  }
  if (
    templateRules.value?.preview_enabled &&
    source === templateRules.value.preview_target_chat_id?.trim()
  ) {
    return '持续监听不能向来源会话发送预览视频或预览帧，请在模板中更换预览目标。'
  }
  return ''
})
const canCreateTask = computed(
  () =>
    taskDialogVisible.value &&
    !taskDialogInitializing.value &&
    validDownloadThreads.value &&
    !templateMissing.value &&
    !selectedTemplate.value?.unavailable_reason &&
    (!selectedTemplateId.value || !!selectedTemplate.value?.revision) &&
    !changedSettings.value &&
    !previewAccountMissing.value &&
    !monitorConflict.value &&
    !creatingTask.value &&
    !taskGroupsLoading.value &&
    Boolean(taskSelectedGroup.value) &&
    accounts.value.some((account) => account.id === taskAccountId.value) &&
    (!needsSender.value ||
      (usesAccountSender.value
        ? accounts.value.some((account) => account.id === effectiveAccountId.value)
        : !botAccountsLoading.value &&
          !botAccountsError.value &&
          botAccounts.value.some((account) => account.id === selectedBotId.value))) &&
    (!needsTarget.value ||
      (usesAccountSender.value
        ? !uploadGroupsLoading.value && Boolean(targetSelectedGroup.value)
        : !targetChatsLoading.value && Boolean(selectedTargetChat.value)))
)
const filteredTasks = computed(() => {
  if (serverTotal.value != null) return tasks.value
  const query = taskSearch.value.trim().toLowerCase()
  if (!query) return tasks.value
  return tasks.value.filter((task) => {
    return [
      task.task_id,
      task.account_id,
      task.account_name || accountName(task.account_id),
      task.peer_id,
      task.target_chat_id,
      task.chat_type,
      task.status,
      taskStatusLabels[task.status] || '',
      task.template_name || '',
      modeLabel(task.rules),
      isForwardTask(task) ? '' : task.current_file_name || ''
    ]
      .join(' ')
      .toLowerCase()
      .includes(query)
  })
})
const taskTotal = computed(() => serverTotal.value ?? filteredTasks.value.length)
const pageTasks = computed(() => {
  if (serverTotal.value != null) return tasks.value
  const offset = (taskPage.value - 1) * taskPageSize
  return filteredTasks.value.slice(offset, offset + taskPageSize)
})
const taskStatusLabels: Record<string, string> = {
  pending: '等待中',
  running: '执行中',
  monitoring: '监听中',
  pausing: '暂停中',
  paused: '已暂停',
  completed: '已完成',
  error: '失败'
}
const accountNames = computed(
  () => new Map(accounts.value.map((item) => [item.id, accountTitle(item)]))
)
const accountName = (id: string) => accountNames.value.get(id) || id
const previewNotice = computed(() => {
  const rules = templateRules.value
  if (!rules?.preview_enabled) return ''
  const account = previewAccountId.value
  const bot = botAccounts.value.find((row) => row.id === selectedBotId.value)
  const sender = usesAccountSender.value
    ? '账号 ' + (accountNames.value.get(account) || '') + '（' + account + '）'
    : '机器人 ' + (bot ? accountTitle(bot) : '') + '（' + (bot?.id || '未选择') + '）'
  return (
    '预览短片和截图由' +
    sender +
    '发送至 ' +
    rules.preview_target_chat_id +
    '（' +
    rules.preview_target_chat_type +
    '）' +
    (previewAccountMissing.value ? '。该账号不可用，请登录或更换模板。' : '。')
  )
})
const groupInitial = (group?: TgChatItem) => Array.from(group?.title || '?')[0]
const goToTemplates = () => router.push({ name: 'TgDownloadTemplates' })
const handleBotSetup = () => {
  taskDialogVisible.value = false
  return router.push({ name: 'TgAccountSettings', query: { tab: 'bot' } })
}
const handleAccountSetup = () => {
  taskDialogVisible.value = false
  return router.push({ name: 'TgAccountSettings', query: { tab: 'account' } })
}

const accountOptions = (account_type: 'tg' | 'bot', current: () => boolean) =>
  selectionPages<TgAccountType>(
    (page_num) => GetTgAccountList({ page_num, page_size: 100, account_type, status: '0' }),
    (account) => account.id,
    current
  ).then((rows) => rows?.filter((row) => selectableAccount(row, account_type)))
const loadBotAccounts = async () => {
  const generation = ++botAccountsGeneration
  const current = () => componentActive && generation === botAccountsGeneration
  botAccountsLoading.value = true
  try {
    const rows = await accountOptions('bot', current)
    if (!current() || !rows) return
    botAccounts.value = rows
    botAccountsError.value = ''
    if (taskDialogVisible.value && !rows.some((row) => row.id === selectedBotId.value)) {
      selectedBotId.value = rows[0]?.id || ''
      if (needsTarget.value && !usesAccountSender.value) await loadTargetChats()
    }
  } catch (e: any) {
    if (!current()) return
    botAccountsError.value = e?.response?.data?.message || e?.message || '加载机器人失败'
    botAccounts.value = []
    selectedBotId.value = ''
    resetBotTargets()
  } finally {
    if (current()) botAccountsLoading.value = false
  }
}
const loadAccounts = async () => {
  const generation = ++accountsGeneration
  const current = () => componentActive && generation === accountsGeneration
  loading.value = true
  // A slow or unavailable bot service must not delay personal-account tasks.
  void loadBotAccounts()
  try {
    const rows = await accountOptions('tg', current)
    if (!current() || !rows) return false
    accounts.value = rows
    accountsError.value = ''
    return true
  } catch (e: any) {
    if (componentActive && generation === accountsGeneration) {
      accountsError.value = e?.response?.data?.message || e?.message || '加载 TG 账号失败'
    }
    return false
  } finally {
    if (componentActive && generation === accountsGeneration) loading.value = false
  }
}
const changeTaskPage = (page: number) => {
  if (taskPage.value === page) return
  taskPage.value = page
  if (serverTotal.value != null) return loadTasks()
}
watch(taskSearch, () => {
  taskPage.value = 1
  tasksGeneration++
  clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    if (componentActive) void loadTasks()
  }, 220)
})
const loadTasks = async () => {
  const generation = ++tasksGeneration
  tasksLoading.value = true
  try {
    clearTimeout(searchTimer)
    const selected = detailTask.value?.task_id
    const since = detailRevision()
    const keyword = taskSearch.value.trim().toLowerCase()
    const accountIds = keyword
      ? accounts.value
          .filter(
            (a) =>
              accountTitle(a).toLowerCase().includes(keyword) ||
              a.local_name?.toLowerCase().includes(keyword)
          )
          .map((a) => a.id)
          .join(',')
      : ''
    const { data } = await GetTgDownloadTasks({
      view: 'download',
      page: taskPage.value,
      keyword: keyword || undefined,
      account_ids: accountIds || undefined,
      selected_task_id: selected
    })
    if (!componentActive || generation !== tasksGeneration) return
    tasks.value = data?.list || []
    serverTotal.value = data?.page == null ? undefined : data.total
    taskPage.value =
      data?.page ?? Math.min(taskPage.value, Math.max(1, Math.ceil(taskTotal.value / taskPageSize)))
    refreshTaskDetail(
      data?.selected ? [...tasks.value, data.selected] : tasks.value,
      data?.page == null ? undefined : (selected ?? ''),
      since
    )
    tasksError.value = ''
  } catch (e: any) {
    if (componentActive && generation === tasksGeneration) {
      tasks.value = tasks.value.map((task) => ({ ...task, transfer_progress: null }))
      staleTaskSummary()
      tasksError.value =
        '任务状态未刷新，' + (e?.response?.data?.message || e?.message || '加载任务失败')
    }
  } finally {
    if (componentActive && generation === tasksGeneration) tasksLoading.value = false
  }
}
const loadTemplates = async () => {
  const generation = ++templatesGeneration
  try {
    const res = await GetTgDownloadTemplates()
    if (!componentActive || generation !== templatesGeneration) return false
    templates.value = res.data?.list || []
    invalidTemplates.value = res.data?.invalid || []
    templatesError.value = ''
    return true
  } catch (e: any) {
    if (componentActive && generation === templatesGeneration) {
      templatesError.value = e?.response?.data?.message || e?.message || '加载任务模板失败'
    }
    return false
  }
}
// 来源与发送账号可能相同。只共享本次弹窗内尚未完成的请求，失败后可重试。
const sharePending = <T,>(
  pending: Map<string, Promise<T>>,
  key: string,
  load: () => Promise<T>
) => {
  const existing = pending.get(key)
  if (existing) return existing
  const request = load().finally(() => {
    if (pending.get(key) === request) pending.delete(key)
  })
  pending.set(key, request)
  return request
}
const getGroups = (id: string) => sharePending(pendingGroups, id, () => GetTgGroups({ id }))
const loadTaskGroups = async () => {
  const accountId = taskAccountId.value
  const generation = ++taskGroupsGeneration
  const isCurrent = () =>
    componentActive &&
    taskDialogVisible.value &&
    generation === taskGroupsGeneration &&
    accountId === taskAccountId.value
  taskGroupsLoading.value = true
  taskGroups.value = []
  taskGroupKey.value = ''
  if (!accountId) {
    taskGroupsLoading.value = false
    return
  }
  try {
    const res = await getGroups(accountId)
    if (!isCurrent()) return
    taskGroups.value = res.data || []
    const first = taskGroups.value[0]
    if (first) taskGroupKey.value = first.peer_id + ':' + first.chat_type
  } catch (e: any) {
    if (isCurrent()) {
      ElMessage.error(e?.response?.data?.message || e?.message || '加载任务群组失败')
    }
  } finally {
    if (isCurrent()) taskGroupsLoading.value = false
  }
}
const loadUploadGroups = async () => {
  const accountId = uploadAccountId.value || taskAccountId.value
  const generation = ++uploadGroupsGeneration
  const isCurrent = () =>
    componentActive &&
    taskDialogVisible.value &&
    generation === uploadGroupsGeneration &&
    accountId === (uploadAccountId.value || taskAccountId.value)
  uploadGroupsLoading.value = true
  uploadGroups.value = []
  targetGroupKey.value = ''
  if (!accountId) {
    uploadGroupsLoading.value = false
    return
  }
  try {
    const res = await getGroups(accountId)
    if (!isCurrent()) return
    uploadGroups.value = res.data || []
    const first = uploadGroups.value[0]
    if (first && !isForwardMode.value) targetGroupKey.value = first.peer_id + ':' + first.chat_type
  } catch (e: any) {
    if (isCurrent()) {
      ElMessage.error(e?.response?.data?.message || e?.message || '加载目标群组失败')
    }
  } finally {
    if (isCurrent()) uploadGroupsLoading.value = false
  }
}
let loadedBotId = ''
const resetBotTargets = () => {
  targetChatsGeneration++
  loadedBotId = ''
  selectedTargetChatId.value = ''
  targetChats.value = []
  targetChatsLoading.value = false
}
const loadTargetChats = async () => {
  const botId = selectedBotId.value
  if (botId !== loadedBotId) resetBotTargets()
  const generation = ++targetChatsGeneration
  const isCurrent = () =>
    componentActive &&
    taskDialogVisible.value &&
    generation === targetChatsGeneration &&
    botId === selectedBotId.value
  if (!botId) return
  targetChatsLoading.value = true
  try {
    const rows = await selectionPages<TgBotChatType>(
      (page_num) => GetTgBotChatList({ bot_id: botId, page_num, page_size: 200 }),
      (chat) => chat.chat_id + ':' + chat.chat_type,
      isCurrent
    )
    if (!isCurrent() || !rows) return
    const selected = selectedTargetChat.value
    loadedBotId = botId
    targetChats.value = rows.filter(
      (chat) =>
        (!chat.bot_id || chat.bot_id === botId) &&
        chat.membership !== 'left' &&
        isPublishChatType(chat.chat_type)
    )
    if (
      !selected ||
      !targetChats.value.some(
        (chat) => chat.chat_id === selected.chat_id && chat.chat_type === selected.chat_type
      )
    )
      selectedTargetChatId.value = ''
  } catch (e: any) {
    if (isCurrent()) {
      resetBotTargets()
      ElMessage.error(e?.response?.data?.message || e?.message || '加载机器人目标群组失败')
    }
  } finally {
    if (isCurrent()) targetChatsLoading.value = false
  }
}
const openTaskDialog = async (preferredTemplateId?: string, listsReady = false) => {
  const generation = ++taskDialogGeneration
  pendingGroups.clear()
  changedSettings.value = ''
  resetBotTargets()
  const isCurrent = () =>
    componentActive && taskDialogVisible.value && generation === taskDialogGeneration
  taskGroupsGeneration += 1
  uploadGroupsGeneration += 1
  taskDialogInitializing.value = true
  taskDownloadThreads.value = 4
  taskAccountId.value = ''
  taskGroups.value = []
  taskGroupKey.value = ''
  uploadGroups.value = []
  targetChats.value = []
  selectedBotId.value = ''
  uploadAccountId.value = ''
  selectedTargetChatId.value = ''
  targetGroupKey.value = ''
  const routeTemplateId = preferredTemplateId || router.currentRoute.value.query.template_id
  selectedTemplateId.value = ''
  taskDialogVisible.value = true
  try {
    if (!listsReady) {
      const [accountsLoaded, templatesLoaded] = await Promise.all([loadAccounts(), loadTemplates()])
      if (!isCurrent() || !accountsLoaded || !templatesLoaded) return
    }
    if (!accounts.value.length) return
    taskAccountId.value = accounts.value[0].id
    uploadAccountId.value = taskAccountId.value
    selectedBotId.value = botAccountsLoading.value ? '' : botAccounts.value[0]?.id || ''
    if (typeof routeTemplateId === 'string') applySelectedTemplate(routeTemplateId)
    await Promise.all([
      loadTaskGroups(),
      loadUploadGroups(),
      !usesAccountSender.value && needsTarget.value ? loadTargetChats() : undefined
    ])
  } finally {
    if (isCurrent()) taskDialogInitializing.value = false
  }
}
const applySelectedTemplate = (templateId?: string) => {
  const wasForward = isForwardMode.value
  const wasBot = needsSender.value && !usesAccountSender.value
  selectedTemplateId.value = templateId || ''
  // 原样转发需要明确选择目标，避免默认选中来源群组。
  const bot = needsSender.value && !usesAccountSender.value
  if (wasBot !== bot) resetBotTargets()
  if (isForwardMode.value !== wasForward || wasBot !== bot) targetGroupKey.value = ''
  changedSettings.value = ''
  if (taskDialogInitializing.value) return
  if (!usesAccountSender.value && needsTarget.value) {
    void loadTargetChats()
  } else {
    targetChatsGeneration++
    targetChatsLoading.value = false
  }
}
const handleTaskAccountChange = async (value: string) => {
  taskAccountId.value = value
  await loadTaskGroups()
}
const handleUploadAccountChange = async (value: string) => {
  uploadAccountId.value = value
  await loadUploadGroups()
}
const handleTaskBotChange = async (value: string) => {
  selectedBotId.value = value
  if (templateRules.value?.preview_enabled && !needsTarget.value) return resetBotTargets()
  await loadTargetChats()
}
const createTask = async () => {
  if (!canCreateTask.value || !taskSelectedGroup.value) return
  const generation = taskDialogGeneration
  const mode = selectedMode.value
  const reviewed = selectedTemplate.value
  creatingTask.value = true
  try {
    const response = await CreateTgDownloadTask({
      account_id: taskAccountId.value,
      upload_account_id:
        needsSender.value && usesAccountSender.value ? effectiveAccountId.value : undefined,
      peer_id: taskSelectedGroup.value.peer_id,
      chat_type: taskSelectedGroup.value.chat_type,
      download_threads: taskDownloadThreads.value,
      // Without a template the default download task also watches new messages.
      ...(reviewed ? {} : { monitor: true }),
      template_id: reviewed?.id,
      template_revision: reviewed?.revision,
      bot_id: needsSender.value && !usesAccountSender.value ? selectedBotId.value : undefined,
      target_chat_id: needsTarget.value
        ? usesAccountSender.value
          ? targetSelectedGroup.value?.peer_id
          : selectedTargetChat.value?.chat_id
        : undefined,
      target_chat_type: needsTarget.value
        ? usesAccountSender.value
          ? targetSelectedGroup.value?.chat_type
          : selectedTargetChat.value?.chat_type
        : undefined
    })
    if (!componentActive) return
    if (generation === taskDialogGeneration) taskDialogVisible.value = false
    const taskName = { download: '下载任务', publish: '发布任务', forward: '转发任务' }[
      response.data.rules ? taskMode(response.data.rules) : mode
    ]
    taskPage.value = 1
    ElMessage.success(taskName + '已创建' + (response.data.monitor ? '，已启用持续监听' : ''))
    await loadTasks()
  } catch (e: any) {
    if (componentActive && generation === taskDialogGeneration) {
      const reason = e?.response?.data?.message || e?.message || '创建任务失败'
      ElMessage.error(reason)
      if (
        reviewed &&
        /模板版本|任务模板不存在|模板.*无法读取|词库.*(不存在|无法读取)/.test(reason)
      ) {
        if (!(await loadTemplates()) || !componentActive || generation !== taskDialogGeneration)
          return
        applySelectedTemplate(reviewed.id)
        targetGroupKey.value = ''
        selectedTargetChatId.value = ''
        if (selectedTemplate.value && !selectedTemplate.value.unavailable_reason) {
          const before = confirmationSummary(reviewed.rules)
          const after = confirmationSummary(selectedTemplate.value.rules)
          changedSettings.value =
            before === after
              ? '模板参数或词库已更新。请到模板管理核对最新设置。'
              : '原设置为' + before + '。现设置为' + after + '。'
        }
      }
    }
  } finally {
    creatingTask.value = false
  }
}
const deleteTask = async (task: TgDownloadTask) => {
  if (!componentActive || deletingTask.value) return
  const id = task.task_id
  deletingTask.value = id
  try {
    try {
      await ElMessageBox.confirm(
        '确认删除任务 ' +
          id +
          '（来源 ' +
          (task.peer_id || '未知') +
          '）？任务记录和发送回执会一并删除，本地媒体文件会保留。此操作无法撤销。',
        '删除任务',
        {
          type: 'warning',
          confirmButtonText: '删除任务',
          cancelButtonText: '取消',
          autofocus: false
        }
      )
    } catch (action) {
      if (componentActive && action !== 'cancel' && action !== 'close')
        ElMessage.error('删除确认失败')
      return
    }
    if (!componentActive) return
    await DeleteTgDownloadTask({ task_id: id })
    if (!componentActive) return
    tasks.value = tasks.value.filter((item) => item.task_id !== id)
    await loadTasks()
    if (componentActive) ElMessage.success('任务已删除')
  } catch (e: any) {
    if (componentActive) {
      ElMessage.error(e?.response?.data?.message || e?.message || '删除任务失败')
    }
  } finally {
    deletingTask.value = null
  }
}
const taskStatus = (task: TgDownloadTask) => {
  if (task.template_update?.blocked) return '模板待处理'
  if (task.status === 'pending' && task.daily?.queued) return '已排队'
  if (task.status === 'running') {
    if (task.transfer_progress?.phase === 'downloading') return '下载中'
    if (task.transfer_progress?.phase === 'uploading') return '上传中'
    if (task.target_count === 0) return '扫描中'
  }
  return taskStatusLabels[task.status] || '等待中'
}
const toggleTaskPause = async (task: TgDownloadTask) => {
  if (!componentActive || taskActionId.value || task.status === 'pausing') return
  taskActionId.value = task.task_id
  try {
    const mode = taskMode(task.rules)
    if (task.status === 'error' || (task.status === 'paused' && mode !== 'download')) {
      try {
        const action = { download: '下载', publish: '发布', forward: '转发' }[mode]
        const target = mode === 'forward' ? '转发目标' : '发布和预览目标'
        await ElMessageBox.confirm(
          mode === 'download'
            ? '确认重试此下载任务？'
            : mode === 'forward' && task.target_count === 0 && task.target_chat_id
              ? '将扫描来源并发送到 ' +
                task.target_chat_id +
                '。无法直接转发的媒体会下载后重新上传，不保留转发标记。确认继续？'
              : `继续前请先核对${target}。已确认的消息会跳过，未收到回执的消息可能已发出，继续可能导致重复。`,
          '确认继续' + action + '任务',
          { type: 'warning', confirmButtonText: '确认继续', cancelButtonText: '取消' }
        )
      } catch {
        return
      }
    }
    if (!componentActive) return
    if (task.status === 'paused' || task.status === 'error') {
      await ResumeTgDownloadTask({ task_id: task.task_id })
      if (!componentActive) return
      ElMessage.info('已加入执行队列，可在任务记录中查看进度')
    } else {
      await PauseTgDownloadTask({ task_id: task.task_id })
      if (!componentActive) return
      ElMessage.success(
        task.status !== 'running'
          ? '任务已暂停'
          : task.transfer_progress?.phase === 'downloading'
            ? '已请求暂停，未完成的下载将清理，继续时重新下载'
            : '已请求暂停，当前操作结束后生效'
      )
    }
    await loadTasks()
  } catch (e: any) {
    if (componentActive) {
      ElMessage.error(e?.response?.data?.message || e?.message || '更新任务状态失败')
    }
  } finally {
    taskActionId.value = null
  }
}
// Only live operations are present. A task-wide percentage cannot describe a
// particular file, especially when transfers resume or run concurrently.
const fileProgress = computed(() => {
  const task = detailTask.value
  const files = task?.status === 'running' ? task.transfer_progress?.files : undefined
  return new Map(files?.map((file) => [file.message_id, file]))
})
const recordStatusLabel = (status: string) =>
  ({
    pending: '等待中',
    queued: '已排队',
    downloading: '下载中',
    downloaded: '已下载',
    forwarded: '已转发',
    uploaded: '已上传',
    pending_download: '待下载',
    pending_upload: '待上传',
    pending_forward: '待转发',
    unconfirmed: '待核对',
    skipped: '已跳过',
    failed: '失败'
  })[status] || status
const recordMediaTypeLabel = (mediaType: string) =>
  ({
    message: '文字',
    image: '图片',
    video: '视频',
    sticker: '贴纸',
    file: '文件',
    document: '文件'
  })[mediaType] || mediaType
const formatFileSize = (size?: number | null) => {
  if (size == null || !Number.isFinite(size)) return '未知'
  if (size < 1024) return `${size} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let value = size / 1024
  let unit = 0
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024
    unit += 1
  }
  return `${value.toFixed(value >= 10 ? 1 : 2)} ${units[unit]}`
}
const displayFileName = (fileName: string) =>
  fileName.split(/[\\/]/).filter(Boolean).pop() || fileName
watch(
  taskDialogVisible,
  (visible) => {
    if (visible) return
    taskDialogGeneration += 1
    taskGroupsGeneration += 1
    uploadGroupsGeneration += 1
    accountsGeneration++
    templatesGeneration++
    botAccountsGeneration++
    botAccountsLoading.value = false
    loading.value = false
    taskGroups.value = []
    uploadGroups.value = []
    pendingGroups.clear()
    taskDownloadThreads.value = 4
    resetBotTargets()
    taskDialogInitializing.value = false
    taskGroupsLoading.value = false
    uploadGroupsLoading.value = false
    targetChatsLoading.value = false
  },
  { flush: 'sync' }
)
// Keep short media stages visible without polling idle, hidden or closed
// details at the same rate. Record pages still refresh only on a new version.
const taskPollMs = computed(() =>
  detailDialogVisible.value && detailTask.value?.status === 'running' && !tasksError.value
    ? 1000
    : 5000
)
const stopTaskPolling = () => {
  if (taskPollTimer === undefined) return
  window.clearInterval(taskPollTimer)
  taskPollTimer = undefined
}
const pollTasks = () => {
  if (taskPollTimer !== undefined && !document.hidden && !tasksLoading.value) void loadTasks()
}
const syncTaskPolling = () => {
  if (document.hidden) return stopTaskPolling()
  if (taskPollTimer !== undefined) return
  taskPollTimer = window.setInterval(pollTasks, taskPollMs.value)
  pollTasks()
}
watch(taskPollMs, (ms) => {
  if (taskPollTimer === undefined) return
  window.clearInterval(taskPollTimer)
  taskPollTimer = window.setInterval(pollTasks, ms)
})
const watchTaskVisibility = () => {
  document.addEventListener('visibilitychange', syncTaskPolling)
  syncTaskPolling()
}
const unwatchTaskVisibility = () => {
  document.removeEventListener('visibilitychange', syncTaskPolling)
  stopTaskPolling()
}
onMounted(() => {
  const generation = taskDialogGeneration
  void Promise.all([loadAccounts(), loadTemplates(), loadTasks()]).then(
    ([accountsLoaded, templatesLoaded]) => {
      if (!componentActive || generation !== taskDialogGeneration) return
      const routeTemplateId = router.currentRoute.value.query.template_id
      if (typeof routeTemplateId === 'string' && routeTemplateId) {
        void openTaskDialog(routeTemplateId, accountsLoaded && templatesLoaded)
      }
    }
  )
  watchTaskVisibility()
})
onActivated(() => {
  watchTaskVisibility()
  if (needsTgAccount.value && !taskDialogVisible.value) void loadAccounts()
})
onDeactivated(unwatchTaskVisibility)
onUnmounted(() => {
  componentActive = false
  clearTimeout(searchTimer)
  taskDialogGeneration += 1
  taskGroupsGeneration += 1
  uploadGroupsGeneration += 1
  targetChatsGeneration += 1
  unwatchTaskVisibility()
})
</script>

<template>
  <ContentWrap>
    <ElAlert v-if="needsTgAccount" type="warning" :closable="false" show-icon class="mb-12px">
      <template #title>
        创建任务前，请先添加并登录个人 TG 账号。
        <BaseButton type="primary" link @click="handleAccountSetup">前往账号设置</BaseButton>
      </template>
    </ElAlert>
    <ElAlert
      v-else
      type="info"
      :closable="false"
      show-icon
      class="mb-12px"
      title="选择已登录的 TG 账号和群组或频道即可创建任务。可选用模板设置历史回溯和持续监听规则。"
    />
    <div class="tg-download__toolbar">
      <BaseButton type="primary" @click="goToTemplates">管理任务模板</BaseButton>
    </div>
    <ElAlert v-if="error" type="error" :closable="false" class="mb-12px" :title="error" />
    <div class="tg-download__toolbar">
      <ElInput
        v-model="taskSearch"
        :maxlength="256"
        clearable
        placeholder="搜索任务 ID、账号、群组或状态"
        class="tg-download__search"
      />
      <BaseButton type="primary" @click="openTaskDialog()">创建任务</BaseButton>
      <BaseButton :loading="tasksLoading" @click="loadTasks">刷新任务</BaseButton>
    </div>
    <ElEmpty
      v-if="!filteredTasks.length && !tasksLoading"
      :description="taskSearch ? '没有匹配的任务' : '暂无任务'"
    />
    <div v-else class="tg-download__task-list">
      <div v-for="task in pageTasks" :key="task.task_id" class="tg-download__task">
        <div class="tg-download__task-main">
          <strong
            >{{ task.account_name || accountName(task.account_id) }} · {{ task.peer_id }}</strong
          >
          <span>{{ modeLabel(task.rules) }}</span>
          <span v-if="task.target_chat_id">目标群 {{ task.target_chat_id }}</span>
          <span v-if="task.deduplicated_count && !isForwardTask(task)"
            >去重 {{ task.deduplicated_count }} 个</span
          >
          <span v-if="task.current_file_name" class="tg-download__task-current"
            >当前：{{ task.current_file_name }}</span
          >
          <span v-if="task.template_name">模板：{{ task.template_name }}</span>
          <span>{{ task.order === 'asc' ? '正序（旧 → 新）' : '倒序（新 → 旧）' }}</span>
          <span>{{ task.monitor ? '持续监听' : '仅历史消息' }}</span>
          <ElTag
            :type="
              task.template_update?.blocked || task.status === 'error'
                ? 'danger'
                : task.status === 'completed'
                  ? 'success'
                  : task.status === 'paused'
                    ? 'warning'
                    : 'info'
            "
          >
            {{ taskStatus(task) }}
          </ElTag>
          <span v-if="task.template_update" class="tg-download__template-update" role="status">{{
            task.template_update.message
          }}</span>
          <span v-if="dailySummary(task)" class="tg-download__daily">{{ dailySummary(task) }}</span>
          <span v-if="task.error" class="tg-download__task-error">{{ task.error }}</span>
          <ProgressMeter
            class="tg-download__list-progress"
            compact
            :label="
              isForwardTask(task)
                ? '已转发'
                : task.deduplicated_count
                  ? '下载进度（含去重）'
                  : '已下载'
            "
            :done="
              isForwardTask(task)
                ? task.forwarded_count
                : (task.downloaded_count ?? 0) + (task.deduplicated_count ?? 0)
            "
            :total="task.target_count"
            :task-status="task.status"
          />
          <TransferProgress :progress="task.transfer_progress" :task-status="task.status" />
        </div>
        <div class="tg-download__task-actions"
          ><BaseButton
            v-if="task.status !== 'completed' && !task.template_update?.blocked"
            size="small"
            :loading="taskActionId === task.task_id"
            :disabled="task.status === 'pausing'"
            @click="toggleTaskPause(task)"
            >{{
              task.status === 'error'
                ? '重试'
                : task.status === 'pausing'
                  ? '暂停中'
                  : task.status === 'paused'
                    ? '继续'
                    : '暂停'
            }}</BaseButton
          ><BaseButton size="small" @click="openTaskDetail(task)">{{
            isForwardTask(task) ? '转发记录' : '下载记录'
          }}</BaseButton
          ><BaseButton
            type="danger"
            size="small"
            :loading="deletingTask === task.task_id"
            :disabled="!!deletingTask"
            @click="deleteTask(task)"
            >删除</BaseButton
          ></div
        >
      </div>
    </div>
    <ElPagination
      v-if="taskTotal > taskPageSize"
      class="tg-download__task-pages"
      :current-page="taskPage"
      :page-size="taskPageSize"
      :total="taskTotal"
      :pager-count="5"
      layout="total, prev, pager, next"
      size="small"
      @update:current-page="changeTaskPage"
    />
    <ElDialog
      v-model="taskDialogVisible"
      :title="isForwardMode ? '创建转发任务' : '创建任务'"
      width="min(480px, 94vw)"
      destroy-on-close
    >
      <p v-if="taskDialogInitializing && !taskAccountId" role="status">正在加载账号和任务模板…</p>
      <ElAlert
        v-else-if="taskSetupError"
        type="error"
        show-icon
        :closable="false"
        :title="taskSetupError"
      />
      <ElAlert
        v-else-if="needsTgAccount"
        type="warning"
        show-icon
        :closable="false"
        title="暂无可用的个人 TG 账号"
        description="请在「TG 账号」中点击「新增账号」并完成登录，再回来创建任务。"
      />
      <template v-else>
        <div class="tg-download__dialog-field"
          ><span class="tg-download__dialog-label">任务模板</span
          ><ElSelect
            :disabled="taskDialogInitializing || creatingTask"
            :model-value="selectedTemplateId"
            clearable
            placeholder="默认只下载，可选择模板"
            class="tg-download__dialog-select"
            @update:model-value="applySelectedTemplate"
          >
            <ElOption
              v-if="templateMissing"
              :value="selectedTemplateId"
              label="模板已失效"
              disabled />
            <ElOption
              v-for="template in templates"
              :key="template.id"
              :label="
                template.name +
                ' · ' +
                (template.unavailable_reason ? '请修复词库' : modeLabel(template.rules))
              "
              :disabled="!!template.unavailable_reason || !template.revision"
              :value="template.id"
          /></ElSelect>
        </div>
        <ElAlert
          v-if="invalidTemplates.length"
          type="warning"
          :closable="false"
          class="mb-12px"
          :title="
            '以下模板规则损坏，已隔离，请在模板管理中查看并修复。' +
            invalidTemplates.map((row) => row.name + '（' + row.id + '）').join('、')
          "
        />
        <ElAlert
          v-if="selectedTemplate?.unavailable_reason"
          type="error"
          :closable="false"
          class="mb-12px"
          :title="selectedTemplate.unavailable_reason"
        />
        <ElAlert
          v-else-if="selectedTemplate && !selectedTemplate.revision"
          type="error"
          :closable="false"
          class="mb-12px"
          title="缺少模板版本，请刷新并检查服务端版本。"
        />
        <ElAlert
          v-if="changedSettings"
          type="warning"
          :closable="false"
          class="mb-12px"
          title="模板已变更，本次任务未创建"
        >
          <p>{{ changedSettings }}</p>
          <BaseButton link type="primary" @click="changedSettings = ''">已核对变更</BaseButton>
        </ElAlert>
        <ElAlert
          v-if="templateMissing"
          type="error"
          :closable="false"
          class="mb-12px"
          title="任务模板已失效，请重新选择模板，或清空选择以使用默认下载规则。"
        />
        <div class="tg-download__dialog-field"
          ><span class="tg-download__dialog-label">来源账号</span
          ><TgIdentitySelect
            :accounts="accounts"
            :disabled="taskDialogInitializing || creatingTask"
            filterable
            :model-value="taskAccountId"
            :loading="loading"
            class="tg-download__dialog-select"
            @update:model-value="handleTaskAccountChange"
        /></div>
        <div class="tg-download__dialog-field"
          ><span class="tg-download__dialog-label">来源群组</span
          ><ElSelect
            :disabled="taskDialogInitializing || creatingTask"
            filterable
            v-model="taskGroupKey"
            :loading="taskGroupsLoading"
            placeholder="选择群组或频道"
            class="tg-download__dialog-select"
          >
            <template #label="{ label }">
              <span v-if="taskSelectedGroup" class="tg-download__source-label">
                <ElAvatar aria-hidden="true" :size="22" :src="sourceAvatar">{{
                  groupInitial(taskSelectedGroup)
                }}</ElAvatar>
                <span>{{ label }}</span>
              </span>
              <span v-else>{{ label }}</span>
            </template>
            <ElOption
              v-for="group in taskGroups"
              :key="group.peer_id + ':' + group.chat_type"
              :label="group.title || '未命名'"
              :value="group.peer_id + ':' + group.chat_type" /></ElSelect
        ></div>
        <div class="tg-download__dialog-field">
          <label for="task-download-threads" class="tg-download__dialog-label">下载线程</label>
          <div class="tg-download__dialog-select">
            <ElInputNumber
              id="task-download-threads"
              v-model="taskDownloadThreads"
              :disabled="taskDialogInitializing || creatingTask"
              :min="1"
              :max="16"
              :step="1"
              :precision="0"
              step-strictly
              controls-position="right"
              aria-label="下载线程"
              aria-describedby="task-download-threads-help"
            />
            <small id="task-download-threads-help" class="tg-download__dialog-help">
              单个文件并行下载的分块数，1–16。
            </small>
          </div>
        </div>
        <template v-if="needsSender && usesAccountSender">
          <div class="tg-download__dialog-field">
            <span class="tg-download__dialog-label">{{
              isForwardMode ? '转发账号' : fixedPreviewOnly ? '预览发送账号' : '上传账号'
            }}</span>
            <TgIdentitySelect
              :disabled="taskDialogInitializing || creatingTask || fixedPreviewOnly"
              :model-value="effectiveAccountId"
              :accounts="accounts"
              :loading="loading"
              placeholder="选择已登录的 TG 账号"
              class="tg-download__dialog-select"
              @update:model-value="handleUploadAccountChange"
            />
          </div>
          <div v-if="needsTarget" class="tg-download__dialog-field">
            <span class="tg-download__dialog-label">{{
              isForwardMode ? '转发目标' : '发布目标'
            }}</span>
            <TgIdentitySelect
              :disabled="taskDialogInitializing || creatingTask"
              v-model="targetGroupKey"
              :groups="uploadGroups"
              :account-id="uploadAccountId"
              :loading="uploadGroupsLoading"
              placeholder="选择该账号已加入的群组或频道"
              class="tg-download__dialog-select"
            />
          </div>
        </template>
        <template v-else-if="needsSender">
          <ElAlert
            v-if="botAccountsError"
            type="error"
            :closable="false"
            class="mb-12px"
            :title="botAccountsError"
          >
            <BaseButton link type="primary" :loading="botAccountsLoading" @click="loadBotAccounts"
              >重试加载机器人</BaseButton
            >
          </ElAlert>
          <ElAlert
            v-else-if="!botAccountsLoading && !botAccounts.length"
            type="warning"
            :closable="false"
            class="mb-12px"
            title="暂无可用的机器人"
          >
            <BaseButton link type="primary" @click="handleBotSetup">前往配置机器人</BaseButton>
          </ElAlert>
          <div class="tg-download__dialog-field">
            <span class="tg-download__dialog-label">上传机器人</span>
            <ElSelect
              :disabled="taskDialogInitializing || creatingTask || botAccountsLoading"
              filterable
              v-model="selectedBotId"
              :loading="botAccountsLoading"
              placeholder="选择已配置的机器人"
              class="tg-download__dialog-select"
              @change="handleTaskBotChange"
            >
              <ElOption
                v-for="bot in botAccounts"
                :key="bot.id"
                :label="accountTitle(bot)"
                :value="bot.id"
              />
            </ElSelect>
          </div>
          <div v-if="needsTarget" class="tg-download__dialog-field">
            <span class="tg-download__dialog-label">发布目标</span>
            <ElSelect
              :disabled="taskDialogInitializing || creatingTask || targetChatsLoading"
              filterable
              v-model="selectedTargetChatId"
              :loading="targetChatsLoading"
              placeholder="选择机器人已同步的群组或频道"
              class="tg-download__dialog-select"
            >
              <ElOption
                v-for="chat in targetChats"
                :key="chat.chat_id"
                :label="chat.title || chat.username || chat.chat_id"
                :value="chat.chat_id"
              />
            </ElSelect>
          </div>
        </template>
        <ElAlert
          v-if="previewNotice"
          :type="previewAccountMissing ? 'error' : 'info'"
          :closable="false"
          class="mb-12px"
          :title="previewNotice"
        />
        <ElAlert
          v-if="templateRules?.cleanup_local_files"
          type="warning"
          :closable="false"
          class="mb-12px"
          title="该模板会在发布完成后清理本地文件。"
        />
        <ElAlert
          v-if="isForwardMode && !forwardsToSource"
          type="info"
          :closable="false"
          class="mb-12px"
          title="优先直接转发。来源、消息或目标限制转发，或发布账号无法引用来源时，可读取的媒体会下载后重新上传，不保留转发标记。"
        />
        <ElAlert
          v-if="monitorConflict"
          :title="monitorConflict"
          type="error"
          :closable="false"
          class="mb-12px"
        />
        <ElAlert
          v-if="forwardsToSource"
          type="warning"
          :closable="false"
          class="mb-12px"
          title="转发目标与来源相同，消息会转回原会话。"
        />
        <ElAlert
          v-if="!templateMissing"
          type="info"
          :closable="false"
          class="mb-12px"
          :title="taskModeDescription"
        />
      </template>
      <template #footer>
        <BaseButton @click="taskDialogVisible = false">取消</BaseButton>
        <BaseButton v-if="taskDialogInitializing" type="primary" loading>加载中</BaseButton>
        <BaseButton v-else-if="taskSetupError" type="primary" @click="openTaskDialog()"
          >重试</BaseButton
        >
        <BaseButton v-else-if="needsTgAccount" type="primary" @click="handleAccountSetup"
          >前往账号设置</BaseButton
        >
        <BaseButton
          v-else
          type="primary"
          :loading="creatingTask"
          :disabled="!canCreateTask"
          @click="createTask"
          >确认创建</BaseButton
        >
      </template>
    </ElDialog>
    <ElDialog
      v-model="detailDialogVisible"
      :title="detailIsForward ? '转发记录' : '详细下载记录'"
      width="min(1160px, 96vw)"
      class="tg-download__detail"
      align-center
      destroy-on-close
    >
      <template #header="{ titleId }">
        <div class="tg-download__heading">
          <strong :id="titleId">{{ detailIsForward ? '转发记录' : '详细下载记录' }}</strong>
          <ElTag
            v-if="detailTask"
            size="small"
            :type="
              detailTask.template_update?.blocked || detailTask.status === 'error'
                ? 'danger'
                : detailTask.status === 'paused'
                  ? 'warning'
                  : detailTask.status === 'completed'
                    ? 'success'
                    : 'primary'
            "
          >
            {{ taskStatus(detailTask) }}
          </ElTag>
          <span v-if="detailTask"
            >{{ modeLabel(detailTask.rules) }} ·
            {{ detailTask.monitor ? '持续监听' : '仅历史消息' }} · 下载线程
            {{ detailTask.download_threads ?? 4 }}</span
          >
          <BaseButton
            v-if="
              detailTask &&
              !detailTask.template_update?.blocked &&
              ['paused', 'error'].includes(detailTask.status) &&
              !detailError &&
              !tasksError &&
              !detailLoading
            "
            type="primary"
            size="small"
            :loading="taskActionId === detailTask.task_id"
            @click="toggleTaskPause(detailTask)"
            >{{ detailTask.status === 'error' ? '重试' : '继续' }}</BaseButton
          >
        </div>
      </template>
      <ElAlert
        v-if="detailError || tasksError || detailTask?.error"
        type="error"
        :closable="false"
        :title="detailError || tasksError || detailTask?.error || ''"
      />
      <BaseButton v-if="detailError" size="small" :loading="detailLoading" @click="retryDetail"
        >重新加载明细</BaseButton
      >
      <TaskBoard
        v-if="detailTask"
        :task="detailTask"
        :resources="resources"
        :resources-loading="resourcesLoading"
        @refresh-resources="refreshResources"
        :delivery="delivery"
        :records="recordTotal"
        :ready="!detailLoading && !detailError"
      />
      <div class="tg-download__records-heading">
        <strong>消息明细</strong>
        <span v-if="!detailLoading && !detailError">
          共 {{ matchedTotal }} 条<template v-if="matchedTotal > pageSize">
            · 每页 {{ pageSize }} 条</template
          >
        </span>
        <span v-if="albumTotal > 1">相册 {{ albumTotal }} 组 · {{ albumItems }} 项</span>
        <div v-if="albumTotal" class="tg-download__album-groups" role="group" aria-label="相册分组">
          <button
            v-for="(group, index) in pageAlbums"
            :key="group.groupId"
            type="button"
            class="tg-download__album-chip"
            :aria-pressed="
              detailRelationFilter?.type === 'album' && detailRelationFilter.value === group.groupId
            "
            :title="`相册组 ${group.groupId}，${group.count} 项`"
            @click="filterByAlbum(group.groupId)"
          >
            <svg
              width="14"
              height="14"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              stroke-linejoin="round"
              aria-hidden="true"
            >
              <rect x="6" y="3" width="15" height="15" rx="3" />
              <path d="M6 14l4-4 4 4 3-3 4 4M3 7v11a3 3 0 0 0 3 3h11" />
            </svg>
            <span
              >相册<template v-if="albumTotal > 1">
                {{ (albumPage - 1) * pageSize + index + 1 }}</template
              >
              · {{ group.count }} 项</span
            >
            <small v-if="!detailIsForward">{{ formatFileSize(group.totalSize) }}</small>
          </button>
        </div>
        <ElPagination
          v-if="albumTotal > pageSize"
          class="tg-download__album-panel"
          :current-page="albumPage"
          :page-size="pageSize"
          :total="albumTotal"
          :pager-count="5"
          layout="prev, pager, next"
          size="small"
          @update:current-page="changeDetailPage('album', $event)"
        />
      </div>
      <details
        v-if="replyTotal"
        :open="repliesOpen"
        @toggle="repliesOpen = ($event.target as HTMLDetailsElement).open"
        class="tg-download__reply-panel"
      >
        <summary>回复关联 · {{ replyTotal }} 条</summary>
        <div v-if="repliesOpen" class="tg-download__reply-list">
          <div
            v-for="relation in pageReplies"
            :key="`${relation.record.message_id}-${relation.record.reply_to_message_id}`"
            class="tg-download__reply-item"
          >
            <button
              type="button"
              class="tg-download__reply-link"
              @click="filterByReply(relation.record.reply_to_message_id!)"
            >
              消息 #{{ relation.record.message_id }} 回复 #{{ relation.record.reply_to_message_id }}
            </button>
            <span>{{ relation.target ? '目标在本任务记录中' : '目标不在本任务记录中' }}</span>
          </div>
        </div>
        <ElPagination
          v-if="repliesOpen && replyTotal > pageSize"
          :current-page="replyPage"
          :page-size="pageSize"
          :total="replyTotal"
          :pager-count="5"
          layout="prev, pager, next"
          size="small"
          @update:current-page="changeDetailPage('reply', $event)"
        />
      </details>
      <div v-if="detailRelationFilter" class="tg-download__active-filter">
        <span
          >当前筛选：{{
            detailRelationFilter.type === 'album'
              ? `相册组 ${detailRelationFilter.value}`
              : `回复链 #${detailRelationFilter.value}`
          }}</span
        >
        <BaseButton size="small" @click="detailRelationFilter = null">显示全部记录</BaseButton>
      </div>
      <ElTable
        :data="pageRecords"
        stripe
        v-loading="detailLoading"
        size="small"
        class="tg-download__records"
      >
        <template #empty>
          <span v-if="!detailLoading">{{
            detailError
              ? '记录加载失败'
              : detailRelationFilter
                ? '未找到关联记录'
                : detailTask?.status === 'pending'
                  ? '已加入队列，等待执行'
                  : detailTask?.status === 'running'
                    ? '正在扫描来源消息…'
                    : detailTask?.status === 'error'
                      ? '上次执行失败，请查看上方原因后重试'
                      : detailTask?.status === 'paused'
                        ? '任务已暂停，暂无匹配记录'
                        : detailTask?.status === 'monitoring'
                          ? '正在监听，等待匹配的新消息'
                          : '暂无匹配记录'
          }}</span>
        </template>
        <ElTableColumn prop="message_id" label="消息 ID" width="78" /><ElTableColumn
          label="状态"
          class-name="tg-download__file-status"
          width="134"
          ><template #default="{ row }">
            <FileProgress
              :file="fileProgress.get(row.message_id)"
              :status="recordStatus(row)"
              :label="recordStatusLabel(recordStatus(row))"
              :task-status="detailTask?.status"
              :preview-complete="
                row.media_type === 'video' &&
                row.preview_published &&
                row.preview_root_message_id > 0
              "
              :stale="!!tasksError || !!detailError"
              :error="row.error"
            /> </template></ElTableColumn
        ><ElTableColumn v-if="!detailIsForward" label="文件名" min-width="168" show-overflow-tooltip
          ><template #default="{ row }">{{
            displayFileName(row.file_name)
          }}</template></ElTableColumn
        ><ElTableColumn label="类型" width="60"
          ><template #default="{ row }">{{
            recordMediaTypeLabel(row.media_type)
          }}</template></ElTableColumn
        ><ElTableColumn label="消息文字" min-width="104" show-overflow-tooltip
          ><template #default="{ row }">
            <SourceCaption
              v-if="row.caption && row.caption_entities?.length"
              :key="row.message_id"
              :text="row.caption"
              :entities="row.caption_entities"
            />
            <template v-else>{{ row.caption?.trim() || '—' }}</template>
          </template></ElTableColumn
        ><ElTableColumn v-if="!detailIsForward" label="大小" width="88"
          ><template #default="{ row }">{{ formatFileSize(row.size) }}</template></ElTableColumn
        ><ElTableColumn label="关联" min-width="108" show-overflow-tooltip
          ><template #default="{ row }">
            <div class="tg-download__relation-cell">
              <ElTag
                v-if="row.grouped_id"
                effect="plain"
                class="tg-download__relation-link"
                :title="`相册组 ID：${row.grouped_id}`"
                @click="filterByAlbum(row.grouped_id)"
                >相册 · {{ albumGroupSize(row.grouped_id) }} 项</ElTag
              >
              <ElTag
                v-if="row.reply_to_message_id != null"
                effect="plain"
                :type="replyTargetExists(row.reply_to_message_id) ? 'primary' : 'info'"
                class="tg-download__relation-link"
                :title="
                  replyTargetExists(row.reply_to_message_id)
                    ? `跳到本任务消息 ${row.reply_to_message_id}`
                    : `目标消息 ${row.reply_to_message_id} 不在本任务记录中`
                "
                @click="filterByReply(row.reply_to_message_id)"
                >回复 #{{ row.reply_to_message_id
                }}{{ replyTargetExists(row.reply_to_message_id) ? '' : '（不在本任务中）' }}</ElTag
              >
              <span v-if="!row.grouped_id && row.reply_to_message_id == null">—</span>
            </div>
          </template></ElTableColumn
        ><ElTableColumn
          v-if="detailTask?.rules?.publish_mode && detailTask.rules.publish_mode !== 'none'"
          :label="detailIsForward ? '转发回执' : '发布回执'"
          min-width="124"
          show-overflow-tooltip
          ><template #default="{ row }">
            <span>{{ publishReceiptLabel(row) }}</span>
            <small
              v-if="row.published_album_id"
              class="tg-download__album-receipt"
              :title="'目标相册 ID ' + row.published_album_id"
              >相册<template
                v-if="
                  row.publish_root_message_id &&
                  (row.cover_image_reply || (row.cover_published && row.media_type === 'video'))
                "
              >
                · 回复 #{{ row.publish_root_message_id }}</template
              ></small
            >
            <div v-if="row.sent_as_document && row.published_message_ids?.length">按文件发送</div>
            <div v-if="row.vaultdash_import">
              {{
                row.vaultdash_import.resource_id
                  ? 'API 已入库 · 资源 #' + row.vaultdash_import.resource_id
                  : 'API 待入库'
              }}
            </div>
          </template></ElTableColumn
        ><ElTableColumn
          v-if="!detailIsForward && detailTask?.rules?.preview_enabled"
          label="视频预览"
          min-width="190"
          show-overflow-tooltip
          ><template #default="{ row }">
            <span v-if="row.media_type !== 'video' || row.status === 'queued'">—</span>
            <span v-else-if="row.preview_root_message_id">
              {{ row.preview_published ? '完成' : '未完成' }} · 消息
              {{ row.preview_root_message_id }} · 已发 {{ row.preview_frames_sent ?? 0 }} 帧
            </span>
            <span v-else-if="row.preview_reply_to_message_id">
              截图 #{{ row.preview_reply_to_message_id }} ·
              {{ row.publish_in_progress ? '待核对' : '待发视频' }}
            </span>
            <span v-else>{{ row.publish_in_progress ? '待核对' : '未确认' }}</span>
            <small
              v-if="row.preview_album_id"
              class="tg-download__album-receipt"
              :title="'预览相册 ID ' + row.preview_album_id"
              >相册<template v-if="row.preview_reply_to_message_id">
                · 回复 #{{ row.preview_reply_to_message_id }}</template
              ></small
            >
          </template></ElTableColumn
        ><ElTableColumn v-if="!detailIsForward" label="去重" width="60"
          ><template #default="{ row }">{{
            row.deduplicated ? '是' : '否'
          }}</template></ElTableColumn
        ><ElTableColumn
          prop="date"
          label="消息时间"
          width="175"
          show-overflow-tooltip /><ElTableColumn
          prop="error"
          label="错误"
          min-width="104"
          show-overflow-tooltip
      /></ElTable>
      <ElPagination
        v-if="matchedTotal > pageSize"
        :current-page="recordPage"
        @update:current-page="changeDetailPage('record', $event)"
        :total="matchedTotal"
        :page-size="pageSize"
        :pager-count="5"
        layout="prev, pager, next"
        size="small"
      />
    </ElDialog>
  </ContentWrap>
</template>

<style lang="less">
.tg-download__toolbar {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 14px;
}
.tg-download__task-pages {
  display: flex;
  justify-content: center;
  flex-wrap: wrap;
  margin-top: 16px;
}
.tg-download__search {
  flex: 1;
  max-width: 420px;
}
.tg-download__task-list {
  display: grid;
  gap: 8px;
}
.tg-download__task {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  padding: 10px 12px;
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 4px;
}
.tg-download__task-main {
  flex: 1;
  overflow-wrap: anywhere;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  min-width: 0;
}
.tg-download__task-main > span {
  color: var(--el-text-color-secondary);
  font-size: 12px;
}
.tg-download__list-progress,
.tg-download__task-main > .tg-transfer-progress {
  flex: 1 0 100%;
  min-width: 0;
  max-width: 680px;
}
.tg-download__task-actions {
  display: flex;
  gap: 6px;
  flex-shrink: 0;
}
.tg-download__task-current {
  max-width: 220px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tg-download__template-update {
  color: var(--el-color-warning) !important;
  white-space: normal;
}
.tg-download__task-error {
  color: var(--el-color-danger) !important;
}
.tg-download__dialog-field {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 16px;
}
.tg-download__dialog-label {
  color: var(--el-text-color-regular);
  white-space: nowrap;
}
.tg-download__dialog-select {
  width: 280px;
}
.tg-download__dialog-help {
  display: block;
  margin-top: 6px;
  color: var(--el-text-color-secondary);
  font-size: 12px;
}
.tg-download__source-label {
  display: flex;
  align-items: center;
  gap: 8px;
  .el-avatar {
    flex: none;
    font-size: 12px;
    background: var(--el-color-primary-light-3);
  }
  span:last-child {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
}
.tg-download__detail {
  font-family:
    system-ui,
    -apple-system,
    'PingFang SC',
    'Microsoft YaHei',
    sans-serif;
  max-height: 94vh;
  max-height: 94dvh;
  display: flex;
  flex-direction: column;
  border-radius: 12px;
}
.tg-download__detail .el-dialog__header {
  flex: none;
  height: auto;
  padding: 0 36px 10px 0;
}
.tg-download__detail .el-dialog__body {
  padding: 12px 4px 4px !important;
  overflow-y: auto;
  min-height: 0;
}
.tg-download__detail .el-alert {
  margin-bottom: 12px;
  overflow-wrap: anywhere;
}
.tg-download__heading,
.tg-download__records-heading {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 10px;
  color: var(--el-text-color-regular);
  font-size: 13px;
}
.tg-download__heading strong {
  font-size: 18px;
  color: var(--el-text-color-primary);
}
.tg-download__records-heading {
  margin: 10px 0 8px;
}
.tg-download__records-heading strong {
  font-size: 15px;
  color: var(--el-text-color-primary);
}
.tg-download__records {
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 8px;
}
.tg-download__records .el-table__cell.tg-download__file-status {
  padding-block: 4px;
}
.tg-download__records .cell {
  padding: 0 8px;
  font-size: 13px;
}
.tg-download__album-receipt {
  display: block;
  color: var(--el-text-color-regular);
  font-size: 12px;
  line-height: 18px;
}
.tg-download__records .el-table__empty-block {
  min-height: 92px;
}
.tg-download__detail .el-pagination {
  margin-top: 10px;
  justify-content: flex-end;
}
.tg-download__album-groups,
.tg-download__reply-list {
  max-height: 120px;
  overflow-y: auto;
}
@media (max-width: 760px) {
  .tg-download__task {
    flex-direction: column;
    align-items: stretch;
  }
  .tg-download__toolbar {
    flex-wrap: wrap;
  }
  .tg-download__search {
    flex-basis: 100%;
  }
  .tg-download__task-actions {
    flex-wrap: wrap;
  }
  .tg-download__detail .el-dialog__body {
    padding: 12px 0 0 !important;
  }
}
.tg-download__reply-panel {
  padding: 10px 12px;
  margin-bottom: 10px;
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 6px;
  background: var(--el-fill-color-lighter);
}
.tg-download__album-groups {
  flex: 1 1 160px;
  min-width: 0;
}
.tg-download__album-groups,
.tg-download__reply-list {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.tg-download__album-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 9px;
  font-size: 12px;
  line-height: 18px;
  color: var(--el-text-color-regular);
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 7px;
  background: var(--el-fill-color-lighter);
  cursor: pointer;
}
.tg-download__album-chip svg {
  color: var(--el-color-primary);
}
.tg-download__album-chip:hover,
.tg-download__album-chip[aria-pressed='true'] {
  color: var(--el-color-primary);
  border-color: var(--el-color-primary);
}
.tg-download__album-chip small,
.tg-download__reply-item > span {
  color: var(--el-text-color-secondary);
}
.tg-download__reply-panel summary {
  color: var(--el-text-color-regular);
  cursor: pointer;
}
.tg-download__reply-panel[open] summary {
  margin-bottom: 10px;
}
.tg-download__reply-item {
  display: flex;
  align-items: center;
  gap: 8px;
}
.tg-download__reply-link {
  padding: 0;
  color: var(--el-color-primary);
  border: 0;
  background: transparent;
  cursor: pointer;
}
.tg-download__active-filter {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 10px;
  margin-bottom: 8px;
  color: var(--el-color-primary);
  border-radius: 4px;
  background: var(--el-color-primary-light-9);
}
.tg-download__relation-cell {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.tg-download__relation-link {
  cursor: pointer;
}
</style>
