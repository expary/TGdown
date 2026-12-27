<script setup lang="ts">
import { computed, ref } from 'vue'
import {
  ElCheckbox,
  ElDialog,
  ElInputNumber,
  ElOption,
  ElRadio,
  ElRadioGroup,
  ElSelect,
  ElSwitch
} from 'element-plus'
import type { TgTemplateRules } from '@/api/tgdownload'
import { BaseButton } from '@/components/Button'
import { canMixReplies, coverSummary } from '../rules'

const rules = defineModel<TgTemplateRules>({ required: true })
const visible = ref(false)
const enabled = ref(true)
const choice = ref<'original' | 'video' | 'video_reply'>('original')
const fallback = ref(true)
const count = ref(4)
const layout = ref<TgTemplateRules['cover_layout']>('landscape')
const allImages = ref(true)
const limit = ref(3)
const choices = [
  { value: 'original', title: '使用原图作封面', hint: '按顺序选取同组图片，视频回复到封面。' },
  {
    value: 'video',
    title: '生成新封面，不发原图',
    hint: '从同组视频取帧，只将视频整组回复到新封面。'
  },
  {
    value: 'video_reply',
    title: '生成新封面，视频和原图同组回复',
    hint: '从同组视频取帧，视频和保留的原图按原顺序组成一个相册。'
  }
]
const validCount = (value: number) => Number.isInteger(value) && value >= 1 && value <= 12
const valid = computed(
  () =>
    !enabled.value ||
    (validCount(count.value) &&
      (choice.value !== 'video_reply' || allImages.value || validCount(limit.value)))
)

// The publish mode is also part of the draft until the user confirms.
const open = () => {
  const current = rules.value
  const source = current.cover_source
  enabled.value = source !== 'none'
  choice.value = source === 'video' || source === 'video_reply' ? source : 'original'
  fallback.value = source !== 'original'
  count.value = current.cover_count
  layout.value = current.cover_layout
  allImages.value = current.cover_reply_image_limit == null
  limit.value = current.cover_reply_image_limit ?? 3
  visible.value = true
}
const apply = () => {
  if (!valid.value) return
  const source = !enabled.value
    ? 'none'
    : choice.value === 'original' && fallback.value
      ? 'auto'
      : choice.value
  const current = rules.value
  current.publish_mode = 'cover_reply'
  current.cover_source = source
  if (enabled.value) {
    current.cover_count = count.value
    current.cover_layout = layout.value
  }
  current.cover_reply_image_limit =
    source === 'video_reply' && !allImages.value ? limit.value : undefined
  visible.value = false
}
defineExpose({ open })
</script>

<template>
  <div v-if="rules.publish_mode === 'cover_reply'" class="tg-template__field">
    <span>图片封面</span>
    <div class="tg-template__inline-fields">
      <BaseButton @click="open">封面设置</BaseButton>
      <span class="cover-summary">{{ coverSummary(rules) }}</span>
    </div>
  </div>
  <ElDialog
    v-model="visible"
    title="封面设置"
    width="min(460px, calc(100vw - 24px))"
    class="tg-cover-dialog"
    append-to-body
    align-center
    destroy-on-close
  >
    <template #header="{ titleId, titleClass }">
      <div class="cover-title">
        <span :id="titleId" :class="titleClass">封面设置</span>
        <ElSwitch v-model="enabled" aria-label="使用图片封面" size="small" />
      </div>
    </template>
    <template v-if="enabled">
      <ElRadioGroup v-model="choice" class="cover-choices" aria-label="原图处理方式">
        <ElRadio v-for="item in choices" :key="item.value" :value="item.value" border>
          <span>{{ item.title }}</span>
          <small>{{ item.hint }}</small>
        </ElRadio>
      </ElRadioGroup>
      <div class="cover-field">
        <span>{{ choice === 'original' ? '封面张数上限' : '生成封面张数' }}</span>
        <ElInputNumber v-model="count" aria-label="封面张数" :min="1" :max="12" :precision="0" />
        <span class="cover-hint">1–12 张</span>
      </div>
      <div v-if="choice === 'video_reply'" class="cover-field">
        <span>回复原图上限</span>
        <ElInputNumber
          v-if="!allImages"
          v-model="limit"
          aria-label="回复原图上限"
          :min="1"
          :max="12"
          :precision="0"
        />
        <ElCheckbox v-model="allImages">全部原图</ElCheckbox>
        <span v-if="allImages" class="cover-hint">取消勾选可指定张数</span>
      </div>
      <div class="cover-field">
        <span>封面比例</span>
        <ElSelect v-model="layout" aria-label="封面比例">
          <ElOption label="横屏 16:9（竖屏多帧拼图）" value="landscape" />
          <ElOption label="方形 1:1（不裁剪，深色留边）" value="square" />
          <ElOption label="竖屏 9:16（不裁剪，深色留边）" value="portrait" />
          <ElOption label="保持原始比例" value="original" />
        </ElSelect>
      </div>
      <ElCheckbox v-if="choice === 'original'" v-model="fallback">没有原图时从视频取帧</ElCheckbox>
      <p v-else class="cover-hint"
        >每组共用封面张数，来源消息不变。纯图片组没有文案时会停止发布。</p
      >
      <p v-if="!valid" class="cover-hint cover-warning" role="alert">请填写 1 到 12 之间的整数。</p>
      <p v-if="rules.group_mode === 'message'" class="cover-hint cover-warning"
        >当前按单条消息处理。要让原图和视频同组，请在「消息范围」选择「按 Telegram 相册」。</p
      >
      <p
        v-else-if="choice === 'video_reply' && !canMixReplies(rules)"
        class="cover-hint cover-warning"
        >当前视频和图片会分开发送。要同组回复，请将视频设为「视频」，图片设为「照片」。</p
      >
    </template>
    <p v-else class="cover-hint">不使用图片封面，也不发送原图。有文案时先发文案，视频作为回复。</p>
    <template #footer>
      <BaseButton @click="visible = false">取消</BaseButton>
      <BaseButton type="primary" :disabled="!valid" @click="apply">应用设置</BaseButton>
    </template>
  </ElDialog>
</template>

<style lang="less">
.cover-summary {
  font-size: 13px;
  color: var(--el-text-color-regular);
}
.tg-cover-dialog {
  .el-dialog__body {
    max-height: calc(100dvh - 154px);
    overflow-y: auto;
  }
  .cover-title,
  .cover-field {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .cover-choices {
    display: grid;
    gap: 8px;
    .el-radio {
      height: auto;
      margin: 0;
      padding: 11px 12px;
      white-space: normal;
      &.is-checked {
        background: color-mix(in srgb, var(--el-color-primary) 12%, transparent);
      }
    }
    .el-radio__label {
      line-height: 1.5;
      font-weight: 600;
      > span {
        color: var(--el-text-color-primary);
      }
    }
    small {
      display: block;
      margin-top: 2px;
      color: var(--el-text-color-regular);
      font-size: 12px;
      font-weight: normal;
    }
  }
  .cover-field {
    margin: 14px 0;
    > span:first-child {
      flex: 0 0 90px;
    }
    .el-input-number {
      width: 124px;
    }
    .el-select {
      flex: 1;
      min-width: 0;
    }
  }
  .cover-hint {
    color: var(--el-text-color-regular);
    font-size: 12px;
    line-height: 1.6;
    margin: 0;
  }
  .cover-warning {
    color: var(--el-color-warning);
  }
  @media (max-width: 390px) {
    .cover-field {
      flex-wrap: wrap;
      gap: 6px;
      .el-input-number {
        width: 104px;
      }
    }
  }
}
</style>
