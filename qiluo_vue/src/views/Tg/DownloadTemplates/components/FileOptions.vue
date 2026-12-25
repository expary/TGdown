<script setup lang="ts">
import {
  ElInput,
  ElInputNumber,
  ElOption,
  ElRadio,
  ElRadioGroup,
  ElSelect,
  ElSwitch
} from 'element-plus'
import type { TgTemplateRules } from '@/api/tgdownload'

const rules = defineModel<TgTemplateRules>({ required: true })
</script>

<template>
  <div class="tg-template__field">
    <span>文件名</span>
    <ElRadioGroup v-model="rules.filename_mode">
      <ElRadio value="original">保留原文件名</ElRadio>
      <ElRadio value="template">使用模板</ElRadio>
    </ElRadioGroup>
  </div>
  <div v-if="rules.filename_mode === 'template'" class="tg-template__field">
    <span>文件名模板</span>
    <ElInput v-model="rules.filename_template" placeholder="{date}_{index}_{original_filename}" />
  </div>
  <div class="tg-template__field">
    <span>校验和</span>
    <ElSelect v-model="rules.checksum_mode">
      <ElOption label="不计算校验和" value="none" />
      <ElOption label="计算 MD5" value="md5" />
      <ElOption label="计算 SHA-256" value="sha256" />
    </ElSelect>
  </div>
  <div class="tg-template__field">
    <span>修改文件哈希</span>
    <div class="tg-template__inline-fields">
      <ElSwitch v-model="rules.checksum_rewrite" />
      <span class="tg-template__hint">生成处理副本，原文件保持不变</span>
    </div>
  </div>
  <div class="tg-template__field">
    <span>下载失败重试次数</span>
    <ElInputNumber v-model="rules.retry_limit" :min="0" :max="20" :precision="0" />
  </div>
  <div v-if="rules.publish_mode !== 'none'" class="tg-template__field">
    <span>发布后清理本地文件</span>
    <div class="tg-template__inline-fields">
      <ElSwitch v-model="rules.cleanup_local_files" />
      <span class="tg-template__hint">整组发布和已启用的预览均确认后再删除</span>
    </div>
  </div>
</template>
