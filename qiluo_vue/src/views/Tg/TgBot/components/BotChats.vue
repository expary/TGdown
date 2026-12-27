<script setup lang="tsx">
import { onBeforeUnmount, ref, reactive, watch } from 'vue'
import {
  GetTgBotChatList,
  SyncTgBotChat,
  AddTgBotChat,
  DelTgBotChat,
  GetTgBotChatAvatar
} from '@/api/tgbotchat'
import type { TgBotChatType } from '@/api/tgbotchat'
import { Table, TableColumn } from '@/components/Table'
import { Dialog } from '@/components/Dialog'
import { BaseButton } from '@/components/Button'
import { ElTag, ElMessageBox, ElMessage, ElAlert, ElAvatar, ElInput, ElPopover } from 'element-plus'
import { chatTagType } from '../../components/chatType'

/** 当前机器人账号 id */
const botId = ref('')
/** 机器人名称，用于弹窗标题 */
const botName = ref('')

const visible = defineModel<boolean>({ default: false })

const dataList = ref<TgBotChatType[]>([])
const loading = ref(false)
const total = ref(0)
const page_size = ref(10)
const page_num = ref(1)
let active = true
let dialogGeneration = 0
let listGeneration = 0
const isCurrentDialog = (generation: number) =>
  active && visible.value && generation === dialogGeneration
const getList = async () => {
  const generation = ++listGeneration
  const dialog = dialogGeneration
  const requestedBotId = botId.value
  if (!isCurrentDialog(dialog) || !requestedBotId) return
  const isCurrent = () =>
    isCurrentDialog(dialog) && generation === listGeneration && requestedBotId === botId.value
  loading.value = true
  try {
    const res = await GetTgBotChatList({
      page_num: page_num.value,
      page_size: page_size.value,
      bot_id: requestedBotId
    })
    if (!isCurrent()) return
    dataList.value = res.data.list || []
    total.value = res.data.total || 0
  } catch (error: any) {
    if (isCurrent()) {
      syncError.value = error?.response?.data?.message || error?.message || '加载会话失败'
    }
  } finally {
    if (isCurrent()) loading.value = false
  }
}
watch([page_num, page_size], ([, size], [, previousSize]) => {
  if (size !== previousSize && page_num.value !== 1) {
    page_num.value = 1
    return
  }
  void getList()
})
const avatarCache = new Map<string, { url?: string; expires: number }>()
let chatAvatarGeneration = 0

/** 会话类型中文映射 */
const typeMap: Record<string, string> = {
  private: '私聊',
  group: '群组',
  supergroup: '超级群组',
  channel: '频道'
}

/** 权限明细中文映射 */
const rightsMap: Record<string, string> = {
  post_messages: '发消息',
  edit_messages: '编辑消息',
  delete_messages: '删除消息',
  invite_users: '邀请用户',
  restrict_members: '限制成员',
  promote_members: '添加管理员',
  change_info: '修改信息',
  pin_messages: '置顶消息',
  manage_chat: '管理会话'
}

const formatRights = (rights: string) => {
  if (!rights) return '—'
  return rights
    .split(',')
    .filter(Boolean)
    .map((r) => rightsMap[r] || r)
    .join('、')
}

