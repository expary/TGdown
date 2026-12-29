<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, toRef, watch } from 'vue'
import type { Ref } from 'vue'
import {
  ElAlert,
  ElCheckbox,
  ElCheckboxGroup,
  ElDialog,
  ElEmpty,
  ElInput,
  ElInputNumber,
  ElMessage,
  ElMessageBox,
  ElOption,
  ElRadio,
  ElRadioButton,
  ElRadioGroup,
  ElSegmented,
  ElSelect,
  ElSwitch,
  ElTabPane,
  ElTabs,
  ElTag
} from 'element-plus'
import { useRouter } from 'vue-router'
import { BaseButton } from '@/components/Button'
import { ContentWrap } from '@/components/ContentWrap'
import { Icon } from '@/components/Icon'
import {
  DeleteTgDownloadTemplate,
  GetTgDownloadTemplates,
  GetTgKeywordLibraries,
  SaveTgKeywordLibrary,
  SaveTgDownloadTemplate
} from '@/api/tgdownload'
import type {
  InvalidTemplate,
  TgDownloadTemplate,
  TgDownloadTemplatePayload,
  TgKeywordLibrary,
  TgTemplateRules
} from '@/api/tgdownload'
import { taskMode, taskModes, usesHistoryCount } from '../task-mode'
import type { TaskMode } from '../task-mode'
import { defaultRules, normalizeRules, rulesForSave } from './rules'
import FileOptions from './components/FileOptions.vue'
import PublishOptions from './components/PublishOptions.vue'
import CaptionOptions from './components/CaptionOptions.vue'
import TemplateCard from './components/TemplateCard.vue'

const router = useRouter()
const loading = ref(false)
const loadError = ref('')
let active = true
let listGeneration = 0
let librariesGeneration = 0
const saving = ref(false)
const deletingId = ref<string | null>(null)
const templates = ref<TgDownloadTemplate[]>([])
const invalidTemplates = ref<InvalidTemplate[]>([])
const brokenLink = ref<{ id: string; reason: string }>()
const dialogVisible = ref(false)
const activeTab = ref('scope')
const keywordDraft = ref('')
const excludeKeywordDraft = ref('')
const keywordLibraries = ref<TgKeywordLibrary[]>([])
const libraryDialogVisible = ref(false)
const librarySaving = ref(false)
const libraryForm = reactive<{ id?: string; name: string; keywords: string[] }>({
  name: '',
  keywords: []
})
const libraryKeywordDraft = ref('')
let editorGeneration = 0
let libraryGeneration = 0
const mediaOptions = [
  { label: '图片', value: 'image' },
  { label: '视频', value: 'video' },
  { label: '贴纸', value: 'sticker' },
  { label: '文件', value: 'file' }
]
const form = reactive<TgDownloadTemplatePayload & { rules: TgTemplateRules }>({
  name: '',
  remark: '',
  initial_limit: 50,
  order: 'desc',
  media_types: [],
  caption_keywords: [],
  rules: defaultRules()
})
const rules = toRef(form, 'rules')
const libraryWarning = computed(() =>
  brokenLink.value?.id === rules.value.keyword_library_id ? brokenLink.value?.reason : ''
)
const mode = computed(() => taskMode(rules.value))
const isForwardMode = computed(() => mode.value === 'forward')
// A new publisher can drain the full backlog. Editing or copying an existing
// template must never silently expand its original history selection.
let defaultScope = true
const chooseScope = () => {
  defaultScope = false
}
const groupAlbums = computed({
  get: () => rules.value.group_mode !== 'message',
  set: (enabled: boolean) => {
    rules.value.group_mode = enabled ? 'album' : 'message'
  }
})

// 切换用途只改变发送设置，保留当前编辑中的筛选、回溯和文件规则。
let publishDraft:
  | Pick<
      TgTemplateRules,
      'publish_mode' | 'upload_mode' | 'preview_enabled' | 'cleanup_local_files'
    >
  | undefined
