import { defineStore } from 'pinia'
import { constantRouterMap } from '@/router'
import { generateRoutesByServer, flatMultiLevelRoutes, pathResolve } from '@/utils/routerHelper'
import { store } from '../index'
import { cloneDeep } from 'lodash-es'
import { role_permission_list } from '@/api/roleapi'

const toolIcons = new Map([
  ['/tg-download/account-settings', 'vi-tdesign:user'],
  ['/tg-download/download', 'vi-tdesign:download'],
  ['/tg-download/download-templates', 'vi-tdesign:template']
])

// Keep the layout route for bookmarks and redirects. Only the navigation is flat.
function menuEntries(section: AppRouteRecordRaw): AppRouteRecordRaw[] {
  if (section.path !== '/tg-download') return [section]
  if (section.meta?.hidden) return []
  return (section.children || [])
    .filter((child) => !child.meta?.hidden)
    .map((child) => {
      const path = pathResolve(section.path, child.path)
      const icon = toolIcons.get(path)
      if (icon) child.meta = { ...child.meta, icon }
      return { ...child, path, meta: { ...child.meta, alwaysShow: false } }
    })
}

export interface PermissionState {
  routers: AppRouteRecordRaw[]
  addRouters: AppRouteRecordRaw[]
  isAddRouters: boolean
  menuTabRouters: AppRouteRecordRaw[]
  permissions: string[]
}

export const usePermissionStore = defineStore('permission', {
  state: (): PermissionState => ({
    routers: [],
    addRouters: [],
    isAddRouters: false,
    menuTabRouters: [],
    permissions: []
  }),
  getters: {
    getPermissions(): string[] {
      return this.permissions
    },
    getRouters(): AppRouteRecordRaw[] {
      return this.routers
    },
    getAddRouters(): AppRouteRecordRaw[] {
      return flatMultiLevelRoutes(cloneDeep(this.addRouters))
    },
    getIsAddRouters(): boolean {
      return this.isAddRouters
    },
    getMenuTabRouters(): AppRouteRecordRaw[] {
      return this.menuTabRouters
    }
  },
  actions: {
    setPermissions(permissions: string[]) {
      this.permissions = permissions
    },
    async refersh_permission() {
      const res = await role_permission_list()
      if (res) {
        const permissions = res.data || []
        this.setPermissions(permissions)
      }
    },
    generateRoutes(routers: AppCustomRouteRecordRaw[]) {
      // Old installations may still have scaffold menus in cached routes.
      const productRoutes = routers.filter((route) =>
        ['/dashboard', '/tg-download'].includes(route.path)
      )
      const routerMap = generateRoutesByServer(productRoutes)
      this.menuTabRouters = []
      // A role may have only the workplace or a single TG tool. Never redirect to an ungranted child.
      for (const section of routerMap) {
        const visible = (section.children || [])
          .filter((child) => !child.meta?.hidden)
          .map((child) => pathResolve(section.path, child.path))
        if (!visible.some((path) => path === section.redirect)) section.redirect = visible[0]
      }
      const dashboard = routerMap.find((route) => route.path === '/dashboard')
      const landing =
        dashboard?.redirect || routerMap.find((route) => route.redirect)?.redirect || '/404'
      for (const section of routerMap) section.redirect ||= landing

      // Root redirects to /dashboard even when this role has only TG tools.
      const redirects: AppRouteRecordRaw[] = []
      if (!dashboard) {
        redirects.push({
          path: '/dashboard',
          name: 'DashboardRedirect',
          redirect: landing,
          meta: { hidden: true, breadcrumb: false }
        })
      }
      // 动态路由，404一定要放到最后面
      this.addRouters = routerMap.concat(redirects, [
        {
          path: '/:section(authorization|motion|tools|test)/:pathMatch(.*)*',
          redirect: landing,
          name: 'LegacyAdminRedirect',
          meta: { hidden: true, breadcrumb: false }
        },
        {
          path: '/:path(.*)*',
          redirect: '/404',
          name: '404Page',
          meta: {
            hidden: true,
            breadcrumb: false
          }
        }
      ])
      // 渲染菜单的所有路由
      this.routers = cloneDeep(constantRouterMap).concat(routerMap.flatMap(menuEntries))
    },
    setIsAddRouters(state: boolean): void {
      this.isAddRouters = state
    },
    setMenuTabRouters(routers: AppRouteRecordRaw[]): void {
      this.menuTabRouters = routers
    }
  },
  persist: {
    pick: ['routers', 'addRouters', 'menuTabRouters', 'permissions']
  }
})

export const usePermissionStoreWithOut = () => {
  return usePermissionStore(store)
}