const tableColumns = reactive<TableColumn[]>([
  { field: 'index', label: '序号', type: 'index', width: 60 },
  {
    field: 'title',
    label: '名称',
    minWidth: 210,
    slots: {
      default: (data: any) => {
        const row = data.row as TgBotChatType
        return (
          <div class="tg-bot-chats__identity">
            <ElAvatar class="tg-bot-chats__avatar" size={32} src={row.avatar_data_url || undefined}>
              {(row.title || '?').slice(0, 1)}
            </ElAvatar>
            <div class="tg-bot-chats__details">
              <div class="font-600 truncate" title={row.title}>
                {row.title || '未命名'}
              </div>
              {row.username ? (
                <div class="text-12px text-gray-400 truncate">@{row.username}</div>
              ) : null}
            </div>
          </div>
        )
      }
    }
  },
  {
    field: 'chat_type',
    label: '类型',
    width: 110,
    slots: {
      default: (data: any) => {
        const t = typeMap[data.row.chat_type] || data.row.chat_type
        return <ElTag type={chatTagType(data.row.chat_type)}>{t}</ElTag>
      }
    }
  },
  {
    field: 'is_admin',
    label: '管理员',
    width: 130,
    slots: {
      default: (data: any) =>
        data.row.membership === 'left' ? (
          <ElTag type="danger">已离群</ElTag>
        ) : !data.row.last_sync_at ? (
          <ElTag type="warning">待核验</ElTag>
        ) : data.row.permission_fresh === 0 ? (
          <ElTag type="warning">上次为{data.row.is_admin === '1' ? '管理员' : '成员'}</ElTag>
        ) : data.row.is_admin === '1' ? (
          <ElTag type="success">是</ElTag>
        ) : (
          <ElTag type="info">否</ElTag>
        )
    }
  },
  {
    field: 'admin_rights',
    label: '权限明细',
    minWidth: 180,
    slots: {
      default: (data: any) => <span>{formatRights(data.row.admin_rights)}</span>
    }
  },
  {
    field: 'member_count',
    label: '成员数',
    width: 120,
    slots: {
      default: (data: any) => {
        const row = data.row as TgBotChatType
        if (row.member_count_state === 'unknown') return <span>未知</span>
        return (
          <span>
            {row.member_count}
            {row.member_count_state === 'stale' ? '（上次）' : ''}
          </span>
        )
      }
    }
  },
  {
    field: 'chat_id',
    label: 'Chat ID',
    minWidth: 160,
    slots: {
      default: (data: any) => <span class="font-mono text-12px">{data.row.chat_id}</span>
    }
  },
  {
    field: 'action',
    label: '操作',
    width: 84,
    slots: {
      default: (data: any) => (
        <BaseButton
          type="danger"
          size="small"
          loading={deletingIds.has(data.row.id)}
          onClick={() => delAction(data.row)}
        >
          移除
        </BaseButton>
      )
    }
  }
])

const syncLoading = ref(false)
const syncError = ref('')
const syncResult = ref('')
const showAdd = ref(false)
const chatReference = ref('')
const addLoading = ref(false)
const addError = ref('')

const resetBotAvatars = (id: string) => {
  chatAvatarGeneration++
  for (const key of avatarCache.keys()) {
    if (key.startsWith(id + ':')) avatarCache.delete(key)
  }
}

watch(dataList, (rows) => {
  const generation = ++chatAvatarGeneration
  const requestedBotId = botId.value
  const isCurrent = () =>
    active && visible.value && generation === chatAvatarGeneration && requestedBotId === botId.value
  const pending = (rows as TgBotChatType[]).filter((row) => {
    if (row.avatar_data_url) return false
    const cached = avatarCache.get(requestedBotId + ':' + row.chat_id)
    if (!cached || cached.expires <= Date.now()) return true
    row.avatar_data_url = cached.url
    return false
  })
  let cursor = 0
  const worker = async () => {
    while (isCurrent() && cursor < pending.length) {
      const row = pending[cursor++]
      const key = requestedBotId + ':' + row.chat_id
      try {
        const res = await GetTgBotChatAvatar({ bot_id: requestedBotId, chat_id: row.chat_id })
        if (!isCurrent()) return
        const url = res.data || undefined
        row.avatar_data_url = url
        // Only cache completed requests. Closing or switching pages must allow a retry.
        if (avatarCache.size >= 128) avatarCache.delete(avatarCache.keys().next().value!)
        avatarCache.set(key, { url, expires: Date.now() + (url ? 30 : 5) * 60_000 })
      } catch {
        // Keep the initial on network errors and retry the next time the list is opened.
      }
    }
  }
  void Promise.all(Array.from({ length: Math.min(3, pending.length) }, worker))
})

