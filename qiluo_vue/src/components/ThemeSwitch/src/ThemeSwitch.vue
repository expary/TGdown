<script setup lang="ts">
import { computed } from 'vue'
import { useAppStore } from '@/store/modules/app'
import { ElSwitch, ElTooltip } from 'element-plus'
import { useIcon } from '@/hooks/web/useIcon'
import { useDesign } from '@/hooks/web/useDesign'
import { useI18n } from '@/hooks/web/useI18n'

const { getPrefixCls } = useDesign()

const emit = defineEmits(['change'])

const prefixCls = getPrefixCls('theme-switch')

const Sun = useIcon({ icon: 'vi-emojione-monotone:sun', color: '#fde047' })

const CrescentMoon = useIcon({ icon: 'vi-emojione-monotone:crescent-moon', color: '#fde047' })

const appStore = useAppStore()
const { t } = useI18n()

const isDark = computed({
  get: () => appStore.getIsDark,
  set: (value: boolean) => {
    appStore.setIsDark(value)
    emit('change', value)
  }
})

const label = computed(() => t(isDark.value ? 'common.switchToLight' : 'common.switchToDark'))
</script>

<template>
  <ElTooltip :content="label">
    <ElSwitch
      :class="prefixCls"
      v-model="isDark"
      :aria-label="label"
      inline-prompt
      :active-icon="Sun"
      :inactive-icon="CrescentMoon"
    />
  </ElTooltip>
</template>

<style lang="less" scoped>
.el-switch {
  --el-switch-off-color: #334155;
}
:deep(.el-switch__core .el-switch__inner .is-icon) {
  overflow: visible;
}
</style>
