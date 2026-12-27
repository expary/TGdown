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
    <div>
      <ElInput v-model="rules.filename_template" placeholder="{date}_{index}_{original_filename}" />
      <span class="tg-template__hint">按实际格式补全或纠正扩展名，模板中可省略后缀</span>
    </div>
  </div>
  <div class="tg-template__field">
    <span>视频处理</span>
    <ElSelect v-model="rules.video_mode" aria-label="视频处理">
      <ElOption v-if="rules.publish_mode !== 'none'" label="兼容播放（推荐）" value="compatible" />
      <ElOption label="保留原视频" value="original" />
      <ElOption label="重新封装（不转码）" value="remux" />
      <ElOption label="转码为 MP4" value="transcode" />
    </ElSelect>
  </div>
  <div v-if="rules.video_mode === 'transcode'" class="tg-template__field">
    <span>视频最大宽度</span>
    <div class="tg-template__inline-fields">
      <ElInputNumber
        v-model="rules.video_width"
        aria-label="视频最大宽度"
        :min="0"
        :precision="0"
      />
      <span class="tg-template__hint">像素，0 表示不限宽度</span>
    </div>
  </div>
  <div v-if="rules.video_mode === 'transcode'" class="tg-template__field">
    <span>视频质量（CRF）</span>
    <div class="tg-template__inline-fields">
      <ElInputNumber
        v-model="rules.video_crf"
        aria-label="视频质量"
        :min="0"
        :max="51"
        :precision="0"
      />
      <span class="tg-template__hint">0 至 51，数值越小画质越高</span>
    </div>
  </div>
  <div class="tg-template__field">
    <span>静态图片格式</span>
    <ElSelect v-model="rules.image_format" aria-label="静态图片格式">
      <ElOption label="保留原图片" value="original" />
      <ElOption label="JPEG" value="jpg" />
      <ElOption label="PNG" value="png" />
      <ElOption label="WebP" value="webp" />
    </ElSelect>
  </div>
  <div v-if="rules.image_format !== 'original'" class="tg-template__field">
    <span>图片最大宽度</span>
    <div class="tg-template__inline-fields">
      <ElInputNumber
        v-model="rules.image_max_width"
        aria-label="图片最大宽度"
        :min="0"
        :precision="0"
      />
      <span class="tg-template__hint">像素，0 表示不限宽度</span>
    </div>
  </div>
  <div v-if="rules.image_format === 'jpg'" class="tg-template__field">
    <span>JPEG 质量</span>
    <ElInputNumber
      v-model="rules.image_quality"
      aria-label="JPEG 质量"
      :min="1"
      :max="100"
      :precision="0"
    />
  </div>
  <div class="tg-template__field">
    <span>校验和</span>
    <div>
      <ElSelect v-model="rules.checksum_mode" aria-label="校验和">
        <ElOption label="不计算校验和" value="none" />
        <ElOption label="计算 MD5" value="md5" />
        <ElOption label="计算 SHA-256" value="sha256" />
      </ElSelect>
      <div class="tg-template__hint">校验和只用于检查文件。旧模板的哈希修改选项已停用。</div>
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