/** 同步：调用后端拉取机器人所在会话并识别管理员权限 */
const handleSync = async () => {
  if (!visible.value || syncLoading.value || addLoading.value) return
  const requestedBotId = botId.value
  const dialog = dialogGeneration
  syncLoading.value = true
  syncError.value = ''
  syncResult.value = ''
  try {
    const res = await SyncTgBotChat({ bot_id: requestedBotId })
    if (res && isCurrentDialog(dialog) && requestedBotId === botId.value) {
      syncResult.value = res.data || '同步完成'
      resetBotAvatars(requestedBotId)
      await getList()
    }
  } catch (error: any) {
    if (isCurrentDialog(dialog) && requestedBotId === botId.value) {
      syncError.value =
        error?.response?.data?.message || error?.message || '同步失败，请检查机器人状态与网络代理'
      await getList()
    }
  } finally {
    if (isCurrentDialog(dialog)) syncLoading.value = false
  }
}

const handleAdd = async () => {
  if (!visible.value || addLoading.value || syncLoading.value) return
  const chat = chatReference.value.trim()
  if (!/^(@[A-Za-z0-9_]{1,32}|-[1-9]\d*)$/.test(chat)) {
    addError.value = '请输入 @用户名或以负号开头的 Chat ID，暂不支持邀请链接'
    return
  }
  const requestedBotId = botId.value
  const dialog = dialogGeneration
  addLoading.value = true
  addError.value = ''
  try {
    const res = await AddTgBotChat({ bot_id: requestedBotId, chat })
    if (res && isCurrentDialog(dialog) && requestedBotId === botId.value) {
      syncResult.value = res.data || '添加成功'
      syncError.value = ''
      chatReference.value = ''
      showAdd.value = false
      resetBotAvatars(requestedBotId)
      await getList()
    }
  } catch (error: any) {
    if (isCurrentDialog(dialog) && requestedBotId === botId.value) {
      addError.value =
        error?.response?.data?.message || error?.message || '添加失败，请确认机器人已加入该会话'
    }
  } finally {
    if (isCurrentDialog(dialog)) addLoading.value = false
  }
}

const deletingIds = reactive(new Set<string>())
const delAction = async (row: TgBotChatType) => {
  if (!visible.value || deletingIds.has(row.id)) return
  const dialog = dialogGeneration
  deletingIds.add(row.id)
  try {
    try {
      await ElMessageBox.confirm(`确认移除「${row.title || row.chat_id}」的记录吗？`, '移除会话', {
        confirmButtonText: '确定',
        cancelButtonText: '取消',
        type: 'warning'
      })
    } catch {
      return
    }
    if (!isCurrentDialog(dialog)) return
    await DelTgBotChat({ id: row.id })
    if (!isCurrentDialog(dialog)) return
    ElMessage.success('已移除')
    avatarCache.delete(botId.value + ':' + row.chat_id)
    if (dataList.value.length === 1 && page_num.value > 1) page_num.value--
    else await getList()
  } catch (error: any) {
    if (isCurrentDialog(dialog)) {
      ElMessage.error(error?.response?.data?.message || error?.message || '移除失败')
    }
  } finally {
    if (dialog === dialogGeneration) deletingIds.delete(row.id)
  }
}

const invalidateDialog = () => {
  dialogGeneration++
  listGeneration++
  chatAvatarGeneration++
  loading.value = false
  syncLoading.value = false
  addLoading.value = false
  deletingIds.clear()
}
watch(
  visible,
  (show) => {
    if (!show) invalidateDialog()
  },
  { flush: 'sync' }
)
onBeforeUnmount(() => {
  active = false
  invalidateDialog()
  avatarCache.clear()
})

/** 打开弹窗并加载该机器人的会话 */
const open = (id: string, name: string) => {
  invalidateDialog()
  dataList.value = []
  total.value = 0
  syncError.value = ''
  syncResult.value = ''
  addError.value = ''
  chatReference.value = ''
  showAdd.value = false
  botId.value = id
  botName.value = name
  visible.value = true
  if (page_num.value === 1) getList()
  else page_num.value = 1
}

