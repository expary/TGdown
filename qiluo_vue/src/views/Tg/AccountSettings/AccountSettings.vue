<script setup lang="ts">
import { computed, defineAsyncComponent, ref } from 'vue'
import { useRoute } from 'vue-router'
import { ElSkeleton, ElTabPane, ElTabs } from 'element-plus'

const route = useRoute()
const activeTab = ref(
  route.query.tab === 'account' || route.query.tab === 'bot' ? route.query.tab : 'app'
)

const panels = {
  app: defineAsyncComponent({
    loader: () => import('@/views/Tg/AppConfig/AppConfig.vue'),
    loadingComponent: ElSkeleton
  }),
  account: defineAsyncComponent({
    loader: () => import('@/views/Tg/TgUser/TgUser.vue'),
    loadingComponent: ElSkeleton
  }),
  bot: defineAsyncComponent({
    loader: () => import('@/views/Tg/TgBot/TgBot.vue'),
    loadingComponent: ElSkeleton
  }),
  proxy: defineAsyncComponent({
    loader: () => import('@/views/Tg/Proxy/Proxy.vue'),
    loadingComponent: ElSkeleton
  })
}

const activePanel = computed(() => panels[activeTab.value as keyof typeof panels])
</script>

<template>
  <div class="tg-account-settings">
    <nav class="tg-account-settings__navigation" aria-label="账号与连接设置">
      <span class="tg-account-settings__label">账号与连接</span>
      <ElTabs v-model="activeTab" class="tg-account-settings__tabs">
        <ElTabPane name="app" label="应用设置" />
        <ElTabPane name="account" label="TG 账号" />
        <ElTabPane name="bot" label="机器人" />
        <ElTabPane name="proxy" label="代理设置" />
      </ElTabs>
    </nav>
    <div class="tg-account-settings__panel">
      <component :is="activePanel" />
    </div>
  </div>
</template>

<style scoped lang="less">
.tg-account-settings {
  min-width: 0;
}

.tg-account-settings__navigation {
  display: flex;
  align-items: center;
  gap: 24px;
  padding: 0 20px;
  margin-bottom: 20px;
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 12px;
  background: var(--el-bg-color);
}

.tg-account-settings__label {
  flex-shrink: 0;
  color: var(--el-text-color-secondary);
  font-size: 13px;
}

.tg-account-settings__tabs {
  flex: 1;
  min-width: 0;

  :deep(.el-tabs__header) {
    margin: 0;
  }

  :deep(.el-tabs__nav-wrap::after) {
    display: none;
  }

  :deep(.el-tabs__item) {
    height: 52px;
  }

  :deep(.el-tabs__content) {
    display: none;
  }
}

.tg-account-settings__panel {
  min-width: 0;
}

@media (max-width: 600px) {
  .tg-account-settings__navigation {
    padding: 0 12px;
    margin-bottom: 12px;
  }

  .tg-account-settings__label {
    display: none;
  }

  .tg-account-settings__tabs :deep(.el-tabs__item) {
    padding: 0 12px;
    font-size: 13px;
  }
}
</style>
