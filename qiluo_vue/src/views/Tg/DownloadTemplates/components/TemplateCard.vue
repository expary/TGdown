<script setup lang="ts">
import { ElTag } from 'element-plus'
import type { TgDownloadTemplate } from '@/api/tgdownload'
import { BaseButton } from '@/components/Button'
import { Icon } from '@/components/Icon'
import { dailyLimit, modeLabel, rangeLabel } from '../../task-mode'
import { coverSummary } from '../rules'

defineProps<{
  item: TgDownloadTemplate
  media: string
  deleting: boolean
}>()

defineEmits<{
  edit: []
  copy: []
  delete: []
}>()
</script>

<template>
  <article class="tg-template-card" :aria-label="item.name">
    <div class="tg-template-card__identity">
      <h2>{{ item.name }}</h2>
      <ElTag size="small">{{ modeLabel(item.rules) }}</ElTag>
    </div>
    <p v-if="item.unavailable_reason" role="alert" class="tg-template-card__remark">{{
      item.unavailable_reason
    }}</p>
    <p v-if="item.remark" class="tg-template-card__remark">{{ item.remark }}</p>
    <dl class="tg-template-card__rules">
      <div>
        <dt>消息范围</dt>
        <dd
          >{{ rangeLabel(item.rules, item.initial_limit)
          }}<template v-if="dailyLimit(item.rules)">
            · 每日 {{ dailyLimit(item.rules) }} 条</template
          ></dd
        >
      </div>
      <div>
        <dt>媒体类型</dt>
        <dd>{{ media }}</dd>
      </div>
      <div>
        <dt>顺序</dt>
        <dd>{{ item.order === 'asc' ? '旧到新' : '新到旧' }}</dd>
      </div>
      <div>
        <dt>标题关键词</dt>
        <dd>{{ item.caption_keywords.join('、') || '不限' }}</dd>
      </div>
      <div v-if="item.rules?.publish_mode === 'cover_reply'" class="tg-template-card__cover">
        <dt>封面设置</dt>
        <dd>{{ coverSummary(item.rules) }}</dd>
      </div>
    </dl>
    <div class="tg-template-card__actions">
      <BaseButton link type="primary" @click="$emit('edit')">
        <Icon icon="vi-ep:edit" aria-hidden="true" />
        <span>编辑</span>
      </BaseButton>
      <BaseButton link type="primary" @click="$emit('copy')">
        <Icon icon="vi-ep:copy-document" aria-hidden="true" />
        <span>复制</span>
      </BaseButton>
      <BaseButton link type="danger" :loading="deleting" @click="$emit('delete')">
        <Icon v-if="!deleting" icon="vi-ep:delete" aria-hidden="true" />
        <span>删除</span>
      </BaseButton>
    </div>
  </article>
</template>

<style scoped lang="less">
.tg-template-card {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  align-items: center;
  gap: 12px 16px;
  padding: 16px;
  border: 1px solid var(--el-border-color-light);
  border-radius: var(--el-border-radius-base);
  font-family: var(--el-font-family);
  font-size: 14px;
  line-height: 1.5;
  overflow-wrap: anywhere;
}

.tg-template-card__identity,
.tg-template-card__actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.tg-template-card__identity h2 {
  margin: 0;
  font-size: 16px;
  font-weight: 600;
  color: var(--el-text-color-primary);
}

.tg-template-card__remark {
  grid-column: 1 / -1;
  margin: -6px 0 0;
  color: var(--el-text-color-regular);
}

.tg-template-card__rules {
  display: grid;
  grid-column: 1 / -1;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px 16px;
  margin: 0;

  dt {
    color: var(--el-text-color-secondary);
    font-size: 13px;
  }

  dd {
    margin: 4px 0 0;
    color: var(--el-text-color-primary);
  }
}

.tg-template-card__cover {
  grid-column: 1 / -1;
}

.tg-template-card__actions {
  justify-content: flex-end;
  padding-top: 10px;
  border-top: 1px solid var(--el-border-color-lighter);

  :deep(.el-button + .el-button) {
    margin-left: 0;
  }

  .el-icon + span {
    margin-left: 4px;
  }
}

@container (min-width: 540px) {
  .tg-template-card {
    grid-template-columns: minmax(0, 1fr) auto;
  }

  .tg-template-card__actions {
    grid-area: 1 / 2;
    padding-top: 0;
    border-top: 0;
  }

  .tg-template-card__rules {
    grid-template-columns: 1.7fr 1.25fr 0.8fr 1.2fr;
  }
}
</style>