defineExpose({ open })
</script>

<template>
  <Dialog
    v-model="visible"
    :title="`${botName} · 所在群聊与频道`"
    width="min(1100px, calc(100vw - 32px))"
    max-height="min(600px, calc(100dvh - 180px))"
    fit-content
  >
    <div class="tg-bot-chats__toolbar">
      <BaseButton type="primary" :loading="syncLoading" :disabled="addLoading" @click="handleSync"
        >立即同步</BaseButton
      >
      <BaseButton :disabled="syncLoading || addLoading" @click="showAdd = !showAdd">
        {{ showAdd ? '收起添加' : '添加群组/频道' }}
      </BaseButton>
      <ElPopover
        trigger="click"
        placement="bottom-start"
        width="min(340px, calc(100vw - 32px))"
        title="已加入的群组或频道没有显示？"
      >
        <template #reference>
          <button type="button" class="tg-bot-chats__help" aria-label="查看会话同步说明">?</button>
        </template>
        <p>Telegram 仅提供最近 24 小时内未被其他程序处理的更新，无法列出机器人的所有会话。</p>
        <p class="mt-8px"
          >群组：发送 /start@机器人用户名
          后同步。隐私模式下普通消息可能无效。频道：确认机器人是管理员，发布新消息后同步。</p
        >
        <p class="mt-8px"
          >也可以通过 @用户名 或 Chat ID 添加。私有群组或频道请使用负数 Chat ID，不支持邀请链接。</p
        >
      </ElPopover>
    </div>
    <form v-if="showAdd" class="tg-bot-chats__add" @submit.prevent="handleAdd">
      <label for="tg-bot-chat-reference">群组/频道</label>
      <div class="tg-bot-chats__toolbar">
        <ElInput
          id="tg-bot-chat-reference"
          v-model="chatReference"
          placeholder="@用户名 或 -100… Chat ID"
          :disabled="addLoading"
          :maxlength="100"
          clearable
        />
        <BaseButton
          native-type="submit"
          type="primary"
          :loading="addLoading"
          :disabled="syncLoading"
          >核验并添加</BaseButton
        >
      </div>
      <ElAlert
        v-if="addError"
        type="error"
        :show-icon="false"
        :closable="false"
        :title="addError"
      />
    </form>
    <ElAlert
      v-if="syncResult"
      :type="total ? 'success' : 'warning'"
      :show-icon="false"
      :closable="false"
      :title="syncResult"
      class="mb-12px"
    />
    <ElAlert v-if="syncError" type="error" :show-icon="false" :title="syncError" class="mb-12px" />
    <Table
      v-model:page-size="page_size"
      v-model:current-page="page_num"
      :columns="tableColumns"
      :data="dataList"
      :loading="loading"
      empty-text="暂无会话，请同步或添加群组/频道"
      :pagination="{ total }"
    />
  </Dialog>
</template>

<style lang="less">
.tg-bot-chats__identity {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.tg-bot-chats__avatar {
  flex: 0 0 32px;
}

.tg-bot-chats__details {
  min-width: 0;
}

.tg-bot-chats__toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  margin-bottom: 12px;

  .el-button + .el-button {
    margin-left: 0;
  }
}

.tg-bot-chats__help {
  flex: none;
  width: 22px;
  height: 22px;
  padding: 0;
  color: var(--el-text-color-regular);
  cursor: pointer;
  background: transparent;
  border: 1px solid var(--el-border-color-darker);
  border-radius: 50%;

  &:hover,
  &:focus-visible {
    color: var(--el-color-primary);
    border-color: currentColor;
  }
}

.tg-bot-chats__add {
  padding: 12px;
  margin-bottom: 12px;
  border: 1px solid var(--el-border-color);
  border-radius: var(--el-border-radius-base);
}

.tg-bot-chats__add label {
  display: block;
  margin-bottom: 8px;
}
</style>
