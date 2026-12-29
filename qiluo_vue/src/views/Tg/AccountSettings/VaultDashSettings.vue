<script setup lang="ts">
import { onActivated, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import {
  ElAlert,
  ElButton,
  ElDialog,
  ElEmpty,
  ElForm,
  ElFormItem,
  ElInput,
  ElInputNumber,
  ElMessage,
  ElMessageBox,
  ElSelect,
  ElSwitch
} from 'element-plus'
import {
  getVaultDashApis,
  saveVaultDashApi,
  deleteVaultDashApi,
  type VaultDashApiProfile,
  type VaultDashApiPayload
} from '@/api/tgvaultdash'
const profiles = ref<VaultDashApiProfile[]>([])
const loading = ref(false)
const saving = ref(false)
const deleting = ref<string>()
const error = ref('')
const visible = ref(false)
let active = true
const defaults = (): VaultDashApiPayload => ({
  name: '',
  url: 'http://127.0.0.1:9034/tgBot/importTgMessages',
  warehouse_id: 1,
  upload_key: '',
  auto_share: false,
  auto_publish: false,
  categories: [],
  target_ids: [],
  main_photo_count: 0
})
const form = reactive<VaultDashApiPayload>(defaults())
const message = (e: any) => e?.response?.data?.message || e?.message || '操作失败，请重试'
async function load() {
  if (loading.value) return
  loading.value = true
  try {
    const { data } = await getVaultDashApis()
    if (!active) return
    profiles.value = data.list
    error.value = ''
  } catch (e) {
    if (active) error.value = message(e)
  } finally {
    if (active) loading.value = false
  }
}
function edit(profile?: VaultDashApiProfile) {
  if (saving.value) return
  Object.assign(
    form,
    defaults(),
    { id: undefined },
    profile
      ? { ...profile, categories: [...profile.categories], target_ids: [...profile.target_ids] }
      : {}
  )
  visible.value = true
}
async function save() {
  if (saving.value) return
  if (
    !form.name.trim() ||
    !form.url.trim() ||
    !Number.isSafeInteger(form.warehouse_id) ||
    form.warehouse_id < 1 ||
    (!form.id && !form.upload_key.trim())
  ) {
    ElMessage.error('请填写名称、API 地址、仓库编号和接口密钥')
    return
  }
  if (form.auto_publish && !form.categories.length && !form.target_ids.length) {
    ElMessage.error('自动发布需要填写分类或发布目标编号')
    return
  }
  saving.value = true
  try {
    const { data } = await saveVaultDashApi({
      ...form,
      name: form.name.trim(),
      url: form.url.trim(),
      upload_key: form.upload_key.trim(),
      categories: [...form.categories],
      target_ids: [...form.target_ids]
    })
    if (!active) return
    const index = profiles.value.findIndex((item) => item.id === data.id)
    if (index < 0) profiles.value.unshift(data)
    else profiles.value[index] = data
    visible.value = false
    error.value = ''
    ElMessage.success('API 配置已保存')
  } catch (e) {
    if (active) ElMessage.error(message(e))
  } finally {
    if (active) saving.value = false
  }
}
async function remove(profile: VaultDashApiProfile) {
  if (deleting.value) return
  const confirmed = await ElMessageBox.confirm(
    '删除「' + profile.name + '」这组 API 配置？',
    '删除 API 配置',
    { type: 'warning', confirmButtonText: '删除', cancelButtonText: '取消' }
  ).then(
    () => true,
    () => false
  )
  if (!confirmed || !active) return
  deleting.value = profile.id
  try {
    await deleteVaultDashApi(profile.id)
    if (active) profiles.value = profiles.value.filter((item) => item.id !== profile.id)
  } catch (e) {
    if (active) ElMessage.error(message(e))
  } finally {
    if (active) deleting.value = undefined
  }
}
onMounted(load)
onActivated(load)
onBeforeUnmount(() => {
  active = false
})
</script>

<template>
  <section class="vaultdash-settings" aria-label="发布后入库 API 配置">
    <header
      ><h2>发布后入库 API</h2><ElButton type="primary" @click="edit()">添加 API</ElButton></header
    >
    <p>配置多个 VaultDash 入库接口，在任务模板的发布设置中开启并选择其中一组。</p>
    <ElAlert v-if="error" :title="error" type="error" :closable="false" />
    <div v-loading="loading" :aria-busy="loading">
      <ElEmpty
        v-if="!profiles.length && !loading && !error"
        description="还没有 API 配置"
        :image-size="64"
      />
      <article v-for="profile in profiles" :key="profile.id" class="vaultdash-profile">
        <div
          ><strong>{{ profile.name }}</strong
          ><span>仓库 {{ profile.warehouse_id }}</span
          ><code>{{ profile.url }}</code></div
        >
        <div class="vaultdash-actions"
          ><ElButton :disabled="saving" @click="edit(profile)">编辑</ElButton
          ><ElButton
            type="danger"
            plain
            :loading="deleting === profile.id"
            :disabled="Boolean(deleting)"
            @click="remove(profile)"
            >删除</ElButton
          ></div
        >
      </article>
    </div>
    <ElButton v-if="error" :loading="loading" @click="load">重新加载 API</ElButton>
    <ElDialog
      v-model="visible"
      :title="form.id ? '编辑 API 配置' : '添加 API 配置'"
      width="min(680px, 94vw)"
      top="5vh"
      :close-on-click-modal="!saving"
      :close-on-press-escape="!saving"
      :show-close="!saving"
      destroy-on-close
    >
      <ElForm class="vaultdash-form" label-position="top" @submit.prevent="save">
        <ElFormItem label="配置名称" required
          ><ElInput
            v-model="form.name"
            aria-label="API 配置名称"
            maxlength="80"
            placeholder="例如：课程仓库"
            :disabled="saving"
        /></ElFormItem>
        <ElFormItem label="入库 API 地址" required
          ><ElInput
            v-model="form.url"
            aria-label="入库 API 地址"
            placeholder="http://127.0.0.1:9034/tgBot/importTgMessages"
            :disabled="saving"
          /><small>由 TGdown 服务器调用。填写完整的 importTgMessages 接口地址。</small></ElFormItem
        >
        <ElFormItem label="仓库编号" required
          ><ElInputNumber
            v-model="form.warehouse_id"
            aria-label="仓库编号"
            :min="1"
            :max="Number.MAX_SAFE_INTEGER"
            :precision="0"
            controls-position="right"
            :disabled="saving"
          /><small
            >对应密钥绑定的 VaultDash 文件仓库编号，任务媒体须发布到该仓库群。</small
          ></ElFormItem
        >
        <ElFormItem label="接口密钥 Key" :required="!form.id"
          ><ElInput
            v-model="form.upload_key"
            aria-label="接口密钥 Key"
            type="password"
            show-password
            autocomplete="new-password"
            :placeholder="form.id ? '留空或保留掩码表示沿用原密钥' : '填写该仓库的接口密钥'"
            :disabled="saving"
          /><small>密钥保存后以掩码显示。</small></ElFormItem
        >
        <details
          ><summary>入库与发布选项</summary>
          <ElFormItem label="自动生成分享"
            ><ElSwitch v-model="form.auto_share" aria-label="自动生成分享" :disabled="saving"
          /></ElFormItem>
          <ElFormItem label="入库后自动发布"
            ><ElSwitch
              v-model="form.auto_publish"
              aria-label="入库后自动发布"
              :disabled="saving"
            /><small
              >按 VaultDash 已启用的自动规则发布，开启时须填写分类或目标编号。</small
            ></ElFormItem
          >
          <ElFormItem label="分类（选填）"
            ><ElSelect
              v-model="form.categories"
              aria-label="入库分类"
              multiple
              filterable
              allow-create
              default-first-option
              :reserve-keyword="false"
              placeholder="输入已存在的分类名称，回车添加"
              :disabled="saving"
          /></ElFormItem>
          <ElFormItem label="发布目标编号（选填）"
            ><ElSelect
              v-model="form.target_ids"
              aria-label="入库发布目标"
              multiple
              filterable
              allow-create
              default-first-option
              :reserve-keyword="false"
              placeholder="输入 VaultDash 目标编号，回车添加"
              :disabled="saving"
            /><small>填写后只处理这些目标；留空时按分类匹配。</small></ElFormItem
          >
          <ElFormItem label="主帖图片数量"
            ><ElInputNumber
              v-model="form.main_photo_count"
              aria-label="主帖图片数量"
              :min="0"
              :max="10"
              :precision="0"
              :disabled="saving"
            /><small>0 为按 VaultDash 模板取图，1–10 为主帖图片数量。</small></ElFormItem
          >
        </details>
      </ElForm>
      <template #footer
        ><ElButton :disabled="saving" @click="visible = false">取消</ElButton
        ><ElButton type="primary" :loading="saving" @click="save">保存配置</ElButton></template
      >
    </ElDialog>
  </section>
</template>

<style scoped lang="less">
.vaultdash-settings {
  padding: 22px;
  margin-bottom: 20px;
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 12px;
}
header,
.vaultdash-profile {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
}
h2 {
  margin: 0;
  font-size: 16px;
}
p,
small,
.vaultdash-profile span {
  color: var(--el-text-color-secondary);
}
p,
small {
  font-size: 13px;
  line-height: 1.6;
}
.vaultdash-profile {
  padding: 16px 0;
  border-top: 1px solid var(--el-border-color-lighter);
}
.vaultdash-profile > div:first-child {
  min-width: 0;
  display: grid;
  gap: 6px;
}
.vaultdash-profile code {
  overflow-wrap: anywhere;
  font-size: 12px;
}
.vaultdash-actions {
  display: flex;
  flex-shrink: 0;
}
.vaultdash-form {
  max-height: 62vh;
  padding-right: 10px;
  overflow-y: auto;
}
small {
  display: block;
  width: 100%;
  margin-top: 5px;
}
summary {
  cursor: pointer;
  margin-bottom: 18px;
  color: var(--el-text-color-secondary);
}
@media (max-width: 540px) {
  .vaultdash-profile {
    align-items: flex-start;
    flex-direction: column;
  }
}
</style>
