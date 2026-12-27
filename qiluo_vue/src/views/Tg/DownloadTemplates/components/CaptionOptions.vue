<script setup lang="ts">
import {
  ElDivider,
  ElInput,
  ElInputNumber,
  ElOption,
  ElRadio,
  ElRadioGroup,
  ElSelect,
  ElSwitch
} from 'element-plus'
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
    <div class="tg-template__field">
      <span>封面来源</span>
      <ElSelect v-model="rules.cover_source" aria-label="封面来源">
        <ElOption label="优先原图，缺少时从视频截图" value="auto" />
        <ElOption label="来源中的原始图片" value="original" />
        <ElOption label="从视频取帧，忽略同组图片" value="video" />
        <ElOption label="不生成封面" value="none" />
      </ElSelect>
    </div>
    <template v-if="rules.cover_source !== 'none'">
      <div class="tg-template__field">
        <span>封面画布比例</span>
        <ElSelect v-model="rules.cover_layout">
          <ElOption label="横屏 16:9（竖屏多帧拼图）" value="landscape" />
          <ElOption label="方形 1:1（不裁剪，深色留边）" value="square" />
          <ElOption label="竖屏 9:16（不裁剪，深色留边）" value="portrait" />
          <ElOption label="保持原始比例" value="original" />
        </ElSelect>
      </div>
      <div class="tg-template__field">
        <span>封面数量</span>
        <ElInputNumber v-model="rules.cover_count" :min="1" :max="12" :precision="0" />
      </div>
    </template>
  </template>
</template>
