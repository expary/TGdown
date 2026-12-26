import { defineStore } from 'pinia'
import { store } from '../index'
import { UserLoginType, UserTokenType, UserInfoType } from '@/api/login/types'
import { ElMessageBox } from 'element-plus'
import { useI18n } from '@/hooks/web/useI18n'
import { useTagsViewStore } from './tagsView'
import { usePermissionStore } from './permission'
import { useLockStore } from './lock'
import router, { resetRouter } from '@/router'
import { loginLocation } from '@/router/login'
import { GetAdminRole } from '@/api/login'
import { PutRefershToken, GetLoginOut } from '@/api/user'
interface UserState {
  userToken?: UserTokenType
  roleRouters?: AppCustomRouteRecordRaw[]
  rememberMe: boolean
  loginInfo?: UserLoginType
  userInfo?: UserInfoType
  refershtoken: boolean
}

export const useUserStore = defineStore('user', {
  state: (): UserState => {
    return {
      userToken: undefined,
      roleRouters: undefined,
      // 记住我
      rememberMe: true,
      loginInfo: undefined,
      userInfo: undefined,
      refershtoken: false
    }
  },
  getters: {
    getTokenInfo(): UserTokenType | undefined {
      return this.userToken
    },
    getTokenType(): string {
      if (this.userToken) {
        return this.userToken.token_type
      }
      return ''
    },
    getToken(): string {
      if (this.userToken) {
        return this.userToken.token
      }
      return ''
    },
    getUserInfo(): UserInfoType | undefined {
      return this.userInfo
    },
    getUserAvatar(): string | undefined {
      // Upload and login can both return the server's localhost URL. Use the site's
      // /static mount for stored avatars, including URLs cached before this fix.
      const avatar = this.userInfo?.avatar?.trim()
      return (
        avatar?.replace(/^(?:https?:\/\/[^/]+)?\/*static\/avatar\//i, '/static/avatar/') ||
        undefined
      )
    },
    getRoleRouters(): AppCustomRouteRecordRaw[] | undefined {
      return this.roleRouters
    },
    getRememberMe(): boolean {
      return this.rememberMe
    },
    getLoginInfo(): UserLoginType | undefined {
      return this.loginInfo
    }
  },
  actions: {
    setUserToken(userToken?: UserTokenType) {
      this.userToken = userToken
    },
    setUserInfo(userInfo?: UserInfoType) {
      this.userInfo = userInfo
    },
    setUserAvatar(avatar: string) {
      if (this.userInfo) this.userInfo.avatar = avatar
    },
    setRoleRouters(roleRouters: AppCustomRouteRecordRaw[]) {
      this.roleRouters = roleRouters
    },
    logoutConfirm() {
      const { t } = useI18n()
      ElMessageBox.confirm(t('common.loginOutMessage'), t('common.reminder'), {
        confirmButtonText: t('common.ok'),
        cancelButtonText: t('common.cancel'),
        type: 'warning'
      })
        .then(async () => {
          const res = await GetLoginOut().catch(() => {})
          if (res) {
            this.reset()
          }
        })
        .catch(() => {})
    },
    clearSession() {
      this.$patch({
        userToken: undefined,
        userInfo: undefined,
        roleRouters: [],
        refershtoken: false
      })
      useTagsViewStore().$reset()
      usePermissionStore().$reset()
      useLockStore().resetLockInfo()
      resetRouter()
    },
    reset() {
      this.clearSession()
      return router.replace('/login')
    },
    logout() {
      const current = router.currentRoute.value
      this.clearSession()
      // During initial navigation the guard still owns the pending destination.
      if (current.matched.length && current.path !== '/login') {
        return router.replace(loginLocation(current.fullPath))
      }
    },
    setRememberMe(rememberMe: boolean) {
      this.rememberMe = rememberMe
    },
    setLoginInfo(loginInfo: UserLoginType | undefined) {
      this.loginInfo = loginInfo
    },
    async refersh_router() {
      const user = this.userInfo
      const res = await GetAdminRole()
      if (user && this.userInfo === user) this.setRoleRouters(res.data || [])
    },
    async freshToken() {
      const token = this.getToken
      this.refershtoken = true
      try {
        const res = await PutRefershToken()
        if (this.getToken === token) this.setUserToken(res.data)
      } finally {
        this.refershtoken = false
      }
    }
  },
  persist: { omit: ['refershtoken', 'loginInfo.password'] }
})

export const useUserStoreWithOut = () => {
  return useUserStore(store)
}

// Read the clock on each navigation, even when the persisted state has not changed.
export const userToken = () => {
  const userStore = useUserStoreWithOut()
  const token = userStore.getTokenInfo
  const remaining = (token?.exp ?? 0) - Date.now() / 1000
  const valid =
    !!userStore.getUserInfo &&
    typeof token?.token === 'string' &&
    !!token.token.trim() &&
    Number.isFinite(token.exp) &&
    remaining > 0
  return {
    isExpiredSoon: valid && remaining < 86400,
    valid,
    refershtoken: userStore.refershtoken
  }
}
