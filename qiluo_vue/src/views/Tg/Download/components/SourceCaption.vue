<script setup lang="ts">
import { computed, ref } from 'vue'
import { ElDialog, ElMessage } from 'element-plus'
import type { TgCaptionEntity } from '@/api/tgdownload'

const props = defineProps<{ text: string; entities: TgCaptionEntity[] }>()
const open = ref(false)
const preview = ref<HTMLElement>()
const hasCode = computed(() => props.entities.some((e) => e.type === 'code' || e.type === 'pre'))
const summary = computed(() =>
  props.entities.some((e) => e.type === 'spoiler') ? '查看含剧透的原文' : props.text.trim()
)

// Both Telegram and JS use UTF-16 offsets. Render untrusted source text as
// text nodes only. Nested styles can share a range, including a link label.
const parts = computed(() => {
  const valid = props.entities.filter(
    (e) => e.offset >= 0 && e.length > 0 && e.offset + e.length <= props.text.length
  )
  const stops = new Set([0, props.text.length])
  for (const e of valid) {
    stops.add(e.offset)
    stops.add(e.offset + e.length)
  }
  const edges = [...stops].sort((a, b) => a - b)
  return edges.slice(1).map((end, index) => {
    const start = edges[index]
    const active = valid.filter((e) => e.offset <= start && e.offset + e.length >= end)
    const code = active.find((e) => e.type === 'code' || e.type === 'pre')
    return {
      start,
      text: props.text.slice(start, end),
      styles: active.map((e) => e.type),
      link: active.find((e) => e.type === 'text_link')?.url,
      code
    }
  })
})

const copy = async (code: TgCaptionEntity) => {
  const text = props.text.slice(code.offset, code.offset + code.length)
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text)
    } else {
      // The admin panel also runs on HTTP where the Clipboard API is absent.
      const focus = document.activeElement as HTMLElement | null
      const field = document.createElement('textarea')
      field.value = text
      field.style.cssText = 'position:fixed;inset:0;opacity:0;pointer-events:none'
      preview.value?.appendChild(field)
      try {
        field.select()
        if (!document.execCommand('copy')) throw new Error('copy')
      } finally {
        field.remove()
        focus?.focus({ preventScroll: true })
      }
    }
    ElMessage.success('代码已复制')
  } catch {
    ElMessage.warning('浏览器未允许复制，请选中代码手动复制')
  }
}
</script>

<template>
  <button type="button" class="tg-caption-trigger" title="查看消息原文" @click="open = true">
    {{ summary }}
  </button>
  <ElDialog
    v-if="open"
    v-model="open"
    title="消息原文"
    width="min(460px, calc(100vw - 24px))"
    append-to-body
    align-center
  >
    <div ref="preview" class="tg-caption-preview">
      <header v-if="hasCode">点按代码复制</header>
      <div class="source-text">
        <template v-for="part in parts" :key="part.start">
          <button
            v-if="part.code"
            type="button"
            :class="part.code.type"
            :title="part.code.type === 'pre' ? '复制代码块' : '复制行内代码'"
            @click="copy(part.code)"
          >
            <span v-if="part.code.type === 'pre'" class="language"
              >{{ part.code.language || '代码块' }} · 复制</span
            >
            <code>{{ part.text }}</code> </button
          ><span
            v-else
            :class="part.styles"
            :title="part.link"
            :tabindex="part.styles.includes('spoiler') ? 0 : undefined"
            >{{ part.text }}</span
          >
        </template>
      </div>
    </div>
  </ElDialog>
</template>

<style scoped lang="less">
.tg-caption-trigger,
.tg-caption-preview button {
  cursor: pointer;
  font: inherit;
  color: var(--el-color-primary);
  background: transparent;
  padding: 0;
  border: 0;
  text-align: left;
}
.tg-caption-trigger {
  display: block;
  width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  &:hover {
    text-decoration: underline;
  }
}
.tg-caption-preview {
  header {
    margin-bottom: 8px;
    font-size: 12px;
    color: var(--el-text-color-secondary);
  }
  .source-text {
    max-height: min(360px, 44vh);
    overflow: auto;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    line-height: 1.65;
    user-select: text;
  }
  .bold {
    font-weight: bold;
  }
  .italic {
    font-style: italic;
  }
  .underline,
  .text_link {
    text-decoration: underline;
  }
  .text_link {
    cursor: help;
  }
  .strikethrough {
    text-decoration: line-through;
  }
  .underline.strikethrough {
    text-decoration: underline line-through;
  }
  .spoiler:not(:focus, :hover) {
    color: transparent;
    background: var(--el-text-color-secondary);
    border-radius: 3px;
  }
  .blockquote,
  .expandable_blockquote {
    background: var(--el-color-primary-light-9);
    color: var(--el-text-color-regular);
  }
  button {
    background: var(--el-fill-color);
    border-radius: 4px;
    padding: 1px 4px;
    white-space: inherit;
    max-width: 100%;
    overflow-wrap: anywhere;
    user-select: text;
    &:hover {
      background: var(--el-color-primary-light-9);
    }
  }
  .pre {
    width: 100%;
    padding: 8px 10px;
    color: var(--el-text-color-primary);
  }
  .language {
    display: block;
    margin-bottom: 4px;
    font-size: 12px;
    color: var(--el-color-primary);
  }
}
</style>
