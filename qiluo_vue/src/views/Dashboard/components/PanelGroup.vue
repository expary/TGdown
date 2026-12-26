<script setup lang="ts">
import { computed } from 'vue'
import { ElCard, ElCol, ElRow, ElSkeleton } from 'element-plus'
import { CountTo } from '@/components/CountTo'
import { useDesign } from '@/hooks/web/useDesign'
import { useI18n } from '@/hooks/web/useI18n'

const props = defineProps<{
  personal?: number
  bots?: number
  tasks?: number
  templates?: number
  loading: boolean
}>()

const { t } = useI18n()
const { getPrefixCls } = useDesign()
const prefixCls = getPrefixCls('panel')

const panels = computed(() => [
  {
    label: t('analysis.telegramAccounts'),
    value: props.personal,
    icon: 'vi-tdesign:user',
    color: 'accounts'
  },
  {
    label: t('analysis.botAccounts'),
    value: props.bots,
    icon: 'vi-tdesign:robot',
    color: 'bots'
  },
  {
    label: t('analysis.downloadTasks'),
    value: props.tasks,
    icon: 'vi-tdesign:download',
    color: 'tasks'
  },
  {
    label: t('analysis.downloadTemplates'),
    value: props.templates,
    icon: 'vi-tdesign:template',
    color: 'templates'
  }
])
</script>

<template>
  <ElRow :gutter="20" justify="space-between" :class="prefixCls">
    <ElCol v-for="panel in panels" :key="panel.color" :lg="6" :span="12">
      <ElCard shadow="hover" class="mb-20px">
        <ElSkeleton :loading="loading && panel.value == null" animated :rows="2">
          <div :class="`${prefixCls}__item flex justify-between`">
            <div
              :class="`${prefixCls}__item--icon ${prefixCls}__item--${panel.color} p-16px inline-block rounded-6px`"
            >
              <Icon :icon="panel.icon" :size="40" />
            </div>
            <div class="flex flex-col justify-between">
              <div
                :class="`${prefixCls}__item--text text-16px text-[var(--el-text-color-regular)] text-right`"
              >
                {{ panel.label }}
              </div>
              <CountTo
                v-if="panel.value != null"
                class="text-20px font-700 text-right"
                :start-val="0"
                :end-val="panel.value"
                :duration="650"
              />
              <span
                v-else
                class="text-right text-20px text-[var(--el-text-color-secondary)]"
                :aria-label="t('workplace.dataUnavailable')"
                >—</span
              >
            </div>
          </div>
        </ElSkeleton>
      </ElCard>
    </ElCol>
  </ElRow>
</template>

<style lang="less" scoped>
@prefix-cls: ~'@{adminNamespace}-panel';

.@{prefix-cls} {
  @media (max-width: 540px) {
    :deep(.el-card__body) {
      padding: 12px;
    }
    .@{prefix-cls}__item {
      position: relative;
      flex-direction: column;
      align-items: flex-end;
      min-height: 66px;
      &--icon {
        position: absolute;
        bottom: 0;
        left: 0;
        padding: 2px;
        :deep(.@{adminNamespace}-icon) {
          font-size: 24px !important;
        }
      }
      &--text {
        min-height: 32px;
        margin-bottom: 10px;
        line-height: 16px;
        font-size: 14px;
      }
    }
  }
  &__item {
    &--accounts {
      color: #409eff;
    }

    &--bots {
      color: #8b5cf6;
    }

    &--tasks {
      color: #f59e0b;
    }

    &--templates {
      color: #10b981;
    }

    &:hover {
      :deep(.@{adminNamespace}-icon) {
        color: #fff !important;
      }

      .@{prefix-cls}__item--icon {
        transition: all 0.38s ease-out;
      }

      .@{prefix-cls}__item--accounts {
        background: #409eff;
      }

      .@{prefix-cls}__item--bots {
        background: #8b5cf6;
      }

      .@{prefix-cls}__item--tasks {
        background: #f59e0b;
      }

      .@{prefix-cls}__item--templates {
        background: #10b981;
      }
    }
  }
}
</style>
