<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { ElButton, ElOption, ElSelect, ElSwitch } from 'element-plus'
import type { TgTemplateRules } from '@/api/tgdownload'
import { getVaultDashApiOptions, type VaultDashApiOption } from '@/api/tgvaultdash'
const rules = defineModel<TgTemplateRules>({ required: true })
const options = ref<VaultDashApiOption[]>([])
const loading = ref(false)
const error = ref('')
let active = true
async function load() {
  if (loading.value) return
  loading.value = true
  try {
    const { data } = await getVaultDashApiOptions()
    if (!active) return
    options.value = data.list
    error.value = ''
  } catch {
    if (active) error.value = '无法读取 API 配置，请重试。'
  } finally {
    if (active) loading.value = false
  }
}
watch(
  () => rules.value.vaultdash_enabled,
  (enabled) => {
    if (enabled) void load()
  }
)
onMounted(() => {
  if (rules.value.vaultdash_enabled) void load()
})
onBeforeUnmount(() => {
  active = false
})
</script>

<template>
  <div class="tg-template__field">
    <span>发布后入库 API</span>
    <ElSwitch v-model="rules.vaultdash_enabled" aria-label="发布后入库 API" />
    <span class="tg-template__hint">发布成功后，将本批媒体登记到所选 VaultDash 仓库。</span>
  </div>
  <div v-if="rules.vaultdash_enabled" class="tg-template__field">
    <span>选择 API</span>
    <div class="tg-template__inline-fields" style="width: 100%">
      <ElSelect
        v-model="rules.vaultdash_api_id"
        aria-label="选择入库 API"
        :loading="loading"
        placeholder="选择本地设置中已配置的 API"
        style="flex: 1"
        @visible-change="(visible: boolean) => visible && load()"
      >
        <ElOption
          v-for="item in options"
          :key="item.id"
          :value="item.id"
          :label="item.name + ' · 仓库 ' + item.warehouse_id"
        />
        <ElOption
          v-if="
            rules.vaultdash_api_id &&
            !loading &&
            !options.some((item) => item.id === rules.vaultdash_api_id)
          "
          :value="rules.vaultdash_api_id"
          label="原 API 配置暂不可用，请重新选择"
          disabled
        />
      </ElSelect>
      <ElButton text :loading="loading" @click="load">刷新</ElButton>
    </div>
    <span class="tg-template__hint">{{
      error ||
      '在「账号设置 → 本地设置」管理多个 API 地址和密钥。任务发布目标须为该配置绑定的仓库群。'
    }}</span>
  </div>
</template>
