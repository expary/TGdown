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
import PreviewOptions from './PreviewOptions.vue'

const rules = defineModel<TgTemplateRules>({ required: true })
const selectPublishMode = (mode: TgTemplateRules['publish_mode']) => {
  if (mode === 'none') {
    rules.value.preview_enabled = true
    rules.value.cleanup_local_files = false
  }
  rules.value.publish_mode = mode
}
</script>

<template>
  <div class="tg-template__field">
    <span>发布形式</span>
    <ElSelect :model-value="rules.publish_mode" @update:model-value="selectPublishMode">
      <ElOption label="合并为相册发布" value="album" />
      <ElOption label="每个文件单独发布" value="individual" />
      <ElOption label="封面和文案，视频作为回复" value="cover_reply" />
      <ElOption label="文案在前，媒体作为回复" value="text_reply" />
      <ElOption label="仅发布视频预览" value="none" />
    </ElSelect>
  </div>
  <div class="tg-template__field">
    <span>上传方式</span>
    <ElRadioGroup v-model="rules.upload_mode">
      <ElRadio value="account">已登录的 TG 账号</ElRadio>
      <ElRadio value="bot">机器人 Bot API</ElRadio>
    </ElRadioGroup>
    <span class="tg-template__hint">{{
      rules.upload_mode === 'bot'
        ? '创建任务时选择已配置的机器人。'
        : rules.publish_mode === 'none' && rules.preview_enabled && rules.preview_account_id
          ? '仅发布预览时使用下方指定的发送账号。'
          : '创建任务时选择已登录的 TG 账号。'
    }}</span>
  </div>
  <div v-if="rules.upload_mode === 'bot'" class="tg-template__field">
    <span>Bot API 地址</span>
    <ElInput v-model="rules.bot_api_url" placeholder="https://api.telegram.org" />
  </div>
  <template v-if="rules.publish_mode !== 'none'">
    <div class="tg-template__field">
      <span>视频发送方式</span>
      <ElRadioGroup v-model="rules.video_send_mode">
        <ElRadio value="video">视频</ElRadio>
        <ElRadio value="document">文件</ElRadio>
      </ElRadioGroup>
    </div>
    <div class="tg-template__field">
      <span>视频处理</span>
      <div>
        <ElSelect v-model="rules.video_mode" aria-label="视频处理">
          <ElOption label="兼容播放（推荐）" value="compatible" />
          <ElOption label="保留原格式" value="original" />
          <ElOption label="仅重新封装" value="remux" />
          <ElOption label="全部转为 MP4" value="transcode" />
        </ElSelect>
        <div v-if="rules.video_mode === 'compatible'" class="tg-template__hint">
          {{
            rules.video_send_mode === 'document'
              ? '作为文件发送时保留原件'
              : '仅在需要时转为 H.264 / AAC 的 MP4。兼容视频保留原画质，必要时将索引移到文件开头。'
          }}
        </div>
        <div v-else-if="rules.video_mode === 'original'" class="tg-template__hint">
          WebM 按文件发送，以免相册被拒收
        </div>
      </div>
    </div>
    <div class="tg-template__field">
      <span>图片发送方式</span>
      <div>
        <ElRadioGroup v-model="rules.image_send_mode">
          <ElRadio value="photo">照片</ElRadio>
          <ElRadio value="document">文件</ElRadio>
        </ElRadioGroup>
        <div v-if="rules.image_send_mode === 'photo'" class="tg-template__hint">
          静态 WebP 可转为 JPEG。JPEG
          不保留透明度，透明图片和动图会保留原件并按文件发送。不兼容的相册会按顺序拆分。
        </div>
      </div>
    </div>
    <div class="tg-template__field">
      <span>发送间隔（秒）</span>
      <ElInputNumber v-model="rules.send_interval_secs" :min="0" :max="3600" :precision="0" />
    </div>
    <div class="tg-template__field">
      <span>另发视频预览</span>
      <ElSwitch v-model="rules.preview_enabled" />
    </div>
  </template>
  <PreviewOptions v-if="rules.preview_enabled" v-model="rules" />
</template>
