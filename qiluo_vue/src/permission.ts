import router from './router'
import { loginLocation } from './router/login'
import type { RouteRecordRaw } from 'vue-router'
import { useTitle } from '@/hooks/web/useTitle'
import { useNProgress } from '@/hooks/web/useNProgress'
import { usePermissionStoreWithOut } from '@/store/modules/permission'
import { usePageLoading } from '@/hooks/web/usePageLoading'
import { NO_REDIRECT_WHITE_LIST } from '@/constants'
import { userToken, useUserStoreWithOut } from '@/store/modules/user'

const { start, done } = useNProgress()
const { loadStart, loadDone } = usePageLoading()
const STATIC_ROUTE_COUNT = router.getRoutes().length

router.beforeEach(async (to) => {
  start()
  loadStart()
  const userStore = useUserStoreWithOut()
  const permissionStore = usePermissionStoreWithOut()
  if (!userToken().valid) {
    if (userStore.getUserInfo || userStore.getTokenInfo || permissionStore.addRouters.length) {
      userStore.clearSession()
    }
    return NO_REDIRECT_WHITE_LIST.includes(to.path) || loginLocation(to.fullPath)
  }
  if (to.path === '/login') return { path: '/', replace: true }

  // A reload discards the router's in-memory records, even if the menu is still cached.
  if (permissionStore.getIsAddRouters && router.getRoutes().length > STATIC_ROUTE_COUNT) return true
  permissionStore.setIsAddRouters(false)

  try {
    await userStore.refersh_router()
  } catch {
    // A transient menu failure may use the cached menu only while the session is valid.
  }
  if (!userToken().valid) {
    userStore.clearSession()
    return loginLocation(to.fullPath)
  }

  permissionStore.generateRoutes(userStore.getRoleRouters || [])
  permissionStore.getAddRouters.forEach((route) => {
    router.addRoute(route as unknown as RouteRecordRaw)
  })
  permissionStore.setIsAddRouters(true)
  // Resolve the target again with the newly installed routes, preserving query and hash.
  return { path: to.path, query: to.query, hash: to.hash, replace: true }
})

router.afterEach((to) => {
  useTitle(to?.meta?.title as string)
  done()
  loadDone()
})
