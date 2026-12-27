const assert = require('node:assert/strict')
const { readFileSync } = require('node:fs')
const { join } = require('node:path')
const { test } = require('node:test')
const ts = require('typescript')
const vue = require('vue')

// Run the actual dashboard modules against local fixtures without a browser or a TG session.
function loadModule(name, imports, globals = {}) {
  const source = readFileSync(join(__dirname, '../src', name + '.ts'), 'utf8')
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
  })
  const exports = {}
  const resolve = (id) => {
    assert.ok(Object.hasOwn(imports, id), 'Unexpected dashboard import ' + id)
    return imports[id]
  }
  new Function('require', 'exports', ...Object.keys(globals), outputText)(
    resolve,
    exports,
    ...Object.values(globals)
  )
  return exports
}

const flush = () => new Promise((resolve) => setImmediate(resolve))
const response = (list, total = list.length) => ({ data: { list, total } })

function mount(live = false, view = 'analysis') {
  const api = {
    GetTgAccountList: async () => response([]),
    GetTgTaskSummary: async () => response([]),
    GetTgDownloadTemplates: async () => response([])
  }
  const tg = loadModule('api/dashboard/tg', { '@/api/tgaccount': api, '@/api/tgaccount/names': loadModule('api/tgaccount/names', {}), '@/api/tgdownload': api })
  const hooks = {}
  const document = new EventTarget()
  document.hidden = false
  const timers = new Map()
  const delays = []
  const window = {
    setTimeout(fn, delay) {
      if (!live) assert.equal(delay, 15000)
      else assert([2000, 5000, 15000].includes(delay))
      delays.push(delay)
      timers.set(fn, fn)
      return fn
    },
    clearTimeout: (id) => timers.delete(id)
  }
  const { useTgDashboard, isActiveTask } = loadModule(
    'views/Dashboard/useTgDashboard',
    {
      vue: {
        ...vue,
        onMounted: (fn) => (hooks.mounted = fn),
        onActivated: (fn) => (hooks.activated = fn),
        onDeactivated: (fn) => (hooks.deactivated = fn),
        onBeforeUnmount: (fn) => (hooks.unmount = fn)
      },
      '@/api/dashboard/tg': tg,
      '@/hooks/web/useI18n': { useI18n: () => ({ t: (key, args) => args?.sources || key }) }
    },
    { document, window }
  )
  const tick = async () => {
    assert.equal(timers.size, 1)
    const [fn] = timers.keys()
    timers.delete(fn)
    await fn()
  }
  const hide = (value) => {
    document.hidden = value
    document.dispatchEvent(new Event('visibilitychange'))
  }
  return { api, hooks, state: useTgDashboard(live, view), isActiveTask, timers, delays, tick, hide }
}

test('reads filtered server totals, retains only display fields and limits template previews', async () => {
  const { api, hooks, state, timers } = mount()
  const calls = []
  api.GetTgAccountList = async (params) => {
    calls.push(params)
    if (params.account_type === 'bot') return response([])
    return response([{ id: '1', name: 'one', display_name: 'Local', phone: 'private' }], 521)
  }
  api.GetTgDownloadTemplates = async () =>
    response(
      Array.from({ length: 9 }, (_, id) => ({
        id,
        rules: { download_mode: 'monitor', backfill_mode: 'date', other: 'private' }
      }))
    )
  hooks.mounted()
  hooks.activated()
  await flush()
  assert.deepEqual(
    calls,
    ['tg', 'bot'].map((account_type) => ({ account_type, page_num: 1, page_size: 3 }))
  )
  assert.equal(state.personal.value.total, 521)
  assert.equal(state.personal.value.list[0].name, 'Local')
  assert.ok(!('phone' in state.personal.value.list[0]))
  assert.equal(state.bots.value.total, 0)
  assert.equal(state.templates.value.total, 9)
  assert.equal(state.templates.value.list.length, 5)
  assert.equal(state.templates.value.list[0].download_mode, 'monitor')
  assert.ok(!('rules' in state.templates.value.list[0]))
  assert.deepEqual(state.tasks.value, [])
  assert.equal(timers.size, 0)
  hooks.unmount()
})

