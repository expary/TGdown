<script setup lang="ts">
import { LoginForm } from './components'
import DownloadScene from './components/DownloadScene.vue'
import { ThemeSwitch } from '@/components/ThemeSwitch'
import { LocaleDropdown } from '@/components/LocaleDropdown'
import { useI18n } from '@/hooks/web/useI18n'
import { getCssVar, underlineToHump } from '@/utils'
import { useAppStore } from '@/store/modules/app'
import { useDesign } from '@/hooks/web/useDesign'
import { ElScrollbar } from 'element-plus'

const { getPrefixCls } = useDesign()
const prefixCls = getPrefixCls('login')
const appStore = useAppStore()
const { t } = useI18n()

const themeChange = () => {
  const color = getCssVar('--el-bg-color')
  appStore.setMenuTheme(color)
  appStore.setHeaderTheme(color)
}
</script>

<template>
  <ElScrollbar :class="prefixCls">
    <div class="login-layout">
      <header class="login-header">
        <div class="flex items-center gap-10px text-20px font-bold">
          <img src="/telegram.svg" alt="" width="36" height="36" />
          {{ underlineToHump(appStore.getTitle) }}
        </div>
        <div class="flex items-center gap-16px">
          <ThemeSwitch @change="themeChange" />
          <LocaleDropdown />
        </div>
      </header>
      <section :class="prefixCls + '__left'">
        <DownloadScene />
        <h1>{{ t('login.welcome') }}</h1>
        <p>{{ t('login.message') }}</p>
      </section>
      <main class="login-main">
        <LoginForm class="login-form" />
      </main>
    </div>
  </ElScrollbar>
</template>

<style lang="less" scoped>
@prefix-cls: ~'@{adminNamespace}-login';

.login-layout {
  position: relative;
  display: flex;
  min-height: 100vh;
  min-height: 100dvh;
  font-family:
    system-ui,
    -apple-system,
    'Segoe UI',
    'PingFang SC',
    'Microsoft YaHei',
    sans-serif;
  color: var(--el-text-color-primary);
  background: #f6f9fe;
}

.login-header {
  position: absolute;
  z-index: 1;
  display: flex;
  padding: 28px 36px;
  inset: 0 0 auto;
  align-items: center;
  justify-content: space-between;
}

.@{prefix-cls}__left,
.login-main {
  display: flex;
  min-width: 0;
  padding: 80px 32px;
  box-sizing: border-box;
  flex: 1 1 50%;
  flex-direction: column;
  align-items: center;
  justify-content: center;
}

.@{prefix-cls}__left {
  padding: 72px 0 104px;
  color: #fff;
  text-align: center;
  background:
    url('@/assets/imgs/network-city.svg') center bottom / 100% 100% no-repeat,
    radial-gradient(ellipse at 50% 47%, #094899 0%, #0a2b60 38%, transparent 74%),
    linear-gradient(#020c24, #061c45 65%, #1043a5);

  .download-scene {
    width: min(96%, 81vh, 840px);
  }

  h1 {
    margin: 12px 0 0;
    font-size: clamp(28px, 2.3vw, 40px);
    font-weight: 600;
    line-height: 1.4;
  }

  p {
    max-width: 74%;
    margin: 10px 0 0;
    text-wrap: balance;
    font-size: 16px;
    line-height: 1.6;
    color: #d0e7ff;
    text-shadow: 0 1px 5px #001e59;
  }
}

.login-form {
  --el-color-primary: #2367d4;
  --el-text-color-placeholder: #697a92;

  width: 100%;
  max-width: 500px;
  padding: 32px 32px 20px;
  background: var(--el-bg-color);
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 20px;
  box-shadow: 0 12px 48px rgb(21 52 104 / 7%);
  box-sizing: border-box;

  :deep(.el-button--primary) {
    --el-button-bg-color: #2367d4;
    --el-button-border-color: #2367d4;
    --el-button-hover-bg-color: #1959c0;
    --el-button-hover-border-color: #1959c0;
  }

  :deep(h2) {
    margin: 4px 0 12px;
  }

  :deep(.el-input__wrapper),
  :deep(.el-button) {
    border-radius: 8px;
  }
}

.dark .login-layout {
  background: #0c182c;

  .login-form {
    --el-color-primary: #79baff;
    --el-text-color-placeholder: #98abc4;

    background: #1b2941;
    border-color: #2a3d58;
  }

  :deep(.el-input__wrapper) {
    --el-input-border-color: #354962;

    background: #122036;
  }
}

.login-header > :first-child {
  color: #fff;
}

@media (width < 1024px) and ((width < 640px) or (height >= 540px)) {
  .login-layout {
    flex-direction: column;
  }

  .login-header {
    padding: 18px 20px;

    :deep(.v-locale-dropdown) {
      color: #fff;
    }
  }

  .@{prefix-cls}__left {
    padding: 54px 0 52px;
    flex: none;

    .download-scene {
      width: min(100%, 46vh, 460px);
    }

    h1,
    p {
      display: none;
    }
  }

  .login-main {
    padding: 0 16px 24px;
    margin-top: -36px;
    flex: none;
    justify-content: flex-start;
  }

  .login-form {
    padding: 24px clamp(18px, 6vw, 40px) 12px;
  }
}

@media (width < 1024px) and (height < 740px) {
  .login-header {
    padding: 10px 16px;

    img {
      width: 30px;
      height: 30px;
    }
  }

  .login-form {
    padding: 16px 18px;

    :deep(h2) {
      margin: 0;
      font-size: 20px;
    }

    :deep(.el-col:first-child .el-form-item),
    :deep(.el-col:nth-last-child(2) .el-form-item) {
      margin-bottom: 10px;
    }

    :deep(.el-col:last-child .el-form-item) {
      margin-bottom: 0;
    }
  }

  .@{prefix-cls}__left {
    padding: 42px 0 34px;

    .download-scene {
      width: min(96%, 420px);
      max-height: max(132px, calc(100vh - 420px));
    }
  }

  .login-main {
    padding-bottom: 12px;
    margin-top: -24px;
  }
}

@media (640px <= width < 1024px) and (height < 540px) {
  .@{prefix-cls}__left {
    padding: 46px 0;

    .download-scene {
      width: min(92%, 91vh);
      max-height: none;
    }

    h1,
    p {
      display: none;
    }
  }

  .login-main {
    padding: 50px 12px 10px;
    margin: 0;
  }
}

@media (640px <= width < 1024px) and (height < 420px) {
  .login-form :deep(.el-col:first-child) {
    display: none;
  }
}
</style>
