<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import {
  ElDivider,
  ElInputNumber,
  ElMessage,
  ElOption,
  ElRadio,
  ElRadioGroup,
  ElSelect
} from 'element-plus'
import { selectableAccount, selectionPages } from '../../selection-pages'
import TgIdentitySelect from '../../components/TgIdentitySelect.vue'
import { GetTgAccountList } from '@/api/tgaccount'
import { GetTgGroups } from '@/api/tglogin'
import type { TgAccountType } from '@/api/tgaccount'
import type { TgChatItem } from '@/api/tglogin'
import type { TgTemplateRules } from '@/api/tgdownload'

const rules = defineModel<TgTemplateRules>({ required: true })
let active = true
const tgAccounts = ref<TgAccountType[]>([])
const previewGroups = ref<TgChatItem[]>([])
const previewGroupsLoading = ref(false)
let previewGroupsGeneration = 0
const loadPreviewAccounts = async () => {
  try {
    const rows = await selectionPages<TgAccountType>(
      (page_num) => GetTgAccountList({ page_num, page_size: 100, account_type: 'tg', status: '0' }),
      (row) => row.id,
      () => active
    )
    if (active && rows) tgAccounts.value = rows.filter((row) => selectableAccount(row, 'tg'))
  } catch (e: any) {
    if (!active) return
    ElMessage.error(e?.response?.data?.message || e?.message || '加载发送账号失败')
  }
}
const loadPreviewGroups = async () => {
  const generation = ++previewGroupsGeneration
  const currentRules = rules.value
  const accountId = currentRules.preview_account_id
  previewGroups.value = []
  previewGroupsLoading.value = false
  if (!active || !accountId) return
  const isCurrent = () =>
    generation === previewGroupsGeneration &&
    active &&
    currentRules === rules.value &&
    accountId === rules.value.preview_account_id
  previewGroupsLoading.value = true
  try {
    const res = await GetTgGroups({ id: accountId })
    if (!isCurrent()) return
    previewGroups.value = res.data || []
  } catch (e: any) {
    if (!isCurrent()) return
    ElMessage.error(e?.response?.data?.message || e?.message || '加载发送群组失败')
  } finally {
    if (isCurrent()) previewGroupsLoading.value = false
  }
}
const handlePreviewAccountChange = () => {
  rules.value.preview_target_chat_id = null
  rules.value.preview_target_chat_type = null
}
const previewTargetKey = computed({
  get: () =>
    rules.value.preview_target_chat_id && rules.value.preview_target_chat_type
      ? [rules.value.preview_target_chat_id, rules.value.preview_target_chat_type].join(':')
      : '',
  set: (value: string) => {
    const [id, type] = value.split(':')
    rules.value.preview_target_chat_id = id || null
    rules.value.preview_target_chat_type =
      type === 'group' || type === 'supergroup' || type === 'channel' ? type : null
  }
})
watch([rules, () => rules.value.preview_account_id], loadPreviewGroups, { immediate: true })
onMounted(loadPreviewAccounts)
onBeforeUnmount(() => {
  active = false
  previewGroupsGeneration++
})
</script>

<template>
  <ElDivider content-position="left">视频预览</ElDivider>
  <div class="tg-template__field"
    ><span>预览视频时长（秒）</span
    ><ElInputNumber
      v-model="rules.preview_duration_secs"
      :min="1"
      :max="3600"
      controls-position="right"
      :precision="0" /></div
  ><div class="tg-template__field"
    ><span>预览取帧方式</span
    ><ElRadioGroup v-model="rules.frame_mode"
      ><ElRadio value="count">按数量均匀分段</ElRadio
      ><ElRadio value="interval">按固定间隔</ElRadio></ElRadioGroup
    ></div
  ><div v-if="rules.frame_mode === 'interval'" class="tg-template__field">
    <span>取帧间隔（秒）</span>
    <ElInputNumber
      v-model="rules.frame_interval_secs"
      :min="1"
      :max="3600"
      controls-position="right"
      :precision="0"
    />
  </div>
  <div class="tg-template__field">
    <span>{{ rules.frame_mode === 'interval' ? '最多取帧数量' : '预览取帧数量' }}</span>
    <ElInputNumber
      v-model="rules.preview_frame_count"
      :min="0"
      :max="36"
      controls-position="right"
      :precision="0"
    />
    <span v-if="rules.preview_frame_count === 0" class="tg-template__hint"
      >仅发送预览视频，不取帧。</span
    >
    <span v-else-if="rules.frame_mode === 'interval'" class="tg-template__hint">
      从半个间隔开始，每 {{ rules.frame_interval_secs }} 秒取一帧，最多取
      {{ rules.preview_frame_count }} 帧。视频过短时取中间一帧。
    </span>
    <span v-else class="tg-template__hint"
      >例如 9 分钟视频取 9 帧，会按时间均匀分段抽取。设为 0 则仅发预览视频。</span
    >
    <span
      v-if="rules.publish_mode === 'cover_reply' && rules.group_mode !== 'message'"
      class="tg-template__hint"
    >
      {{
        rules.preview_frame_count
          ? '同一相册有多段视频时，整组共用取帧数量。预览群先发截图，再用一个视频相册回复首张截图。'
          : '同一相册的多段预览视频合并发送。'
      }}
    </span> </div
  ><div class="tg-template__field"
    ><span>{{ rules.upload_mode === 'bot' ? '查询群组的账号' : '发送账号' }}</span
    ><TgIdentitySelect
      v-model="rules.preview_account_id"
      :accounts="tgAccounts"
      placeholder="选择已登录 TG 账号"
      @change="handlePreviewAccountChange" /></div
  ><div class="tg-template__field"
    ><span>发送群组或频道</span
    ><TgIdentitySelect
      v-model="previewTargetKey"
      :groups="previewGroups"
      :account-id="rules.preview_account_id"
      :loading="previewGroupsLoading"
      :disabled="!rules.preview_account_id"
      :placeholder="rules.preview_account_id ? '选择群组或频道' : '先选择账号'"
    /><span class="tg-template__hint">{{
      rules.upload_mode === 'bot'
        ? '使用任务选择的机器人发送，请确认机器人在预览目标有发言权限。'
        : '列表来自所选发送账号已加入的群组和频道。'
    }}</span></div
  ><div class="tg-template__field"
    ><span>预览文案</span
    ><ElSelect v-model="rules.preview_caption_mode"
      ><ElOption label="使用发布文案" value="original" /><ElOption label="不附带文案" value="none"
    /></ElSelect>
    <span
      v-if="
        rules.preview_caption_mode === 'original' &&
        rules.publish_mode === 'album' &&
        rules.group_mode !== 'message' &&
        rules.caption_mode === 'original'
      "
      class="tg-template__hint"
      >同一来源相册只有一条有效文案时，没有原文的视频预览会沿用相册文案。</span
    >
  </div>
  <div class="tg-template__field"
    ><span>预览发送间隔（秒）</span
    ><ElInputNumber
      v-model="rules.preview_send_interval_secs"
      :min="1"
      :max="3600"
      controls-position="right"
      :precision="0"
  /></div>
</template>