test('distinguishes unavailable data from zero, keeps prior values and recovers independently', async () => {
  const { api, hooks, state } = mount()
  api.GetTgTaskSummary = async () => ({ data: { list: null } })
  hooks.mounted()
  await flush()
  assert.equal(state.tasks.value, undefined)
  assert.equal(state.error.value, 'analysis.downloadTasks')
  api.GetTgAccountList = async ({ account_type }) =>
    account_type === 'bot' ? response([], -1) : response([], 7)
  api.GetTgTaskSummary = async () => response([{ status: 'completed', downloaded_count: 12 }])
  await state.refresh()
  assert.equal(state.error.value, 'analysis.botAccounts')
  assert.equal(state.personal.value.total, 7)
  assert.equal(state.bots.value.total, 0)
  assert.equal(state.tasks.value[0].downloaded_count, 12)
  api.GetTgAccountList = async () => response([])
  await state.refresh()
  assert.equal(state.error.value, '')
  assert.equal(state.loading.value, false)
  hooks.unmount()
})

test('analysis adapts polling and keeps optional forward progress separate', async () => {
  const { api, hooks, state, timers, delays, tick, hide } = mount(true)
  const forward = { rules: { publish_mode: 'forward' }, downloaded_count: 3, status: 'running' }
  api.GetTgTaskSummary = async () => response([forward])
  hooks.mounted()
  await flush()
  assert.equal(delays.at(-1), 2000)
  assert.equal(state.tasks.value[0].forwarded_count, undefined)
  api.GetTgTaskSummary = async () =>
    response([{ ...forward, forwarded_count: 2, status: 'monitoring' }])
  await tick()
  assert.equal(delays.at(-1), 5000)
  assert.equal(state.tasks.value[0].forwarded_count, 2)
  api.GetTgTaskSummary = async () => response([])
  await tick()
  assert.equal(delays.at(-1), 15000)
  hide(true)
  assert.equal(timers.size, 0)
  hooks.unmount()
})

test('polls only active or queued tasks, pauses in the background and stops on failure or completion', async () => {
  const { api, hooks, state, timers, tick, hide, isActiveTask } = mount()
  let taskCalls = 0,
    templateCalls = 0
  let status = 'pending'
  api.GetTgTaskSummary = async () => {
    taskCalls++
    return response([{ status }])
  }
  api.GetTgDownloadTemplates = async () => {
    templateCalls++
    return response([])
  }
  hooks.mounted()
  await flush()
  assert.equal(isActiveTask(state.tasks.value[0]), false)
  status = 'monitoring'
  await tick()
  assert.equal(isActiveTask(state.tasks.value[0]), true)
  assert.equal(templateCalls, 1)
  hide(true)
  assert.equal(timers.size, 0)
  hide(false)
  await flush()
  assert.equal(taskCalls, 3)
  assert.equal(templateCalls, 2)
  status = 'completed'
  await tick()
  assert.equal(timers.size, 0)
  status = 'running'
  await state.refresh()
  api.GetTgTaskSummary = async () => {
    throw new Error('unavailable')
  }
  await tick()
  assert.equal(timers.size, 0)
  assert.equal(state.error.value, 'analysis.downloadTasks')
  assert.equal(state.tasks.value[0].status, 'running')
  hooks.unmount()
  hide(false)
  assert.equal(templateCalls, 3)
})

test('discards late responses after deactivation and cleans up timers on unmount', async () => {
  const { api, hooks, state, timers } = mount()
  let finish
  api.GetTgTaskSummary = () =>
    new Promise((resolve) => {
      finish = resolve
    })
  hooks.mounted()
  hooks.deactivated()
  api.GetTgTaskSummary = async () => response([{ task_id: 'new', status: 'running' }])
  hooks.activated()
  await flush()
  finish(response([{ task_id: 'old', status: 'error' }]))
  await flush()
  assert.equal(state.tasks.value[0].task_id, 'new')
  assert.equal(timers.size, 1)
  hooks.unmount()
  assert.equal(timers.size, 0)
})

