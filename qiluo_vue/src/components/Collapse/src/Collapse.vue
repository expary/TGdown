<script setup lang="ts">
import { computed, unref } from 'vue'
import { useAppStore } from '@/store/modules/app'
import { propTypes } from '@/utils/propTypes'
import { useDesign } from '@/hooks/web/useDesign'
import { useI18n } from '@/hooks/web/useI18n'

const { getPrefixCls } = useDesign()

const prefixCls = getPrefixCls('collapse')

defineProps({
  color: propTypes.string.def('')
})

const appStore = useAppStore()

const collapse = computed(() => appStore.getCollapse)
const { t } = useI18n()
const label = computed(() => t(collapse.value ? 'common.expandMenu' : 'common.collapseMenu'))

const toggleCollapse = () => {
  const collapsed = unref(collapse)
  appStore.setCollapse(!collapsed)
}
</script>

<template>
  <button
    type="button"
    :class="prefixCls"
    :aria-label="label"
    :title="label"
    :aria-expanded="!collapse"
    aria-controls="v-menu"
    @click="toggleCollapse"
  >
    <Icon
      :size="18"
      :icon="collapse ? 'vi-ant-design:menu-unfold-outlined' : 'vi-ant-design:menu-fold-outlined'"
      :color="color"
      class="cursor-pointer"
    />
  </button>
</template>

<style scoped>
button {
  min-width: 40px;
  color: inherit;
  background: transparent;
  border: 0;
  cursor: pointer;
}

button:focus-visible {
  outline: 2px solid var(--el-color-primary);
  outline-offset: -2px;
}
</style>
