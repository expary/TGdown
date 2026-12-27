<script setup lang="ts">
import { computed } from 'vue'
import { ElOption, ElSelect } from 'element-plus'
import type { TgTemplateRules } from '@/api/tgdownload'

const rules = defineModel<TgTemplateRules>({ required: true })
// A download-only draft retains the publish selection for switching back.
const mode = computed({
  get: () =>
    rules.value.publish_mode === 'none' && rules.value.video_mode === 'compatible'
      ? 'original'
      : rules.value.video_mode,
  set: (value: TgTemplateRules['video_mode']) => (rules.value.video_mode = value)
})
</script>

<template>
  <div class="tg-template__field">
    <span>视频处理</span>
    <div>
      <ElSelect v-model="mode" aria-label="视频处理">
        <ElOption
          v-if="rules.publish_mode !== 'none'"
          label="兼容播放（推荐）"
          value="compatible"
        />
        <ElOption label="保留原格式" value="original" />
        <ElOption label="仅重新封装" value="remux" />
        <ElOption label="强制转码为 MP4" value="transcode" />
      </ElSelect>
      <div v-if="mode === 'compatible'" class="tg-template__hint">
        {{
          rules.video_send_mode === 'document'
            ? '作为文件发送时保留原件。'
            : 'Telegram 可播放的视频保留原画质。仅封装或音轨不兼容时，不重新编码画面。'
        }}
      </div>
      <div v-else-if="mode === 'transcode'" class="tg-template__hint">
        所有视频都会重新编码为 H.264，耗时较长。
      </div>
      <div v-else-if="mode === 'remux'" class="tg-template__hint">
        保留视频和音频编码，只更改封装。
      </div>
      <div
        v-else-if="rules.publish_mode !== 'none' && rules.video_send_mode === 'video'"
        class="tg-template__hint"
      >
        WebM 按文件发送，以免相册被拒收。
      </div>
    </div>
  </div>
</template>