const applyPreset = (next: TaskMode) => {
  if (mode.value === next) return
  const current = rules.value
  if (defaultScope) current.backfill_mode = next === 'download' ? 'count' : 'all'
  if (mode.value === 'publish') {
    const { publish_mode, upload_mode, preview_enabled, cleanup_local_files } = current
    publishDraft = { publish_mode, upload_mode, preview_enabled, cleanup_local_files }
  }
  if (next === 'publish') {
    if (!publishDraft && form.id == null) {
      if (current.video_mode === 'original') current.video_mode = 'compatible'
      if (current.checksum_mode === 'none') current.checksum_mode = 'sha256'
    }
    Object.assign(current, publishDraft ?? { publish_mode: 'album' })
  } else {
    current.publish_mode = next === 'forward' ? 'forward' : 'none'
    current.preview_enabled = false
    current.cleanup_local_files = false
    current.upload_mode = 'account'
  }
  if (activeTab.value !== 'filter') activeTab.value = 'scope'
}
const addTag = (target: string[], draft: Ref<string>) => {
  const value = draft.value.trim()
  if (value && !target.includes(value)) target.push(value)
  draft.value = ''
}
const removeTag = (target: string[], index: number) => target.splice(index, 1)
const handleKeywordKeydown = (event: KeyboardEvent) => {
  if (event.isComposing || (event.key !== 'Enter' && event.key !== ',')) return
  event.preventDefault()
  addTag(form.caption_keywords, keywordDraft)
}
const handleExcludeKeydown = (event: KeyboardEvent) => {
  if (event.isComposing || (event.key !== 'Enter' && event.key !== ',')) return
  event.preventDefault()
  addTag(rules.value.exclude_keywords, excludeKeywordDraft)
}
watch(
  dialogVisible,
  () => {
    editorGeneration++
    if (!dialogVisible.value) {
      libraryDialogVisible.value = false
    }
  },
  { flush: 'sync' }
)
watch(libraryDialogVisible, () => libraryGeneration++, { flush: 'sync' })
onBeforeUnmount(() => {
  active = false
  listGeneration++
  librariesGeneration++
  editorGeneration++
  libraryGeneration++
})
const loadTemplates = async () => {
  const generation = ++listGeneration
  loading.value = true
  try {
    const res = await GetTgDownloadTemplates()
    if (!active || generation !== listGeneration) return
    templates.value = res.data?.list || []
    invalidTemplates.value = res.data?.invalid || []
    loadError.value = ''
  } catch (e: any) {
    if (active && generation === listGeneration) {
      loadError.value = e?.response?.data?.message || e?.message || '加载任务模板失败'
      ElMessage.error(loadError.value)
    }
  } finally {
    if (active && generation === listGeneration) loading.value = false
  }
}
const loadKeywordLibraries = async () => {
  const generation = ++librariesGeneration
  try {
    const res = await GetTgKeywordLibraries()
    if (!active || generation !== librariesGeneration) return
    keywordLibraries.value = res.data?.list || []
  } catch (e: any) {
    if (!active || generation !== librariesGeneration) return
    ElMessage.error(e?.response?.data?.message || e?.message || '加载词库失败')
  }
}
const openLibraryDialog = () => {
  libraryForm.id = undefined
  libraryForm.name = ''
  libraryForm.keywords = []
  libraryKeywordDraft.value = ''
  libraryDialogVisible.value = true
}
const addLibraryKeyword = () => {
  const value = libraryKeywordDraft.value.trim()
  if (value && !libraryForm.keywords.includes(value)) libraryForm.keywords.push(value)
  libraryKeywordDraft.value = ''
}
const handleLibraryKeywordKeydown = (event: KeyboardEvent) => {
  if (event.key !== 'Enter' || event.isComposing) return
  event.preventDefault()
  addLibraryKeyword()
}
const saveLibrary = async () => {
  if (librarySaving.value) return
  addLibraryKeyword()
  if (!libraryForm.name.trim() || !libraryForm.keywords.length) return
  const currentEditor = editorGeneration
  const currentLibrary = libraryGeneration
  librarySaving.value = true
  try {
    const res = await SaveTgKeywordLibrary({
      id: libraryForm.id,
      name: libraryForm.name.trim(),
      keywords: [...libraryForm.keywords]
    })
    if (!active) return
    await loadKeywordLibraries()
    if (!active) return
    if (currentEditor === editorGeneration && currentLibrary === libraryGeneration) {
      rules.value.keyword_library_id = res.data.id
      libraryDialogVisible.value = false
    }
    ElMessage.success('词库已保存')
  } catch (e: any) {
    if (active) ElMessage.error(e?.response?.data?.message || e?.message || '保存词库失败')
  } finally {
    librarySaving.value = false
  }
}
const resetForm = () => {
  defaultScope = true
  brokenLink.value = undefined
  form.id = undefined
  form.name = ''
  form.remark = ''
  form.initial_limit = 50
  form.order = 'desc'
  form.media_types = []
  form.caption_keywords = []
  form.rules = defaultRules()
  keywordDraft.value = ''
  excludeKeywordDraft.value = ''
  publishDraft = undefined
  activeTab.value = 'scope'
}
const openCreate = () => {
  resetForm()
  dialogVisible.value = true
}
const openEdit = (template: TgDownloadTemplate) => {
  defaultScope = false
  form.id = template.id
  form.name = template.name
  form.remark = template.remark || ''
  form.initial_limit = template.initial_limit
  form.order = template.order
  form.media_types = [...template.media_types]
  form.caption_keywords = [...template.caption_keywords]
  form.rules = normalizeRules(template.rules)
  brokenLink.value =
    template.unavailable_reason && form.rules.keyword_library_id
      ? { id: form.rules.keyword_library_id, reason: template.unavailable_reason }
      : undefined
  keywordDraft.value = ''
  excludeKeywordDraft.value = ''
  publishDraft = undefined
  activeTab.value = 'scope'
  dialogVisible.value = true
}
const copyTemplate = (template: TgDownloadTemplate) => {
  openEdit(template)
  form.id = undefined
  form.name = template.name + ' 副本'
  ElMessage.info('已复制模板配置，请确认后保存')
}
const editorSnapshot = () => JSON.stringify([form, keywordDraft.value, excludeKeywordDraft.value])
const saveTemplate = async () => {
  if (!form.name.trim() || saving.value || libraryWarning.value) return
  if (
    mode.value === 'publish' &&
    rules.value.publish_mode !== 'none' &&
    rules.value.vaultdash_enabled &&
    !rules.value.vaultdash_api_id
  ) {
    activeTab.value = 'publish'
    ElMessage.error('请选择发布后入库的 API 配置')
    return
  }
  const daily = rules.value.daily_forward_limit
  if (
    mode.value !== 'download' &&
    (!daily || !Number.isInteger(daily) || daily < 1 || daily > 10000)
  ) {
    activeTab.value = 'scope'
    ElMessage.error('每日转发数量必须在 1 到 10000 条之间')
    return
  }
  addTag(form.caption_keywords, keywordDraft)
  addTag(rules.value.exclude_keywords, excludeKeywordDraft)
  const currentEditor = editorGeneration
  const submitted = editorSnapshot()
  saving.value = true
  try {
    const saved = await SaveTgDownloadTemplate({
      ...form,
      name: form.name.trim(),
      remark: form.remark?.trim() || undefined,
      caption_keywords: [...form.caption_keywords],
      initial_limit: usesHistoryCount(rules.value) ? form.initial_limit : form.initial_limit || 50,
      media_types: [...form.media_types],
      rules: rulesForSave(rules.value)
    })
    if (!active) return
    if (currentEditor === editorGeneration) {
      if (submitted !== editorSnapshot()) {
        // A retry of a newly inserted draft must update the same row.
        if (!form.id) form.id = saved.data.id
        ElMessage.warning('已保存提交时的模板。你又修改了内容，请再次保存。')
      } else {
        dialogVisible.value = false
        ElMessage.success(form.id ? '模板已保存，关联任务将自动同步' : '模板已保存')
      }
    }
    await loadTemplates()
  } catch (e: any) {
    if (active && currentEditor === editorGeneration)
      ElMessage.error(e?.response?.data?.message || e?.message || '保存模板失败')
  } finally {
    saving.value = false
  }
}
const deleteTemplate = async (template: TgDownloadTemplate) => {
  if (deletingId.value) return
  deletingId.value = template.id
  try {
    await ElMessageBox.confirm('确认删除模板“' + template.name + '”？', '删除任务模板', {
      type: 'warning',
      confirmButtonText: '删除',
      cancelButtonText: '取消'
    })
  } catch (action) {
    deletingId.value = null
    if (active && action !== 'cancel' && action !== 'close') ElMessage.error('删除确认失败')
    return
  }
  try {
    if (!active) return
    await DeleteTgDownloadTemplate({ id: template.id })
    if (!active) return
    templates.value = templates.value.filter((item) => item.id !== template.id)
    ElMessage.success('模板已删除')
  } catch (e: any) {
    if (active) ElMessage.error(e?.response?.data?.message || e?.message || '删除模板失败')
  } finally {
    deletingId.value = null
  }
}
const mediaLabel = (types: string[], rules: TgDownloadTemplate['rules']) => {
  if (types.length) {
    return mediaOptions
      .filter((item) => types.includes(item.value))
      .map((item) => item.label)
      .join('、')
  }
  if (taskMode(rules) !== 'forward') return '全部媒体'
  return rules?.min_size_mb || rules?.max_size_mb ? '仅媒体' : '文字和媒体'
}
onMounted(() => {
  void loadTemplates()
  void loadKeywordLibraries()
})
</script>

