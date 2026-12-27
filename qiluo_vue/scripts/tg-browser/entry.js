// Only loaded by the isolated Vite browser tests. No live API is used.
import '@/plugins/unocss'
import '@/styles/index.less'
import { createApp, h, ref } from 'vue'
import { setupStore } from '@/store'
import { useUserStoreWithOut } from '@/store/modules/user'
import { setupElementPlus } from '@/plugins/elementPlus'
import { setupGlobCom } from '@/components'
import { setupI18n } from '@/plugins/vueI18n'
import router from '@/router'
import 'element-plus/dist/index.css'

if (import.meta.env.VITE_TG_BROWSER_TEST !== 'true') {
  throw new Error('Run the TG browser test using scripts/tg-browser/run.cjs')
}

const modules = {
  proxy: () => import('@/views/Tg/Proxy/Proxy.vue'),
  app: () => import('@/views/Tg/AppConfig/AppConfig.vue'),
  login: () => import('@/views/Tg/TgUser/components/LoginDialog.vue'),
  groups: () => import('@/views/Tg/TgUser/components/GroupsDialog.vue'),
  download: () => import('@/views/Tg/Download/Download.vue'),
  templates: () => import('@/views/Tg/DownloadTemplates/DownloadTemplates.vue'),
  bots: () => import('@/views/Tg/TgBot/components/BotChats.vue'),
  botAccounts: () => import('@/views/Tg/TgBot/TgBot.vue'),
  accounts: () => import('@/views/Tg/TgUser/TgUser.vue')
}
const name = new URLSearchParams(location.search).get('component') || 'proxy'
const component = (await modules[name]()).default
const exposed = ref()
const app = createApp({ setup: () => () => h(component, { ref: exposed }) })
setupStore(app)
useUserStoreWithOut().setUserToken({
  token: 'mock',
  token_type: 'Bearer',
  exp: Date.now() / 1000 + 864000
})
await setupI18n(app)
setupElementPlus(app)
setupGlobCom(app)
app.use(router)
app.mount('#app')
window.auditOpen = (...args) => exposed.value.open(...args)
window.auditReady = true
