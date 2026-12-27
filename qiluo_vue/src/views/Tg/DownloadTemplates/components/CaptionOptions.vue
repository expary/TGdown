<script setup lang="ts">
import {
  ElDivider,
  ElInput,
  ElOption,
  ElRadio,
  ElRadioGroup,
  ElSelect,
  ElSwitch
} from 'element-plus'
import CoverOptions from './CoverOptions.vue'
import { BaseButton } from '@/components/Button'
import type { TgTemplateRules } from '@/api/tgdownload'

const rules = defineModel<TgTemplateRules>({ required: true })
</script>

<template>
  <div class="tg-template__field">
    <span>文案来源</span>
    <ElRadioGroup v-model="rules.caption_mode">
      <ElRadio value="original">保留原文</ElRadio>
      <ElRadio value="template">使用文案模板</ElRadio>
    </ElRadioGroup>
  </div>
  <div v-if="rules.caption_mode === 'template'" class="tg-template__field">
    <span>文案模板</span>
    <ElInput
      v-model="rules.caption_template"
      type="textarea"
      :rows="2"
      placeholder="{original_caption}"
    />
  </div>
  <p class="tg-template__hint">
    <template v-if="rules.caption_mode === 'template'">用 {original_caption} 插入原文，</template>
    <template v-else>新消息会</template>保留原文的加粗、引用和代码格式。行内代码和代码块可在
    Telegram 中复制。
  </p>
  <p v-if="rules.publish_mode === 'album'" class="tg-template__hint">
    每组相册只显示一次标题，使用组内第一条非空的发布文案。整组没有原文时，可用文案模板指定标题。
  </p>
  <p class="tg-template__hint">
    独立文字最多 4096 字，媒体说明最多 1024
    字。变量和替换会影响最终长度，超限时会停止发送并提示。回复不重复已发的相同标题。
  </p>
  <div class="tg-template__field">
    <span>文字替换</span>
    <div>
      <div
        v-for="(replacement, index) in rules.caption_replacements"
        :key="index"
        class="tg-template__replacement"
      >
        <ElInput v-model="replacement.from" placeholder="查找文字" />
        <ElInput v-model="replacement.to" placeholder="替换为" />
        <BaseButton size="small" type="danger" @click="rules.caption_replacements.splice(index, 1)"
          >删除</BaseButton
        >
      </div>
      <BaseButton size="small" @click="rules.caption_replacements.push({ from: '', to: '' })"
        >添加替换规则</BaseButton
      >
    </div>
  </div>
  <div class="tg-template__field">
    <span>移除文案中的链接</span>
    <ElSwitch v-model="rules.block_links" />
  </div>
  <p v-if="rules.block_links" class="tg-template__hint"
    >文字链接只保留显示的文字，移除点击跳转地址。</p
  >
  <div class="tg-template__field">
    <span>文案中的 # 标签</span>
    <ElSelect v-model="rules.hashtag_mode">
      <ElOption label="保留原样" value="preserve" />
      <ElOption label="移除标签" value="remove" />
      <ElOption label="仅保留标签" value="only" />
      <ElOption label="规范化标签" value="normalize" />
    </ElSelect>
  </div>
  <template v-if="rules.publish_mode === 'cover_reply'">
    <ElDivider content-position="left">封面</ElDivider>
    <CoverOptions v-model="rules" />
  </template>
</template>