<template>
  <ContentWrap>
    <div class="tg-template__toolbar">
      <BaseButton link @click="router.push({ name: 'TgDownloadMedia' })">
        <Icon icon="vi-ep:back" aria-hidden="true" />
        <span>返回媒体下载</span>
      </BaseButton>
      <div class="tg-template__tools">
        <BaseButton :loading="loading" @click="loadTemplates">
          <Icon v-if="!loading" icon="vi-ep:refresh" aria-hidden="true" />
          <span>刷新</span>
        </BaseButton>
        <BaseButton type="primary" @click="openCreate">
          <Icon icon="vi-ep:plus" aria-hidden="true" />
          <span>新建模板</span>
        </BaseButton>
      </div>
    </div>
    <ElAlert
      v-for="row in invalidTemplates"
      :key="row.id"
      type="error"
      :closable="false"
      :title="row.name + '（' + row.id + '）暂不可用'"
      :description="row.reason + '。请从备份恢复该条规则后刷新。'"
    />
    <ElEmpty
      v-if="!templates.length && !invalidTemplates.length && !loading"
      :description="loadError || '还没有任务模板，点击「新建模板」开始设置。'"
    />
    <div v-else v-loading="loading" class="tg-template__list" :aria-busy="loading">
      <TemplateCard
        v-for="item in templates"
        :key="item.id"
        :item="item"
        :media="mediaLabel(item.media_types, item.rules)"
        :deleting="deletingId === item.id"
        @edit="openEdit(item)"
        @copy="copyTemplate(item)"
        @delete="deleteTemplate(item)"
      />
    </div>
    <ElDialog
      v-model="dialogVisible"
      :title="form.id ? '编辑任务模板' : '新建任务模板'"
      width="min(820px, 94vw)"
      top="6vh"
      destroy-on-close
      class="tg-template__dialog"
    >
      <ElAlert
        v-if="libraryWarning"
        type="warning"
        :closable="false"
        :title="libraryWarning"
        description="请在筛选设置中更换屏蔽词库，或明确清空关联后再保存。"
      />
      <p v-if="form.id" class="tg-template__hint">
        保存后，关联任务自动更新。正在处理的批次结束后切换，已暂停的任务保持暂停。
      </p>
      <div class="tg-template__identity">
        <ElInput v-model="form.name" maxlength="80" show-word-limit placeholder="模板名称" />
        <ElInput v-model="form.remark" maxlength="255" placeholder="用途说明（选填）" />
      </div>
      <ElSegmented
        class="tg-template__mode"
        aria-label="模板用途"
        :model-value="mode"
        :options="taskModes"
        size="large"
        block
        @update:model-value="applyPreset"
      />
      <ElTabs v-model="activeTab">
        <ElTabPane label="消息范围" name="scope">
          <div class="tg-template__field">
            <span>处理范围</span>
            <ElRadioGroup v-model="rules.download_mode">
              <ElRadioButton value="history">仅历史消息</ElRadioButton>
              <ElRadioButton value="monitor">仅监听新消息</ElRadioButton>
              <ElRadioButton value="both">历史并持续监听</ElRadioButton>
            </ElRadioGroup>
          </div>
          <p class="tg-template__hint">
            <template v-if="rules.download_mode === 'history'"
              >历史处理完即结束，后续新消息不会自动下载或转发。</template
            >
            <template v-else-if="rules.download_mode === 'monitor'"
              >新任务从首次启动时的最新消息开始监听，跳过此前已有的消息。</template
            >
            <template v-else>首次扫描后持续检查新消息，符合条件的消息按顺序入队。</template>
            <template v-if="form.id && rules.download_mode !== 'history'"
              >已完成的关联任务会从上次扫描位置继续，已处理的消息不会重发。</template
            >
          </p>
          <template v-if="rules.download_mode !== 'monitor'">
            <div class="tg-template__field">
              <span>历史回溯</span>
              <ElRadioGroup v-model="rules.backfill_mode" @change="chooseScope">
                <ElRadio value="count">最近若干条</ElRadio>
                <ElRadio value="date">按日期</ElRadio>
                <ElRadio value="all">全部历史</ElRadio>
              </ElRadioGroup>
            </div>
            <div v-if="usesHistoryCount(rules)" class="tg-template__field">
              <span>首次仅取最近</span>
              <div class="tg-template__inline-fields">
                <ElInputNumber
                  v-model="form.initial_limit"
                  aria-label="首次仅取最近"
                  :min="1"
                  :max="5000"
                  :precision="0"
                  controls-position="right"
                  @change="chooseScope"
                />
                <span>条</span>
              </div>
            </div>
            <div v-if="rules.backfill_mode === 'date'" class="tg-template__field">
              <span>回溯起始日期</span>
              <ElInput v-model="rules.backfill_date" type="date" />
            </div>
          </template>
          <div v-if="mode !== 'download'" class="tg-template__field">
            <span>每日转发数量</span>
            <div class="tg-template__inline-fields">
              <ElInputNumber
                v-model="rules.daily_forward_limit"
                aria-label="每日转发数量"
                :min="1"
                :max="10000"
                :precision="0"
                controls-position="right"
              />
              <span>条 / 任务</span>
            </div>
            <div class="tg-template__hint">
              按来源消息计数，服务器 00:00 重置。{{
                rules.download_mode === 'history'
                  ? '未发完的消息次日续发。'
                  : '超额后新消息仍入库排队。'
              }}
              <template v-if="groupAlbums">相册超出单日上限才拆分。</template>
            </div>
          </div>
          <div class="tg-template__field">
            <span>{{ isForwardMode ? '转发顺序' : '下载顺序' }}</span>
            <ElRadioGroup v-model="form.order">
              <ElRadioButton value="desc">新到旧</ElRadioButton>
              <ElRadioButton value="asc">旧到新</ElRadioButton>
            </ElRadioGroup>
          </div>
          <div class="tg-template__field">
            <span>消息分组</span>
            <ElRadioGroup v-model="groupAlbums">
              <ElRadio :value="true">按 Telegram 相册</ElRadio>
              <ElRadio :value="false">按单条消息</ElRadio>
            </ElRadioGroup>
          </div>
          <template v-if="isForwardMode">
            <div class="tg-template__field">
              <span>转发间隔（秒）</span>
              <ElInputNumber
                v-model="rules.send_interval_secs"
                :min="0"
                :max="3600"
                :precision="0"
              />
            </div>
            <p class="tg-template__hint"
              >优先由 Telegram
              直接转发。来源、消息或目标限制转发，或发布账号无法引用来源时，可读取的媒体会下载后重新上传，不保留转发标记。纯文字仅支持直接转发。</p
            >
          </template>
        </ElTabPane>
        <ElTabPane label="筛选条件" name="filter">
          <div class="tg-template__field">
            <span>媒体类型</span>
            <div>
              <ElCheckboxGroup v-model="form.media_types">
                <ElCheckbox v-for="item in mediaOptions" :key="item.value" :value="item.value">{{
                  item.label
                }}</ElCheckbox>
              </ElCheckboxGroup>
              <div class="tg-template__hint">{{
                isForwardMode
                  ? '不选类型且大小不限时，包含纯文字消息和全部媒体。'
                  : '不选则包含全部媒体。'
              }}</div>
            </div>
          </div>
          <div class="tg-template__field">
            <span>媒体大小（MB）</span>
            <div class="tg-template__inline-fields">
              <ElInputNumber v-model="rules.min_size_mb" :min="0" :max="102400" :precision="0" />
              <span>至</span>
              <ElInputNumber v-model="rules.max_size_mb" :min="0" :max="102400" :precision="0" />
              <span class="tg-template__hint">0 表示不限</span>
            </div>
          </div>
          <div class="tg-template__field">
            <span>包含关键词</span>
            <div>
              <ElInput
                v-model="keywordDraft"
                placeholder="输入关键词后按回车，留空则不限"
                @keydown="handleKeywordKeydown"
              />
              <div v-if="form.caption_keywords.length" class="tg-template__tags">
                <ElTag
                  v-for="(tag, index) in form.caption_keywords"
                  :key="tag"
                  closable
                  @close="removeTag(form.caption_keywords, index)"
                  >{{ tag }}</ElTag
                >
              </div>
            </div>
          </div>
          <div class="tg-template__field">
            <span>排除关键词</span>
            <div>
              <ElInput
                v-model="excludeKeywordDraft"
                placeholder="输入屏蔽词后按回车，命中时跳过"
                @keydown="handleExcludeKeydown"
              />
              <div v-if="rules.exclude_keywords.length" class="tg-template__tags">
                <ElTag
                  v-for="(tag, index) in rules.exclude_keywords"
                  :key="tag"
                  type="danger"
                  closable
                  @close="removeTag(rules.exclude_keywords, index)"
                  >{{ tag }}</ElTag
                >
              </div>
            </div>
          </div>
          <div class="tg-template__field">
            <span>屏蔽词库</span>
            <div class="tg-template__library-select">
              <ElSelect v-model="rules.keyword_library_id" clearable placeholder="选择屏蔽词库">
                <ElOption
                  v-for="library in keywordLibraries"
                  :key="library.id"
                  :label="library.name + '（' + library.keywords.length + ' 个词）'"
                  :value="library.id"
                />
              </ElSelect>
              <BaseButton size="small" @click="openLibraryDialog">创建词库</BaseButton>
            </div>
          </div>
          <template v-if="groupAlbums">
            <div class="tg-template__field">
              <span>关键词匹配范围</span>
              <ElRadioGroup v-model="rules.keyword_scope">
                <ElRadio value="group">整组消息</ElRadio>
                <ElRadio value="message">单条消息</ElRadio>
              </ElRadioGroup>
            </div>
            <div class="tg-template__field">
              <span>命中后包含整组</span>
              <ElSwitch v-model="rules.include_album_siblings" />
            </div>
          </template>
        </ElTabPane>
        <ElTabPane v-if="!isForwardMode" label="文件处理" name="file">
          <FileOptions v-model="rules" />
        </ElTabPane>
        <ElTabPane v-if="mode === 'publish'" label="发布设置" name="publish">
          <PublishOptions v-model="rules" />
        </ElTabPane>
        <ElTabPane
          v-if="mode === 'publish'"
          :label="rules.publish_mode === 'cover_reply' ? '文案与封面' : '文案'"
          name="caption"
        >
          <CaptionOptions v-model="rules" />
        </ElTabPane>
      </ElTabs>
      <template #footer
        ><BaseButton @click="dialogVisible = false">取消</BaseButton
        ><BaseButton
          type="primary"
          :loading="saving"
          :disabled="!form.name.trim() || !!libraryWarning"
          @click="saveTemplate"
          >保存模板</BaseButton
        ></template
      >
    </ElDialog>
    <ElDialog v-model="libraryDialogVisible" title="创建屏蔽词库" width="520px" destroy-on-close>
      <div class="tg-template__field">
        <span>屏蔽词库名称</span>
        <ElInput v-model="libraryForm.name" maxlength="80" placeholder="例如：视频屏蔽词" />
      </div>
      <div class="tg-template__field tg-template__field--vertical">
        <span>屏蔽词，输入后按回车添加</span>
        <ElInput
          v-model="libraryKeywordDraft"
          placeholder="输入关键词后按回车"
          @keydown="handleLibraryKeywordKeydown"
        />
        <div class="tg-template__tags">
          <ElTag
            v-for="(keyword, index) in libraryForm.keywords"
            :key="keyword"
            closable
            @close="libraryForm.keywords.splice(index, 1)"
            >{{ keyword }}</ElTag
          >
        </div>
      </div>
      <template #footer>
        <BaseButton @click="libraryDialogVisible = false">取消</BaseButton>
        <BaseButton
          type="primary"
          :loading="librarySaving"
          :disabled="
            !libraryForm.name.trim() ||
            (!libraryForm.keywords.length && !libraryKeywordDraft.trim())
          "
          @click="saveLibrary"
          >保存词库</BaseButton
        >
      </template>
    </ElDialog>
  </ContentWrap>