test('registers only granted dashboard and TG menus, keeping a usable landing page for each role', async () => {
  const { usePermissionStore } = loadModule('store/modules/permission', {
    pinia: require('pinia'),
    '@/router': { constantRouterMap: [] },
    '@/utils/routerHelper': {
      generateRoutesByServer: (routes) => structuredClone(routes),
      pathResolve: (parent, child) => parent + '/' + child
    },
    '../index': {},
    'lodash-es': { cloneDeep: structuredClone },
    '@/api/roleapi': {}
  })
  const store = usePermissionStore(require('pinia').createPinia())
  const admin = { path: '/authorization', children: [{ path: 'department' }] }
  const dashboard = {
    path: '/dashboard',
    redirect: '/dashboard/analysis',
    children: [{ path: 'workplace' }]
  }
  const tg = {
    path: '/tg-download',
    children: [{ path: 'hidden', meta: { hidden: true } }, { path: 'download' }]
  }
  const redirect = (name) => store.addRouters.find((route) => route.name === name)?.redirect
  store.setMenuTabRouters([admin])
  store.generateRoutes([
    admin,
    dashboard,
    tg,
    { path: '/motion' },
    { path: '/tools' },
    { path: '/test' }
  ])
  assert.deepEqual(
    store.routers.map((route) => route.path),
    ['/dashboard', '/tg-download/download']
  )
  // The sidebar flattens visible tools, while the router retains their parent layout.
  assert.equal(
    store.addRouters.find((route) => route.path === '/tg-download')?.redirect,
    '/tg-download/download'
  )
  assert.equal(store.routers[1].meta.icon, 'vi-tdesign:download')
  assert.deepEqual(store.menuTabRouters, [])
  assert.equal(redirect('LegacyAdminRedirect'), '/dashboard/workplace')
  assert.equal(store.routers[0].redirect, '/dashboard/workplace')
  store.generateRoutes([admin, tg])
  assert.equal(redirect('DashboardRedirect'), '/tg-download/download')
  assert.equal(redirect('LegacyAdminRedirect'), '/tg-download/download')
  assert.equal(store.routers[0].path, '/tg-download/download')
  store.generateRoutes([admin])
  assert.deepEqual(store.routers, [])
  assert.equal(redirect('LegacyAdminRedirect'), '/404')
})


test('server totals are independent of previews and stale task samples recover', async () => {
  const { api, state, hooks, tick, delays } = mount(true)
  hooks.mounted()
  await flush()
  const totals = () => [state.personal.value.total, state.bots.value.total, state.taskTotal.value, state.templates.value.total]
  assert.deepEqual(totals(), [0, 0, 0, 0])
  api.GetTgAccountList = async ({account_type}) => response([{}, {}, {}], account_type === 'tg' ? 5 : 4)
  api.GetTgDownloadTemplates = async () => response(Array(8).fill({}))
  api.GetTgTaskSummary = async (params) => {
    assert.deepEqual(params, { view: 'analysis', page: 1 })
    return {data: {total: 8, counts: {running: 1, completed: 7}, page: 1, list: [{status: 'running', downloaded_count: 2, transfer_progress: {phase: 'downloading', bytes_per_second: 2048}}]}}
  }
  await state.refresh()
  assert.deepEqual(totals(), [5, 4, 8, 8])
  const time = state.updatedAt.value
  assert.ok(time)
  api.GetTgTaskSummary = async () => {throw new Error('offline')}
  await tick()
  assert.equal(state.tasksUnavailable.value, true)
  assert.equal(state.updatedAt.value, time)
  assert.equal(state.tasks.value[0].downloaded_count, 2)
  assert.equal(delays.at(-1), 15000)
  api.GetTgTaskSummary = async () => ({data: {total: 8, counts: {completed: 8}, page: 1, list: []}})
  await tick()
  assert.equal(state.tasksUnavailable.value, false)
  assert.deepEqual(state.tasks.value, [])
  hooks.unmount()
})

test('workplace pages on the server and polls for activity outside the visible page', async () => {
  const { api, state, hooks, tick, delays } = mount(true, 'workplace')
  let total = 8
  api.GetTgTaskSummary = async ({view, page}) => {
    assert.equal(view, 'workplace')
    const current = Math.min(page, Math.ceil(total / 5))
    const list = Array.from({length: Math.min(total - (current - 1) * 5, 5)}, (_, i) => ({status: 'completed', task_id: String(i + (current - 1) * 5)}))
    return {data: {total, counts: {running: 1, completed: total - 1}, list, page: current}}
  }
  hooks.mounted()
  await flush()
  assert.equal(state.taskTotal.value, 8)
  assert.equal(state.activeCount.value, 1)
  assert.equal(delays.at(-1), 2000)
  await state.changePage(2)
  assert.equal(state.tasks.value.length, 3)
  assert.equal(state.tasks.value[0].task_id, '5')
  total = 5
  await tick()
  assert.equal(state.taskPage.value, 1)
  assert.equal(state.tasks.value.length, 5)
  hooks.unmount()
})