</template>

<style lang="less">
.tg-template__toolbar,
.tg-template__tools,
.tg-template__inline-fields,
.tg-template__replacement {
  display: flex;
  align-items: center;
  gap: 8px;
}
.tg-template__toolbar {
  justify-content: space-between;
  flex-wrap: wrap;
  margin-bottom: 16px;
}
.tg-template__tools {
  flex-wrap: wrap;
  margin-left: auto;
}
.tg-template__tools .el-button + .el-button {
  margin-left: 0;
}
.tg-template__toolbar .el-icon + span {
  margin-left: 6px;
}
.tg-template__list {
  container-type: inline-size;
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 12px;
  min-height: 96px;
}
.tg-template__hint {
  color: var(--el-text-color-secondary);
  font-size: 12px;
}
.tg-template__dialog .el-dialog__body {
  max-height: 70vh;
  overflow-y: auto;
}
.tg-template__mode {
  margin-bottom: 8px;
}
.tg-template__dialog .el-tab-pane {
  padding-top: 6px;
}
.tg-template__identity {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
  margin-bottom: 14px;
}
.tg-template__field {
  display: grid;
  grid-template-columns: 150px minmax(0, 1fr);
  align-items: center;
  gap: 12px;
  margin-bottom: 16px;
}
.tg-template__field > span {
  color: var(--el-text-color-regular);
}
.tg-template__field > .tg-template__hint {
  grid-column: -2 / -1;
  color: var(--el-text-color-secondary);
  line-height: 1.5;
  margin-top: -6px;
}
.tg-template__field--vertical {
  grid-template-columns: 1fr;
  align-items: start;
}
.tg-template__inline-fields {
  flex-wrap: wrap;
}
.tg-template__replacement {
  margin-bottom: 8px;
}
.tg-template__replacement .el-input {
  flex: 1;
}
.tg-template__tags {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 8px;
}
.tg-template__library-select {
  display: flex;
  align-items: center;
  gap: 8px;
}
.tg-template__library-select .el-select {
  flex: 1;
}
@media (max-width: 680px) {
  .tg-template__identity,
  .tg-template__field {
    grid-template-columns: 1fr;
  }
}
</style>
