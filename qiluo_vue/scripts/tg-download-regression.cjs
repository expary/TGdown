const fs = require('node:fs')
const vm = require('node:vm')
const assert = require('node:assert/strict')
const { createRequire } = require('node:module')
const appRequire = createRequire(require('node:path').resolve(__dirname, '../package.json'))
const vue = appRequire('vue')
const compiler = appRequire('vue/compiler-sfc')
const { compile, loadModule, taskMode } = require('./tg-template-modules.cjs')
const file = require('node:path').resolve(__dirname, '../src/views/Tg/Download/Download.vue')
const source = fs.readFileSync(file, 'utf8')
const descriptor = compiler.parse(source, { filename: file }).descriptor
const content = compiler.compileScript(descriptor, { id: 'download-regression' }).content
const compiled = compile(content)
// Compile the toolbar button itself so a disabled entry can't pass by calling the handler directly.
const createButtonNode = descriptor.template.ast.children
  .flatMap((root) => root.children || [])
  .flatMap((node) => node.children || [])
  .find((node) => node.tag === 'BaseButton' && node.children[0]?.content.trim() === '创建任务')
assert.ok(createButtonNode, 'Missing 创建任务 button')
const renderCreateButton = vue.compile(createButtonNode.loc.source, { isCustomElement: () => true })
const templateNodes = (node) => [node, ...(node.children || []).flatMap(templateNodes)]
const downloadThreadsNode = templateNodes(descriptor.template.ast).find(
  (node) =>
    node.tag === 'ElInputNumber' &&
    node.props.some((prop) => prop.name === 'id' && prop.value?.content === 'task-download-threads')
)
function clickCreateButton(state) {
  const { props } = renderCreateButton(vue.proxyRefs(state), [])
  assert.ok(!props.disabled && !props.loading, '创建任务 should be clickable')
  return props.onClick()
}
const deferred = () => {
  let resolve, reject
  const promise = new Promise((yes, no) => {
    resolve = yes
    reject = no
  })
  return { promise, resolve, reject }
}
const list = (items) => ({ data: { list: items } })
const task = (id, monitor = true) => ({ task_id: id, monitor, status: 'pending' })
const template = (id, rules) => ({ id, name: id, revision: 'version-'+id, initial_limit: 45, order: 'asc', rules })
const tick = () => new Promise((resolve) => setImmediate(resolve))
const tests = []
async function test(name, callback) {
  await callback()
  tests.push(name)
}
function harness(overrides = {}, query = {}) {
  const mounted = [],
    activated = [],
    deactivated = [],
    unmounted = [],
    messages = [],
    calls = []
  const intervals = new Map()
  const intervalMs = () => [...intervals.values()].map((callback) => callback.ms)
  const events = new EventTarget()
  let timerId = 0
  const api = {
    GetTgAccountList: async ({ account_type }) =>
      list([{ id: account_type === 'bot' ? 'bot-current' : 'account-current' }]),
    GetTgDownloadTasks: async () => list([]),
    GetTgTaskResources: async () => ({ data: null }),
    GetTgDownloadTemplates: async () => list([]),
    GetTgGroups: async ({ id }) => {
      calls.push(['groups', id])
      return { data: [{ peer_id: id + '-group', chat_type: 'channel', title: id }] }
    },
    GetTgGroupAvatar: async () => ({ data: '' }),
    GetTgBotChatList: async () => list([]),
    GetTgDownloadTaskDetail: async ({ task_id }) => ({
      data: { task: task(task_id), records: [] }
    }),
    CreateTgDownloadTask: async (payload) => {
      calls.push(['create', payload])
      const selected = state.templates.value.find((t) => t.id === payload.template_id)
      return { data: task('created', selected ? selected.rules.download_mode !== 'history' : payload.monitor) }
    },
    DeleteTgDownloadTask: async () => ({}),
    PauseTgDownloadTask: async () => ({}),
    ResumeTgDownloadTask: async () => ({}),
    ...overrides
  }
  const module = { exports: {} }
  const scope = vue.effectScope()
  const imports = (id) => {
    if (id === 'vue')
      return {
        ...vue,
        onMounted: (cb) => mounted.push(cb),
        onActivated: (cb) => activated.push(cb),
        onDeactivated: (cb) => deactivated.push(cb),
        onUnmounted: (cb) => unmounted.push(cb)
      }
    if (id === '@/api/tgaccount/names') return loadModule('../../api/tgaccount/names.ts')
    if (id === '../selection-pages') return loadModule('selection-pages.ts')
    if (id === './useSourceAvatar') return loadModule('Download/useSourceAvatar.ts',{vue:imports('vue'),'@/api/tglogin':api})
    if (id === '../task-mode') return taskMode
    if (id === './useTaskDetail') {
      return loadModule('Download/useTaskDetail.ts', {
        vue: imports('vue'),
        '@/api/tgdownload': api,
        '../task-mode': taskMode
      })
    }
    if (id === 'vue-router')
      return {
        useRouter: () => ({
          currentRoute: vue.ref({ query }),
          push: (to) => calls.push(['push', to])
        })
      }
    if (id === 'element-plus')
      return {
        ElMessage: new Proxy({}, { get: (_, key) => (message) => messages.push([key, message]) }),
        ElMessageBox: { confirm: overrides.confirm || (async () => undefined) }
      }
    if (['./components/TaskBoard.vue', './components/ProgressMeter.vue', './components/FileProgress.vue', './components/SourceCaption.vue'].includes(id)) return {}
    if (id.startsWith('@/api/')) return api
    if (id.startsWith('@/components/') || id === './components/TransferProgress.vue' || id === '../components/TgIdentitySelect.vue') return {}
    throw new Error('Unexpected import ' + id)
  }
  vm.runInNewContext(
    compiled,
    {
      require: imports,
      exports: module.exports,
      module,
      document: events,
      window: {
        setInterval(cb, ms) {
          assert.ok([1000, 5000].includes(ms))
          intervals.set(++timerId, Object.assign(() => cb(), { ms }))
          return timerId
        },
        clearInterval: (id) => intervals.delete(id)
      },
      console,
      setTimeout,
      clearTimeout
    },
    { filename: file }
  )
  const state = scope.run(() => module.exports.default.setup({}, { expose() {} }))
  return {
    state: Object.assign(state, state.taskDetail),
    messages,
    calls,
    mounted,
    activate: () => activated.forEach((cb) => cb()),
    deactivate: () => deactivated.forEach((cb) => cb()),
    intervals,
    intervalMs,
    setHidden(hidden) {
      events.hidden = hidden
      events.dispatchEvent(new Event('visibilitychange'))
    },
    unmount() {
      unmounted.forEach((cb) => cb())
      scope.stop()
    }
  }
}
;(async () => {
  await test('poll only visible active tasks and skip in-flight reads on return', async () => {
    const pending = deferred()
    let reads = 0
    const h = harness({
      GetTgDownloadTasks: async () => (++reads === 2 ? pending.promise : list([]))
    })
    h.mounted.forEach((cb) => cb())
    await tick()
    h.activate()
    assert.equal(reads, 1)
    assert.equal(h.intervals.size, 1)
    h.intervals.forEach((cb) => cb())
    h.setHidden(true)
    assert.equal(h.intervals.size, 0)
    h.setHidden(false)
    h.intervals.forEach((cb) => cb())
    assert.equal(reads, 2)
    pending.resolve(list([task('updated')]))
    await tick()
    assert.equal(h.state.tasks.value[0].task_id, 'updated')
    h.setHidden(true)
    h.setHidden(false)
    await tick()
    assert.equal(reads, 3)
    h.deactivate()
    h.setHidden(true)
    h.setHidden(false)
    assert.equal(h.intervals.size, 0)
    assert.equal(reads, 3)
    h.activate()
    await tick()
    assert.equal(reads, 4)
    h.unmount()
    h.setHidden(false)
    assert.equal(h.intervals.size, 0)
    assert.equal(reads, 4)
  })
  await test('one fast poller only while a visible running detail is open', async () => {
    const active = { ...task('50'), status: 'running', record_version: 'r1' }
    const h = harness({
      GetTgDownloadTasks: async () => list([active]),
      GetTgDownloadTaskDetail: async () => ({ data: { task: active, records: [] } })
    })
    h.mounted.forEach((cb) => cb())
    await tick()
    assert.deepEqual(h.intervalMs(), [5000])
    await h.state.openTaskDetail(active)
    await tick()
    assert.deepEqual(h.intervalMs(), [1000])
    h.setHidden(true)
    await tick()
    assert.deepEqual(h.intervalMs(), [])
    h.setHidden(false)
    await tick()
    assert.deepEqual(h.intervalMs(), [1000])
    h.state.detailTask.value = { ...active, status: 'monitoring' }
    await tick()
    assert.deepEqual(h.intervalMs(), [5000])
    h.state.detailTask.value = active
    await tick()
    assert.deepEqual(h.intervalMs(), [1000])
    h.state.detailDialogVisible.value = false
    await tick()
    assert.deepEqual(h.intervalMs(), [5000])
    h.deactivate()
    await h.state.openTaskDetail(active)
    await tick()
    assert.deepEqual(h.intervalMs(), [])
    h.unmount()
  })
  await test('cover receipts distinguish uploaded images, skipped files and legacy IDs', async () => {
    const h = harness()
    h.state.detailTask.value = { rules: { publish_mode: 'cover_reply' } }
    const image = { media_type: 'image', cover_published: true }
    const label = h.state.publishReceiptLabel
    assert.equal(label(image), '未单独发布')
    assert.equal(label({ ...image, published_message_ids: [8] }), '历史封面，待核对')
    assert.equal(label({ ...image, cover_image_confirmed: true, published_message_ids: [9] }), '9')
    const reply = { ...image, cover_image_reply: true }
    assert.equal(label(reply), '原图待回复')
    assert.equal(label({ ...reply, publish_in_progress: true }), '待核对')
    const delivered = { ...reply, published_message_ids: [10] }
    assert.equal(label(delivered), '原图回复 10')
    h.state.detailRecords.value = [image, reply, delivered]
    assert.equal(h.state.delivery.value.excluded, 1)
    assert.equal(h.state.delivery.value.confirmed, 1)
    assert.equal(label({ ...image, media_type: 'video' }), '仅确认封面或标题')
    assert.equal(label({ ...image, media_type: 'video', publish_in_progress: true }), '待核对')
    h.unmount()
  })
  await test('template links load each list once and manual reopen refreshes the lists', async () => {
    const reads = { tg: 0, bot: 0, templates: 0, tasks: 0, groups: 0, avatars: 0 }
    const h = harness(
      {
        GetTgAccountList: async ({ account_type }) => {
          reads[account_type]++
          return list([{ id: account_type }])
        },
        GetTgDownloadTasks: async () => {
          reads.tasks++
          return list([])
        },
        GetTgDownloadTemplates: async () => {
          reads.templates++
          return list([template('history', { download_mode: 'history' })])
        },
        GetTgGroups: async () => {
          reads.groups++
          return { data: [{ peer_id: '1', chat_type: 'channel',photo_id:'1' }] }
        },
        GetTgGroupAvatar: async () => {
          reads.avatars++
          return { data: 'avatar' }
        }
      },
      { template_id: 'history' }
    )
    h.mounted.forEach((cb) => cb())
    await tick()
    assert.deepEqual(reads, { tg: 1, bot: 1, templates: 1, tasks: 1, groups: 1, avatars: 1 })
    assert.equal(h.state.selectedTemplateId.value, 'history')
    assert.equal(h.state.sourceAvatar.value, 'avatar')
    assert.equal(h.state.uploadGroups.value[0].avatar_data_url, undefined)
    h.state.taskDialogVisible.value = false
    await h.state.openTaskDialog()
    assert.deepEqual(reads, { tg: 2, bot: 2, templates: 2, tasks: 1, groups: 2, avatars: 2 })
    h.unmount()
  })
  await test('old group requests cannot be reused by the next dialog or remove its requests', async () => {
    const old = deferred()
    const current = deferred()
    let count = 0
    const h = harness({ GetTgGroups: () => (++count === 1 ? old.promise : current.promise) })
    const s = h.state
    const first = s.openTaskDialog()
    await tick()
    s.taskDialogVisible.value = false
    const second = s.openTaskDialog()
    await tick()
    old.resolve({ data: [{ peer_id: 'stale', chat_type: 'channel' }] })
    await first
    assert.equal(s.taskGroups.value.length, 0)
    const same = s.loadUploadGroups()
    assert.equal(count, 2)
    current.resolve({ data: [{ peer_id: 'current', chat_type: 'channel' }] })
    await Promise.all([second, same])
    assert.equal(s.taskGroupKey.value, 'current:channel')
    assert.equal(s.targetGroupKey.value, 'current:channel')
    h.unmount()
  })
  await test('group and avatar requests can retry and never cross accounts', async () => {
    let groups = 0
    let avatars = 0
    const h = harness({
      GetTgGroups: async () => {
        if (++groups === 1) throw new Error('group unavailable')
        return { data: [{ peer_id: 'same', chat_type: 'channel',photo_id:'2' }] }
      },
      GetTgGroupAvatar: async ({ id }) => {
        if (++avatars === 1) throw new Error('avatar unavailable')
        return { data: 'avatar-' + id }
      }
    })
    const s = h.state
    await s.openTaskDialog()
    assert.equal(groups, 1)
    await Promise.all([s.loadTaskGroups(), s.loadUploadGroups()])
    await tick()
    assert.equal(avatars, 1)
    await Promise.all([s.handleTaskAccountChange('a'), s.handleUploadAccountChange('b')])
    await tick()
    assert.equal(groups, 4)
    assert.equal(s.sourceAvatar.value, 'avatar-a')
    assert.equal(s.uploadGroups.value[0].avatar_data_url, undefined)
    assert.equal(avatars, 2)
    await s.handleTaskAccountChange('account-current')
    await tick()
    assert.equal(s.sourceAvatar.value, 'avatar-account-current')
    h.unmount()
  })
  await test('slow initial tasks cannot reopen a manually dismissed template dialog', async () => {
    const tasks = deferred()
    const h = harness({ GetTgDownloadTasks: () => tasks.promise }, { template_id: 'history' })
    h.mounted.forEach((cb) => cb())
    await tick()
    await h.state.openTaskDialog()
    h.state.taskDialogVisible.value = false
    tasks.resolve(list([]))
    await tick()
    assert.equal(h.state.taskDialogVisible.value, false)
    h.unmount()
  })
  await test('reply and album lookups stay correct when detail records change', async () => {
    const h = harness()
    const s = h.state
    s.detailRecords.value = [
      { message_id: 1, grouped_id: 'pair' },
      { message_id: 2, grouped_id: 'pair', reply_to_message_id: 1 },
      { message_id: 3, grouped_id: 'single', reply_to_message_id: 4 }
    ]
    assert.equal(s.albumGroupSize('pair'), 2)
    assert.equal(s.albumGroupSize('single'), 1)
    assert.equal(s.replyRelations.value[0].target.message_id, 1)
    assert.equal(s.replyRelations.value[1].target, undefined)
    s.detailRecords.value = [{ message_id: 4 }]
    assert.equal(s.replyTargetExists(1), false)
    assert.equal(s.replyTargetExists(4), true)
    assert.equal(s.replyRelations.value.length, 0)
    h.unmount()
  })
  await test('task load failures preserve rows and successful retries clear the error', async () => {
    let fail = false
    const h = harness({
      GetTgDownloadTasks: async () => {
        if (fail) throw new Error('任务读取失败')
        return list([task('saved')])
      }
    })
    const s = h.state
    await s.loadTasks()
    fail = true
    await s.loadTasks()
    assert.equal(s.tasksError.value, '任务状态未刷新，任务读取失败')
    assert.equal(s.tasks.value[0].task_id, 'saved')
    fail = false
    await s.loadTasks()
    assert.equal(s.tasksError.value, '')
    h.unmount()
  })
  await test('paged list keeps the selected task off page and clamps an emptied last page', async () => {
    const calls = []
    const chosen = {...task('777'), status: 'running', record_version: 'v1'}
    let count = 41
    const h = harness({
      GetTgDownloadTasks: async (params) => {
        calls.push(params)
        const page = Math.min(Math.ceil(count / 20), params.page)
        return {data: {total: count, page, list: [task(String(20 * page))], selected: chosen}}
      },
      GetTgDownloadTaskDetail: async () => ({data: {task: chosen, records: []}})
    })
    const s = h.state
    await s.loadTasks()
    await s.openTaskDetail(chosen)
    await s.changeTaskPage(3)
    assert.equal(s.taskPage.value, 3)
    assert.equal(calls.at(-1).selected_task_id, '777')
    assert.equal(s.detailTask.value.task_id, '777')
    assert.equal(s.pageTasks.value[0].task_id, '60')
    count = 40
    await s.loadTasks()
    assert.equal(s.taskPage.value, 2)
    s.accounts.value = [{id:'4001',name:'资料账号'}]
    s.taskSearch.value = '资料'
    await vue.nextTick()
    await s.loadTasks()
    assert.equal(calls.at(-1).view, 'download')
    assert.equal(calls.at(-1).account_ids, '4001')
    assert.equal(calls.at(-1).page, 1)
    assert.equal(s.detailDialogVisible.value, true)
    h.unmount()
  })
  await test('a failing list hides stale speeds and a newer completed header survives detail failure', async () => {
    const active = { ...task('601'), status:'running', record_version:'v1', downloaded_count: 8,
      transfer_progress:{phase:'downloading',bytes_per_second:1048576,eta_seconds:75,active_files:1} }
    const finished = {...active, transfer_progress:undefined, status:'completed',record_version:'v2'}
    let round = 1
    let reads = 0
    const h = harness({
      GetTgDownloadTasks: async () => {
        if (round === 2) throw new Error('列表 503')
        return list([round < 3 ? active : finished])
      },
      GetTgDownloadTaskDetail: async () => {
        reads++
        if (round === 3) throw new Error('明细 503')
        return { data: {task: round < 3 ? active : finished, records:[{message_id:round}]} }
      }
    })
    const s = h.state
    await s.loadTasks()
    await s.openTaskDetail(active)
    assert.equal(s.detailTask.value.transfer_progress.eta_seconds,75)
    round = 2
    await s.loadTasks()
    assert.equal(s.tasks.value[0].transfer_progress,null)
    assert.equal(s.detailTask.value.transfer_progress,null)
    assert.equal(s.detailTask.value.downloaded_count,8)
    round = 3
    await s.loadTasks()
    await tick()
    assert.equal(s.detailTask.value.status,'completed')
    assert.equal(s.detailTask.value.transfer_progress,null)
    assert.match(s.detailError.value,/明细未刷新.*503/)
    assert.equal(s.detailRecords.value[0].message_id,1)
    round = 4
    await s.loadTasks()
    await tick()
    assert.equal(s.detailRecords.value[0].message_id,4)
    assert.equal(s.detailError.value,'')
    await s.loadTasks()
    assert.equal(reads,3)
    h.unmount()
  })
  await test('late detail cannot revert a terminal status or re-enable live speed', async () => {
    const old = deferred(), latest = deferred()
    const active = { ...task('99'), status:'running', record_version:'1',transfer_progress:{eta_seconds:60} }
    const terminal = {...active,status:'error',error:'failed',record_version:'2'}
    let reads = 0
    const h = harness({GetTgDownloadTaskDetail: () => (++reads === 1 ? old : latest).promise})
    const s = h.state
    const opening = s.openTaskDetail(active)
    s.refreshTaskDetail([terminal])
    assert.equal(s.detailTask.value.status,'error')
    old.resolve({data: {task: active, records:[{message_id:1}]}})
    await opening
    assert.equal(s.detailTask.value.status,'error')
    assert.equal(s.detailTask.value.transfer_progress,null)
    assert.equal(reads,2)
    latest.resolve({data: {task:terminal,records:[{message_id:2}]}})
    await tick()
    assert.equal(s.detailRecords.value[0].message_id,2)
    assert.equal(s.detailTask.value.transfer_progress,null)
    h.unmount()
  })
  await test('server windows and relationship searches preserve global delivery and exact IDs', async () => {
    const calls = []
    const t = {...task('603'),status:'running',record_version:'1',rules:{publish_mode:'forward'}}
    const group = '9223372036854775806'
    const h = harness({GetTgDownloadTaskDetail: async (params) => {
      calls.push(params)
      return {data: {task:t, page:params.page,total:5000,matched:params.grouped_id?5:params.reply_to_message_id?2:5000,
        album_sizes:{[group]:5},reply_targets:[9],album_page:params.album_page,album_total:1000,album_items:5000,
        reply_page:params.reply_page,reply_total:4999,delivery:{confirmed:4990,failed:10},
        albums:[{group_id:group,count:5,total_size:800}],replies:[{message_id:11,reply_to_message_id:9,target_exists:true}],
        records:[{message_id:params.page*10+1,grouped_id:group,reply_to_message_id:9}]}}
    }})
    const s = h.state
    await s.openTaskDetail(t)
    s.refreshTaskDetail([t])
    assert.equal(calls.length,1)
    await s.changeDetailPage('record',2)
    assert.equal(s.pageRecords.value[0].message_id,21)
    assert.equal(s.recordTotal.value,5000)
    assert.equal(s.albumGroupSize(group),5)
    assert.equal(s.replyTargetExists(9),true)
    await s.changeDetailPage('album',4)
    await s.changeDetailPage('reply',3)
    s.filterByAlbum(group)
    await tick()
    assert.equal(calls.at(-1).grouped_id,group)
    assert.equal(calls.at(-1).page,1)
    assert.equal(calls.at(-1).album_page,4)
    assert.equal(calls.at(-1).reply_page,3)
    assert.equal(s.matchedTotal.value,5)
    s.filterByReply(9)
    await tick()
    assert.equal(calls.at(-1).reply_to_message_id,9)
    assert.equal(calls.at(-1).grouped_id,undefined)
    assert.equal(s.matchedTotal.value,2)
    s.detailRelationFilter.value=null
    await tick()
    assert.equal(s.matchedTotal.value,5000)
    assert.equal(s.delivery.value.confirmed,4990)
    s.detailDialogVisible.value=false
    assert.equal(s.recordTotal.value,0)
    assert.equal(s.albumTotal.value,0)
    assert.equal(s.replyTotal.value,0)
    h.unmount()
  })
  await test('account and template load failures remain independent and recover separately', async () => {
    let failAccounts = true
    let failTemplates = true
    const h = harness({
      GetTgAccountList: async () => {
        if (failAccounts) throw new Error('账号读取失败')
        return list([])
      },
      GetTgDownloadTemplates: async () => {
        if (failTemplates) throw new Error('模板读取失败')
        return list([])
      }
    })
    const s = h.state
    await s.loadAccounts()
    await s.loadTemplates()
    assert.equal(s.accountsError.value, '账号读取失败')
    assert.equal(s.templatesError.value, '模板读取失败')
    failAccounts = false
    await s.loadAccounts()
    assert.equal(s.accountsError.value, '')
    assert.equal(s.templatesError.value, '模板读取失败')
    failTemplates = false
    await s.loadTemplates()
    assert.equal(s.templatesError.value, '')
    h.unmount()
  })
  await test('existing search matches account names, translated status and template names', async () => {
    const h = harness()
    const s = h.state
    s.accounts.value = [{ id: 'account-a', name: '资料账号' }]
    s.tasks.value = [
      {
        ...task('running-a'),
        account_id: 'account-a',
        status: 'running',
        template_name: '视频归档'
      },
      { ...task('done-b'), account_id: 'account-b', status: 'completed', template_name: '图片备份' }
    ]
    s.taskSearch.value = '资料账号'
    assert.equal(s.filteredTasks.value.map((row) => row.task_id).join(','), 'running-a')
    s.taskSearch.value = '执行中'
    assert.equal(s.filteredTasks.value.map((row) => row.task_id).join(','), 'running-a')
    s.taskSearch.value = '视频归档'
    assert.equal(s.filteredTasks.value.map((row) => row.task_id).join(','), 'running-a')
    s.taskSearch.value = '  '
    assert.equal(s.filteredTasks.value.length, 2)
    h.unmount()
  })
  await test('bot target responses cannot overwrite the current bot selection', async () => {
    const old = deferred(),
      current = deferred()
    const h = harness({
      GetTgBotChatList: ({ bot_id }) => (bot_id === 'old' ? old.promise : current.promise)
    })
    const s = h.state
    s.taskDialogVisible.value = true
    const a = s.handleTaskBotChange('old')
    const b = s.handleTaskBotChange('current')
    current.resolve(list([{ chat_id: 'current-chat', chat_type: 'channel' }]))
    await b
    old.resolve(list([{ chat_id: 'old-chat', chat_type: 'channel' }]))
    await a
    assert.equal(s.selectedTargetChatId.value, '')
    assert.equal(s.targetChats.value[0].chat_id, 'current-chat')
    h.unmount()
  })
  await test('a stale bot request does not clear the new loading state', async () => {
    const old = deferred(),
      current = deferred()
    const h = harness({
      GetTgBotChatList: ({ bot_id }) => (bot_id === 'old' ? old.promise : current.promise)
    })
    const s = h.state
    s.taskDialogVisible.value = true
    const a = s.handleTaskBotChange('old')
    const b = s.handleTaskBotChange('current')
    old.resolve(list([{ chat_id: 'old-chat', chat_type: 'channel' }]))
    await a
    assert.equal(s.targetChatsLoading.value, true)
    current.resolve(list([{ chat_id: 'current-chat', chat_type: 'channel' }]))
    await b
    assert.equal(s.targetChatsLoading.value, false)
    h.unmount()
  })
  await test('closing creation invalidates outstanding bot selections', async () => {
    const pending = deferred()
    const h = harness({ GetTgBotChatList: () => pending.promise })
    const s = h.state
    s.taskDialogVisible.value = true
    const result = s.handleTaskBotChange('bot')
    s.taskDialogVisible.value = false
    pending.resolve(list([{ chat_id: 'closed-chat', chat_type: 'channel' }]))
    await result
    assert.equal(s.selectedTargetChatId.value, '')
    assert.equal(s.targetChats.value.length, 0)
    assert.equal(s.targetChatsLoading.value, false)
    h.unmount()
  })
  await test('task details ignore previously opened task responses', async () => {
    const old = deferred(),
      current = deferred()
    const h = harness({
      GetTgDownloadTaskDetail: ({ task_id }) => (task_id === 'old' ? old.promise : current.promise)
    })
    const s = h.state
    const a = s.openTaskDetail(task('old'))
    const b = s.openTaskDetail(task('current'))
    current.resolve({ data: { task: task('current'), records: [{ message_id: 2 }] } })
    await b
    old.resolve({ data: { task: task('old'), records: [{ message_id: 1 }] } })
    await a
    assert.equal(s.detailTask.value.task_id, 'current')
    assert.equal(s.detailRecords.value[0].message_id, 2)
    h.unmount()
  })
  await test('closing detail drops the old album and reply chain before a quick reopen', async () => {
    const late = deferred()
    const h = harness({
      GetTgDownloadTaskDetail: async ({ task_id }) => {
        if (task_id === 'late') return late.promise
        const records =
          task_id === 'old'
            ? [
                { message_id: 1, grouped_id: 'pair' },
                { message_id: 2, grouped_id: 'pair', reply_to_message_id: 1 }
              ]
            : [{ message_id: 3 }]
        return { data: { task: task(task_id), records } }
      }
    })
    const s = h.state
    await s.openTaskDetail(task('old'))
    s.filterByAlbum('pair')
    assert.equal(s.visibleDetailRecords.value.length, 2)
    assert.equal(s.albumGroupSize('pair'), 2)
    assert.equal(s.replyRelations.value[0].target.message_id, 1)
    s.detailDialogVisible.value = false
    assert.equal(s.detailTask.value, null)
    assert.equal(s.detailRecords.value.length, 0)
    assert.equal(s.detailRelationFilter.value, null)
    assert.equal(s.replyTargetExists(1), false)
    assert.equal(s.albumGroups.value.length, 0)
    assert.equal(s.replyRelations.value.length, 0)
    const oldRead = s.openTaskDetail(task('late'))
    s.detailDialogVisible.value = false
    await s.openTaskDetail(task('new'))
    late.resolve({ data: { task: task('late'), records: [{ message_id: 99 }] } })
    await oldRead
    assert.equal(s.detailTask.value.task_id, 'new')
    assert.equal(s.visibleDetailRecords.value[0].message_id, 3)
    assert.equal(s.replyTargetExists(99), false)
    h.unmount()
  })
  await test('closing task details invalidates pending records', async () => {
    const pending = deferred()
    const h = harness({ GetTgDownloadTaskDetail: () => pending.promise })
    const s = h.state
    const result = s.openTaskDetail(task('closed'))
    s.detailDialogVisible.value = false
    pending.resolve({ data: { task: task('closed'), records: [{ message_id: 1 }] } })
    await result
    assert.equal(s.detailRecords.value.length, 0)
    assert.equal(s.detailLoading.value, false)
    h.unmount()
  })
  await test('creation stays accessible with only a Bot and refreshes after account setup', async () => {
    let accounts = []
    let botChatReads = 0
    const h = harness({
      GetTgAccountList: async ({ account_type, status }) => {
        assert.equal(status, '0')
        return list(account_type === 'bot' ? [{ id: 'bot' }] : accounts)
      },
      GetTgBotChatList: async () => {
        botChatReads++
        return list([])
      }
    })
    const s = h.state
    h.mounted.forEach((cb) => cb())
    await tick()
    assert.equal(s.needsTgAccount.value, true)
    await clickCreateButton(s)
    assert.equal(s.taskDialogVisible.value, true)
    assert.equal(s.taskSetupError.value, '')
    assert.equal(s.needsTgAccount.value, true)
    assert.equal(s.canCreateTask.value, false)
    await s.createTask()
    assert.equal(h.calls.length, 0)
    assert.equal(botChatReads, 0)
    await s.handleAccountSetup()
    assert.equal(s.taskDialogVisible.value, false)
    assert.equal(h.calls[0][1].name, 'TgAccountSettings')
    assert.equal(h.calls[0][1].query.tab, 'account')
    h.deactivate()
    accounts = [{ id: 'added' }]
    h.activate()
    await tick()
    assert.equal(s.accounts.value[0].id, 'added')
    assert.equal(s.needsTgAccount.value, false)
    await clickCreateButton(s)
    assert.equal(s.canCreateTask.value, true)
    await s.createTask()
    const [, payload] = h.calls.find(([name]) => name === 'create')
    assert.equal(payload.account_id, 'added')
    assert.equal(payload.peer_id, 'added-group')
    assert.equal(payload.template_id, undefined)
    h.unmount()
  })
  await test('failed account loads offer retry instead of missing-account guidance', async () => {
    let fail = true
    const h = harness({
      GetTgAccountList: async ({ account_type }) => {
        if (fail && account_type === 'tg') throw new Error('账号读取失败')
        return list([{ id: account_type }])
      }
    })
    const s = h.state
    const opening = clickCreateButton(s)
    assert.equal(s.needsTgAccount.value, false)
    await opening
    assert.equal(s.taskSetupError.value, '账号读取失败')
    assert.equal(s.needsTgAccount.value, false)
    assert.equal(s.canCreateTask.value, false)
    fail = false
    await s.openTaskDialog()
    assert.equal(s.taskSetupError.value, '')
    assert.equal(s.canCreateTask.value, true)
    h.unmount()
  })
  await test('creation selects refreshed accounts and route template', async () => {
    const h = harness(
      {
        GetTgDownloadTemplates: async () =>
          list([template('history', { download_mode: 'history', publish_mode: 'none' })])
      },
      { template_id: 'history' }
    )
    const s = h.state
    s.accounts.value = [{ id: 'removed-account' }]
    const result = s.openTaskDialog()
    assert.equal(s.taskDialogInitializing.value, true)
    assert.equal(s.taskAccountId.value, '')
    assert.equal(s.canCreateTask.value, false)
    await result
    assert.equal(s.taskAccountId.value, 'account-current')
    assert.equal(s.selectedTemplateId.value, 'history')
    assert.equal(s.taskMonitors.value, false)
    assert.equal(s.taskDialogInitializing.value, false)
    assert.ok(
      h.calls.filter(([name]) => name === 'groups').every(([, id]) => id === 'account-current')
    )
    h.unmount()
  })
  await test('closing during initialization prevents later group requests', async () => {
    const pending = deferred()
    const h = harness({ GetTgAccountList: () => pending.promise })
    const s = h.state
    const result = s.openTaskDialog()
    s.taskDialogVisible.value = false
    pending.resolve(list([{ id: 'late-account' }]))
    await result
    assert.equal(s.taskAccountId.value, '')
    assert.equal(h.calls.length, 0)
    assert.equal(s.taskDialogInitializing.value, false)
    h.unmount()
  })
  await test('reopening creation keeps the latest initialization results', async () => {
    const pending = deferred()
    let requests = 0
    const h = harness({
      GetTgAccountList: async ({ account_type }) =>
        ++requests <= 2 ? pending.promise : list([{ id: account_type + '-new' }])
    })
    const s = h.state
    const old = s.openTaskDialog()
    s.taskDialogVisible.value = false
    const current = s.openTaskDialog()
    await current
    pending.resolve(list([{ id: 'old-account' }]))
    await old
    assert.equal(s.taskAccountId.value, 'tg-new')
    assert.equal(s.selectedBotId.value, 'bot-new')
    assert.ok(h.calls.filter(([name]) => name === 'groups').every(([, id]) => id === 'tg-new'))
    h.unmount()
  })
  await test('preview-only Bot tasks include the bot and omit main publication targets', async () => {
    const h = harness({
      GetTgDownloadTemplates: async () =>
        list([
          template('preview', {
            download_mode: 'history',
            publish_mode: 'none',
            preview_enabled: true,
            upload_mode: 'bot'
          })
        ])
    })
    const s = h.state
    await s.openTaskDialog('preview')
    assert.equal(s.needsTarget.value, false)
    assert.equal(s.needsSender.value, true)
    assert.equal(s.canCreateTask.value, true)
    await s.createTask()
    const [, payload] = h.calls.find(([name]) => name === 'create')
    assert.equal(payload.bot_id, 'bot-current')
    assert.equal(payload.target_chat_id, undefined)
    assert.equal('monitor' in payload, false)
    assert.ok(
      h.messages.some(([type, message]) => type === 'success' && message === '发布任务已创建')
    )
    h.unmount()
  })
  await test('Bot publication requires a current destination before submission', async () => {
    const h = harness({
      GetTgDownloadTemplates: async () =>
        list([
          template('publish', { download_mode: 'both', publish_mode: 'album', upload_mode: 'bot' })
        ])
    })
    const s = h.state
    await s.openTaskDialog('publish')
    assert.equal(s.canCreateTask.value, false)
    await s.createTask()
    assert.equal(
      h.calls.some(([name]) => name === 'create'),
      false
    )
    h.unmount()
  })
  await test('task list polling cannot restore an older response', async () => {
    const old = deferred(),
      current = deferred()
    let calls = 0
    const h = harness({ GetTgDownloadTasks: () => (++calls === 1 ? old.promise : current.promise) })
    const s = h.state
    const a = s.loadTasks(),
      b = s.loadTasks()
    current.resolve(list([task('current')]))
    await b
    old.resolve(list([task('old')]))
    await a
    assert.equal(s.tasks.value[0].task_id, 'current')
    h.unmount()
  })
  await test('unmount ignores pending details', async () => {
    const pending = deferred()
    const h = harness({ GetTgDownloadTaskDetail: () => pending.promise })
    const result = h.state.openTaskDetail(task('gone'))
    h.unmount()
    pending.resolve({ data: { task: task('gone'), records: [{ message_id: 9 }] } })
    await result
    assert.equal(h.state.detailRecords.value.length, 0)
  })
  await test('preview-only paused tasks require confirmation and pausing never resumes', async () => {
    let confirmations = 0,
      resumes = 0
    const h = harness({
      confirm: async () => {
        confirmations++
        throw new Error('cancel')
      },
      ResumeTgDownloadTask: async () => {
        resumes++
      }
    })
    const row = { ...task('preview'), rules: { publish_mode: 'none', preview_enabled: true } }
    await h.state.toggleTaskPause({ ...row, status: 'pausing' })
    await h.state.toggleTaskPause({ ...row, status: 'paused' })
    assert.equal(confirmations, 1)
    assert.equal(resumes, 0)
    h.unmount()
  })
  await test('resume confirmation prevents duplicate requests', async () => {
    const confirmation = deferred()
    let confirmations = 0,
      resumes = 0
    const h = harness({
      confirm: () => {
        confirmations++
        return confirmation.promise
      },
      ResumeTgDownloadTask: async () => {
        resumes++
      }
    })
    const row = { ...task('retry'), status: 'error' }
    const pending = h.state.toggleTaskPause(row)
    await h.state.toggleTaskPause(row)
    assert.equal(confirmations, 1)
    assert.equal(h.state.taskActionId.value, 'retry')
    confirmation.resolve()
    await pending
    assert.equal(resumes, 1)
    assert.equal(h.state.taskActionId.value, null)
    h.unmount()
  })
  await test('resume confirmation after unmount cannot mutate the server', async () => {
    const confirmation = deferred()
    let resumes = 0
    const h = harness({
      confirm: () => confirmation.promise,
      ResumeTgDownloadTask: async () => {
        resumes++
      }
    })
    const pending = h.state.toggleTaskPause({ ...task('gone'), status: 'error' })
    h.unmount()
    confirmation.resolve()
    await pending
    assert.equal(resumes, 0)
    assert.equal(h.state.taskActionId.value, null)
  })
  await test('cancelling resume confirmation releases the operation lock', async () => {
    const h = harness({
      confirm: async () => {
        throw new Error('cancel')
      }
    })
    await h.state.toggleTaskPause({ ...task('cancelled'), status: 'error' })
    assert.equal(h.state.taskActionId.value, null)
    assert.equal(h.messages.length, 0)
    h.unmount()
  })
  await test('pending mutation completion after unmount does not refresh or notify', async () => {
    const mutation = deferred()
    let refreshes = 0
    const h = harness({
      PauseTgDownloadTask: () => mutation.promise,
      GetTgDownloadTasks: async () => {
        refreshes++
        return list([])
      }
    })
    const pending = h.state.toggleTaskPause({ ...task('running'), status: 'running' })
    h.unmount()
    mutation.resolve()
    await pending
    assert.equal(refreshes, 0)
    assert.equal(h.messages.length, 0)
  })
  await test('Bot publication excludes private and unsupported destinations', async () => {
    const h = harness({
      GetTgDownloadTemplates: async () =>
        list([
          template('publish', { download_mode: 'both', publish_mode: 'album', upload_mode: 'bot' })
        ]),
      GetTgBotChatList: async () =>
        list([
          { chat_id: 'private', chat_type: 'private' },
          { chat_id: 'unknown', chat_type: 'unknown' },
          { chat_id: 'departed', chat_type: 'group', membership: 'left' },
          { chat_id: '-1001', chat_type: 'channel' },
          { chat_id: '-2', chat_type: 'group' },
          { chat_id: '-1003', chat_type: 'supergroup' }
        ])
    })
    await h.state.openTaskDialog('publish')
    assert.equal(h.state.targetChats.value.length, 3)
    assert.equal(h.state.selectedTargetChatId.value, '')
    assert.equal(h.state.canCreateTask.value,false)
    h.state.selectedTargetChatId.value='-1001'
    assert.equal(h.state.canCreateTask.value, true)
    await h.state.createTask()
    const payload = h.calls.find(([name]) => name === 'create')[1]
    assert.equal(payload.target_chat_id, '-1001')
    assert.equal(payload.target_chat_type, 'channel')
    h.unmount()
  })
  await test('last account and bot destination pages remain selectable after private-only pages',async()=>{
    for (const extra of [0,1]) {
      const reads=[]
      const h=harness({
        GetTgAccountList:async ({page_num,page_size,account_type})=>{
          reads.push([account_type,page_num])
          assert.equal(page_size,100)
          return {data:{total:100+extra,list:Array.from({length:page_num===1?100:extra},(_,i)=>({id:account_type+((page_num-1)*100+i+1)}))}}
        },
        GetTgDownloadTemplates:async()=>list([template('publish',{upload_mode:'bot',publish_mode:'album'})]),
        GetTgBotChatList:async({page_num,page_size})=>{
          assert.equal(page_size,200)
          reads.push(['chats',page_num])
          return {data:{total:200+extra,list:page_num===1?Array.from({length:200},(_,i)=>({chat_id:String(i),chat_type:'private'})):[{chat_id:'201',chat_type:'channel'}]}}
        }
      })
      const s=h.state
      await s.openTaskDialog('publish')
      await tick()
      assert.equal(s.accounts.value.length,100+extra)
      assert.equal(s.botAccounts.value.length,100+extra)
      assert.equal(s.targetChats.value.length,extra)
      for(const type of ['bot','tg','chats']) assert.deepEqual(reads.filter(r=>r[0]===type).map(r=>r[1]),extra?[1,2]:[1])
      if(extra){
        await s.handleTaskAccountChange('tg101')
        await s.handleTaskBotChange('bot101')
        s.selectedTargetChatId.value='201'
        await s.createTask()
        const payload=h.calls.find(([k])=>k==='create')[1]
        assert.equal(payload.account_id,'tg101')
        assert.equal(payload.bot_id,'bot101')
        assert.equal(payload.target_chat_id,'201')
      }
      h.unmount()
    }
  })
  await test('closing the dialog invalidates a delayed second account page', async()=>{
    const second=deferred()
    let reads=0
    const h=harness({GetTgAccountList:({page_num,account_type})=>{
      if(account_type==='bot') return Promise.resolve(list([]))
      reads++
      return page_num===1?Promise.resolve({data:{total:3,list:[{id:'first'}]}}):second.promise
    }})
    const open=h.state.openTaskDialog()
    await tick()
    h.state.taskDialogVisible.value=false
    second.resolve({data:{total:3,list:[{id:'stale'}]}})
    await open
    assert.equal(reads,2)
    assert.equal(h.state.accounts.value.length,0)
    h.unmount()
  })
  await test('bot target selection survives reordering but never changes to a different chat, type or bot',async()=>{
    let chats=[{chat_id:'a',chat_type:'channel'},{chat_id:'b',chat_type:'group'}]
    let pending,fail=false
    const h=harness({GetTgDownloadTemplates:async()=>list(['a','b'].map(k=>template(k,{upload_mode:'bot',publish_mode:'album'}))),
      GetTgBotChatList:async()=>{if(fail)throw new Error('refresh failed');return pending?.promise || list(chats)}})
    const s=h.state
    await s.openTaskDialog('a')
    s.selectedTargetChatId.value='b'
    pending=deferred()
    const previous=s.loadTargetChats()
    const old=pending
    pending=null
    chats=[...chats].reverse()
    s.applySelectedTemplate('b')
    await tick()
    old.resolve(list([chats[1]]))
    await previous
    assert.equal(s.selectedTargetChatId.value,'b')
    assert.equal(s.canCreateTask.value,true)
    chats=[{chat_id:'b',chat_type:'channel'}]
    await s.loadTargetChats()
    assert.equal(s.selectedTargetChatId.value,'')
    s.selectedTargetChatId.value='b'
    await s.handleTaskBotChange('other')
    assert.equal(s.selectedTargetChatId.value,'')
    s.selectedTargetChatId.value='b'
    fail=true
    await s.loadTargetChats()
    assert.equal(s.selectedTargetChatId.value,'')
    assert.equal(s.canCreateTask.value,false)
    h.unmount()
  })
  await test('only active senders of the correct kind and logged-in personal accounts can be selected', async () => {
    const h = harness({GetTgAccountList:async () => list([
      {id:'active', account_type:'tg', name:'新TG账号 10000', display_name:'小林',session_path:'local',status:'0'},
      {id:'pending', account_type:'tg', name:'新TG账号 10001',session_path:'',status:'0'},
      {id:'inactive', account_type:'tg', session_path:'local',status:'1'},
      {id:'bot', account_type:'bot', session_path:'',status:'0'},
      {id:'disabled', account_type:'bot', status:'2'}
    ])})
    await h.state.openTaskDialog()
    assert.equal(h.state.accounts.value.map(a=>a.id).join(','),'active')
    assert.equal(h.state.accountName('active'),'小林')
    assert.equal(h.state.botAccounts.value.map(a=>a.id).join(','),'bot')
    await h.state.handleBotSetup()
    assert.equal(h.calls.at(-1)[1].query.tab, 'bot')
    h.unmount()
  })
  await test('a failed bot list does not block download and can be retried independently',async()=>{
    let fail=true, personal=0
    const h=harness({GetTgAccountList:async({account_type})=>{
      if(account_type==='tg')personal++
      else if(fail) throw new Error('bot failed')
      return list([{id:account_type}])
    },GetTgDownloadTemplates:async()=>list([template('bot',{upload_mode:'bot',preview_enabled:true,publish_mode:'none'})])})
    const s=h.state
    await s.openTaskDialog()
    assert.equal(s.canCreateTask.value,true)
    assert.equal(s.botAccountsError.value,'bot failed')
    s.applySelectedTemplate('bot')
    assert.equal(s.canCreateTask.value,false)
    fail=false
    await s.loadBotAccounts()
    assert.equal(s.canCreateTask.value,true)
    assert.equal(personal,1)
    assert.equal(s.botAccountsError.value,'')
    h.unmount()
  })
  await test('preview-only task visibly uses the frozen template account and rejects stale settings',async()=>{
    const before=template('edit',{download_mode:'history',publish_mode:'none'})
    let row=before
    const sent=[]
    const h=harness({GetTgAccountList:async()=>list([{id:'40',name:'source'},{id:'30',name:'preview'}]),GetTgDownloadTemplates:async()=>list([row]),
      CreateTgDownloadTask:async(payload)=>{
        sent.push(payload)
        if(payload.template_revision!==row.revision)throw new Error('模板版本缺失或已变更')
        return {data:{...task('created',false),rules:row.rules}}
      }})
    const s=h.state
    await s.openTaskDialog('edit')
    row={...before,revision:'new',rules:{...before.rules,preview_enabled:true,preview_account_id:'30',preview_target_chat_id:'-99',preview_target_chat_type:'channel',cleanup_local_files:true}}
    await s.createTask()
    assert.equal(s.taskDialogVisible.value,true)
    assert.match(s.changedSettings.value,/只下载.*预览.*-99.*清理/)
    assert.equal(s.canCreateTask.value,false)
    assert.equal(s.fixedPreviewOnly.value,true)
    assert.match(s.previewNotice.value,/preview.*30.*-99/)
    await s.createTask()
    assert.equal(sent.length,1)
    s.changedSettings.value=''
    await s.createTask()
    assert.equal(sent[1].upload_account_id,'30')
    assert.equal(sent[1].template_revision,'new')
    assert.equal(s.taskDialogVisible.value,false)
    h.unmount()
  })
  await test('a corrupt template never falls back silently, healthy and explicit defaults work',async()=>{
    const h=harness({GetTgDownloadTemplates:async()=>({data:{invalid:[{id:'broken',name:'bad',reason:'bad config'}],list:[template('ok',{})]}})})
    const s=h.state
    await s.openTaskDialog('broken')
    assert.equal(s.invalidTemplates.value.length,1)
    assert.equal(s.canCreateTask.value,false)
    s.applySelectedTemplate('ok')
    assert.equal(s.canCreateTask.value,true)
    s.applySelectedTemplate('')
    assert.equal(s.canCreateTask.value,true)
    h.unmount()
  })
  await test('private-only Bot destinations cannot create a publication task', async () => {
    const h = harness({
      GetTgDownloadTemplates: async () =>
        list([
          template('publish', { download_mode: 'both', publish_mode: 'album', upload_mode: 'bot' })
        ]),
      GetTgBotChatList: async () => list([{ chat_id: 'private', chat_type: 'private' }])
    })
    await h.state.openTaskDialog('publish')
    assert.equal(h.state.selectedTargetChatId.value, '')
    assert.equal(h.state.canCreateTask.value, false)
    await h.state.createTask()
    assert.equal(
      h.calls.some(([name]) => name === 'create'),
      false
    )
    h.unmount()
  })
  await test('creation failure after unmount does not notify', async () => {
    const mutation = deferred()
    const h = harness({ CreateTgDownloadTask: () => mutation.promise })
    await h.state.openTaskDialog()
    const pending = h.state.createTask()
    h.unmount()
    mutation.reject(new Error('late create failure'))
    await pending
    assert.equal(h.messages.length, 0)
    assert.equal(h.state.creatingTask.value, false)
  })
  await test('deletion confirmation pins the original task across reorder, double click and cancel',async()=>{
    const confirm=deferred(),sent=[],prompts=[]
    const h=harness({confirm:async(message)=>{prompts.push(message); if(prompts.length>1)throw 'cancel';return confirm.promise},
      DeleteTgDownloadTask:async({task_id})=>{sent.push(task_id)}})
    const s=h.state
    const a=task('801'),b=task('802')
    s.tasks.value=[a,b]
    const pending=s.deleteTask(a)
    s.tasks.value=[b,a]
    await s.deleteTask(b)
    assert.equal(prompts.length,1)
    assert.match(prompts[0],/801.*回执/)
    assert.deepEqual(sent,[])
    confirm.resolve()
    await pending
    await s.deleteTask(b)
    assert.equal(prompts.length,2)
    assert.match(prompts[1],/802/)
    assert.deepEqual(sent,['801'])
    assert.equal(s.deletingTask.value,null)
    h.unmount()
  })
  await test('two 500-chat lists load only the selected avatar, use bounded cache and release on close',async()=>{
    const reads=[],late=deferred()
    const h=harness({GetTgAccountList:async()=>list([{id:'A'},{id:'B'}]),
      GetTgGroups:async()=>({data:Array.from({length:500},(_,i)=>({peer_id:String(i),chat_type:'channel',photo_id:i===2?null:'photo'}))}),
      GetTgGroupAvatar:async({id,peer_id})=>{reads.push([id,peer_id]);if(id==='A'&&peer_id==='1')return late.promise; return {data:id+peer_id}}})
    const s=h.state
    await s.openTaskDialog()
    await tick()
    assert.deepEqual(reads,[['A','0']])
    s.taskGroupKey.value='1:channel'
    await tick()
    await s.handleTaskAccountChange('B')
    await tick()
    late.resolve({data:'stale'})
    await tick()
    assert.equal(s.sourceAvatar.value,'B0')
    s.taskGroupKey.value='2:channel'
    await tick()
    assert.equal(s.sourceAvatar.value,undefined)
    s.taskGroupKey.value='0:channel'
    await tick()
    assert.equal(reads.length,3)
    s.taskSelectedGroup.value.photo_id='new'
    await tick()
    assert.equal(reads.length,4)
    for(let i=3;i<10;i++){s.taskGroupKey.value=i+':channel';await tick()}
    s.taskGroupKey.value='0:channel'
    await tick()
    assert.equal(reads.length,12)
    assert.ok(!s.taskGroups.value.some(row=>row.avatar_data_url))
    s.taskDialogVisible.value=false
    assert.equal(s.taskGroups.value.length+s.uploadGroups.value.length,0)
    assert.equal(s.sourceAvatar.value,undefined)
    await s.openTaskDialog()
    await tick()
    assert.equal(reads.length,13)
    h.unmount()
  })
  await test('deletion failure after unmount does not notify', async () => {
    const mutation = deferred()
    const h = harness({ DeleteTgDownloadTask: () => mutation.promise })
    const pending = h.state.deleteTask(task('delete'))
    await tick()
    h.unmount()
    mutation.reject(new Error('late delete failure'))
    await pending
    assert.equal(h.messages.length, 0)
    assert.equal(h.state.deletingTask.value, null)
  })
  await test('pause failure after unmount does not notify', async () => {
    const mutation = deferred()
    const h = harness({ PauseTgDownloadTask: () => mutation.promise })
    const pending = h.state.toggleTaskPause({ ...task('running'), status: 'running' })
    h.unmount()
    mutation.reject(new Error('late pause failure'))
    await pending
    assert.equal(h.messages.length, 0)
    assert.equal(h.state.taskActionId.value, null)
  })
  await test('monitoring cannot publish albums, covers or preview frames to the source', async () => {
    for (const mode of ['none', 'individual', 'album', 'cover_reply']) {
      const h = harness({
        GetTgDownloadTemplates: async () => list([template('loop', {
          download_mode: 'monitor', publish_mode: mode, upload_mode: 'account',
          preview_enabled: mode === 'none', preview_target_chat_id: 'from'
        })]),
        GetTgGroups: async () => ({data: [{peer_id: 'from', chat_type: 'channel'}, {peer_id: 'dest', chat_type: 'supergroup'}]})
      })
      const s = h.state
      await s.openTaskDialog('loop')
      s.targetGroupKey.value = 'from:channel'
      assert.equal(s.canCreateTask.value, false)
      await s.createTask()
      assert.ok(!h.calls.some(([key]) => key === 'create'))
      if (mode !== 'none') {
        s.targetGroupKey.value = 'dest:supergroup'
        assert.equal(s.canCreateTask.value, true)
      }
      h.unmount()
    }
  })
  await test('forward-only monitoring requires a chosen destination and sends no history limit or Bot', async () => {
    const h = harness({
      GetTgDownloadTemplates: async () =>
        list([
          template('forward', {
            download_mode: 'monitor',
            publish_mode: 'forward',
            upload_mode: 'account'
          })
        ]),
      GetTgGroups: async () => ({
        data: [
          { peer_id: 'from', chat_type: 'channel' },
          { peer_id: 'dest', chat_type: 'supergroup' }
        ]
      }),
      GetTgBotChatList: async () => {
        throw new Error('unexpected bot request')
      }
    })
    const s = h.state
    await s.openTaskDialog('forward')
    assert.equal(s.isForwardMode.value, true)
    assert.equal(s.needsTarget.value, true)
    assert.equal(s.canCreateTask.value, false)
    assert.match(s.taskModeDescription.value, /原样转发.*仅监听新消息/)
    assert.doesNotMatch(s.taskModeDescription.value, /下载|上传|历史/)
    s.targetGroupKey.value = 'dest:supergroup'
    assert.equal(s.canCreateTask.value, true)
    await s.createTask()
    const [, payload] = h.calls.find(([name]) => name === 'create')
    assert.equal('monitor' in payload, false)
    assert.equal(payload.limit, undefined)
    assert.equal(payload.upload_account_id, 'account-current')
    assert.equal(payload.peer_id, 'from')
    assert.equal(payload.target_chat_id, 'dest')
    assert.equal(payload.target_chat_type, 'supergroup')
    assert.equal(payload.bot_id, undefined)
    assert.deepEqual(h.messages, [['success', '转发任务已创建，已启用持续监听']])
    h.unmount()
  })
  await test('creation uses the selected template for order, monitoring and history count', async () => {
    const h = harness({
      GetTgDownloadTemplates: async () =>
        list([
          template('recent', { download_mode: 'history', backfill_mode: 'count' }),
          template('all', { download_mode: 'history', backfill_mode: 'all' }),
          template('date', {
            download_mode: 'both',
            backfill_mode: 'date',
            backfill_date: '2024-10-20'
          })
        ])
    })
    const s = h.state
    assert.equal('taskLimit' in s, false)
    assert.equal('taskOrder' in s, false)
    for (const [id, range, monitor] of [
      ['recent', /历史消息.*不监听新消息/, false],
      ['all', /全部历史.*不监听新消息/, false],
      ['date', /2024-10-20.*检查新消息/, true],
      ['', /持续监听/, true]
    ]) {
      await s.openTaskDialog(id)
      assert.equal(s.canCreateTask.value, true)
      assert.match(s.taskModeDescription.value, range)
      assert.doesNotMatch(s.taskModeDescription.value, /最近 \d+ 条/)
      await s.createTask()
      const [, payload] = h.calls.filter(([name]) => name === 'create').at(-1)
      assert.equal(payload.download_threads, 4)
      assert.equal('limit' in payload, false)
      assert.equal(payload.template_id, id || undefined)
      for (const key of ['order', 'reverse', 'upload_mode']) assert.equal(key in payload, false)
      assert.equal('monitor' in payload, !id)
      if (!id) assert.equal(payload.monitor, true)
      assert.equal(s.taskMonitors.value, monitor)
      assert.equal(payload.upload_account_id, undefined)
      assert.equal(payload.target_chat_id, undefined)
    }
    h.unmount()
  })
  await test('download threads are selected per task, survive template changes and reset for the next creation', async () => {
    assert.ok(downloadThreadsNode, 'Missing task download threads input')
    const bindings = Object.fromEntries(
      downloadThreadsNode.props
        .filter((prop) => prop.type === 7)
        .map((prop) => [prop.name === 'bind' ? prop.arg.content : prop.name, prop.exp?.content])
    )
    assert.equal(bindings.model, 'taskDownloadThreads')
    assert.equal(bindings.min, '1')
    assert.equal(bindings.max, '16')
    assert.equal(bindings.precision, '0')
    assert.match(bindings.disabled, /taskDialogInitializing.*creatingTask/)
    const h = harness({
      GetTgDownloadTemplates: async () =>
        list([template('history', { download_mode: 'history', publish_mode: 'none' })])
    })
    const s = h.state
    await s.openTaskDialog()
    assert.equal(s.taskDownloadThreads.value, 4)
    s.taskDownloadThreads.value = 8
    s.applySelectedTemplate('history')
    assert.equal(s.taskDownloadThreads.value, 8)
    assert.equal(s.templates.value[0].rules.download_threads, undefined)
    await s.createTask()
    let payload = h.calls.filter(([name]) => name === 'create').at(-1)[1]
    assert.equal(payload.download_threads, 8)
    assert.equal(payload.template_id, 'history')
    assert.equal(s.taskDownloadThreads.value, 4)
    await s.openTaskDialog()
    assert.equal(s.taskDownloadThreads.value, 4)
    await s.createTask()
    payload = h.calls.filter(([name]) => name === 'create').at(-1)[1]
    assert.equal(payload.download_threads, 4)
    assert.equal(payload.template_id, undefined)
    await s.openTaskDialog()
    s.taskDownloadThreads.value = 12
    s.taskDialogVisible.value = false
    await s.openTaskDialog()
    assert.equal(s.taskDownloadThreads.value, 4)
    h.unmount()
  })
  await test('download threads require an integer from one to sixteen before sending any creation', async () => {
    const h = harness()
    const s = h.state
    await s.openTaskDialog()
    for (const invalid of [undefined, null, '', '4', 0, -1, 17, 1.5, NaN, Infinity]) {
      s.taskDownloadThreads.value = invalid
      assert.equal(s.canCreateTask.value, false)
      await s.createTask()
    }
    assert.equal(h.calls.some(([name]) => name === 'create'), false)
    for (const count of [1, 16]) {
      await s.openTaskDialog()
      s.taskDownloadThreads.value = count
      assert.equal(s.canCreateTask.value, true)
      await s.createTask()
      const payload = h.calls.filter(([name]) => name === 'create').at(-1)[1]
      assert.equal(payload.download_threads, count)
    }
    h.unmount()
  })
  await test('group totals never block details or leak between two dialogs', async () => {
    const old = deferred()
    const current = { counts: { photos: 30, videos: 10, documents: 6, inexact: false } }
    let calls = 0
    const h = harness({
      GetTgTaskResources: async ({ task_id }) => {
        calls++
        if (task_id === 'old') return old.promise
        if (task_id === 'unavailable') throw new Error('unavailable')
        return { data: current }
      }
    })
    const s = h.state
    await s.openTaskDetail(task('old'))
    assert.equal(s.detailLoading.value, false)
    assert.equal(s.resources.value, undefined)
    s.detailDialogVisible.value = false
    await s.openTaskDetail(task('new'))
    old.resolve({ data: { counts: { photos: 888 } } })
    await tick()
    assert.equal(s.resources.value, current)
    s.refreshTaskDetail([task('new')])
    assert.equal(calls, 2)
    await s.openTaskDetail(task('unavailable'))
    assert.equal(s.resources.value, null)
    assert.equal(s.detailError.value, '')
    h.unmount()
  })
  await test('resource refresh is independent of task state and never replaces the wrong dialog', async () => {
    const later = deferred()
    const requests = []
    const h = harness({
      GetTgTaskResources: async (input) => {
        requests.push(input)
        if (input.refresh) return later.promise
        return { data: { source_title: input.task_id, counts: null, target_error: '权限不足' } }
      }
    })
    const s = h.state
    await s.openTaskDetail(task('first'))
    assert.equal(s.resourcesLoading.value, false)
    const pending = s.refreshResources()
    assert.equal(s.resourcesLoading.value, true)
    s.refreshResources()
    assert.equal(requests.length, 2)
    assert.equal(requests[1].refresh, true)
    s.detailDialogVisible.value = false
    await s.openTaskDetail(task('second'))
    later.resolve({ data: { source_title: 'stale', counts: null } })
    await pending
    assert.equal(s.resources.value.source_title, 'second')
    assert.equal(s.resourcesLoading.value, false)
    assert.equal(s.detailError.value, '')
    h.unmount()
  })
  await test('only re-uploaded media contributes to transfer bars, all receipts count once', async () => {
    const h = harness()
    const s = h.state
    s.detailTask.value = { rules: { publish_mode: 'forward' }, downloaded_count: 51 }
    const media = { forward_via_upload: true, media_type: 'video' }
    s.detailRecords.value = [
      { media_type: 'message', status: 'downloaded', published_message_ids: [28] },
      { ...media, status: 'pending' },
      { ...media, status: 'downloading' },
      { ...media, status: 'downloaded' },
      { ...media, status: 'downloaded', published_message_ids: [31, 32] },
      { ...media, status: 'downloaded', publish_in_progress: true },
      { ...media, status: 'failed' }
    ]
    assert.deepEqual({ ...s.delivery.value.upload }, { total: 6, downloaded: 3, confirmed: 1 })
    assert.equal(s.delivery.value.confirmed, 2)
    assert.equal(s.delivery.value.uncertain, 1)
    assert.equal(s.delivery.value.failed, 1)
    assert.deepEqual(
      s.detailRecords.value.map((row) => s.recordStatusLabel(s.recordStatus(row))),
      ['已转发', '待下载', '下载中', '待上传', '已上传', '待核对', '失败']
    )
    h.unmount()
  })
  await test('new receipts refresh an idle listening task even with unchanged match counts', async () => {
    const t = {
      ...task('monitor'),
      status: 'monitoring',
      target_count: 1,
      rules: { publish_mode: 'forward' }
    }
    let calls = 0
    const h = harness({
      GetTgDownloadTaskDetail: async () => ({
        data: {
          task: t,
          records: [{ message_id: 1, published_message_ids: ++calls === 1 ? [] : [9] }]
        }
      })
    })
    const s = h.state
    await s.openTaskDetail(t)
    s.refreshTaskDetail([{ ...t, forwarded_count: 1 }])
    await tick()
    assert.equal(s.delivery.value.confirmed, 1)
    s.refreshTaskDetail([{ ...t, forwarded_count: 1 }])
    assert.equal(calls, 2)
    h.unmount()
  })
  await test('a retry between polls can change receipts, preview frames and errors without changing the task summary', async () => {
    const taskRow = {
      ...task('same-error'), rules: { publish_mode: 'forward' },
      status: 'error', error: 'request failed', target_count: 3, downloaded_count: 3
    }
    let version = '1'
    let calls = 0
    const h = harness({ GetTgDownloadTaskDetail: async () => {
      calls++
      return { data: { task: { ...taskRow, record_version: version }, records: [
        { message_id: 1, published_message_ids: [101] },
        { message_id: 2, published_message_ids: version === '1' ? [] : [102] },
        { message_id: 3, published_message_ids: [], error: 'poll-' + version }
      ] } }
    } })
    const s = h.state
    await s.openTaskDetail(taskRow)
    assert.equal(s.delivery.value.confirmed, 1)
    for (version of ['2', '2', '3']) {
      s.refreshTaskDetail([{ ...taskRow, record_version: version }])
      await tick()
      assert.equal(s.delivery.value.confirmed, 2)
      assert.equal(s.detailRecords.value[2].error, 'poll-' + version)
    }
    assert.equal(calls, 3)
    h.unmount()
  })
  await test('the board counts whole records, independently of relation filters and previews', async () => {
    const h = harness()
    const s = h.state
    s.detailTask.value = { rules: { publish_mode: 'cover_reply', preview_enabled: true } }
    s.detailRecords.value = [
      {
        message_id: 1,
        media_type: 'image',
        grouped_id: 'album',
        published_message_ids: [11],
        cover_published: true
      },
      {
        message_id: 2,
        media_type: 'image',
        grouped_id: 'album',
        published_message_ids: [12],
        cover_published: true,
        cover_image_confirmed: true
      },
      {
        message_id: 3,
        media_type: 'video',
        published_message_ids: [13, 14],
        preview_published: true
      },
      {
        message_id: 4,
        media_type: 'video',
        published_message_ids: [],
        preview_root_message_id: 15,
        preview_published: false
      },
      { message_id: 5, media_type: 'video', status: 'failed' },
      { message_id: 6, media_type: 'video', publish_in_progress: true }
    ]
    s.filterByAlbum('album')
    assert.equal(s.pageRecords.value.length, 2)
    assert.deepEqual(
      { ...s.delivery.value, upload: { ...s.delivery.value.upload } },
      {
        confirmed: 2,
        excluded: 1,
        videos: 4,
        previews: 1,
        failed: 1,
        uncertain: 1,
        upload: { total: 0, downloaded: 0, confirmed: 0 }
      }
    )
    h.unmount()
  })
  await test('message details page by ten and keep totals across pages and filters', async () => {
    const h = harness()
    const s = h.state
    const records = Array.from({ length: 11 }, (_, i) => ({
      message_id: i + 1,
      grouped_id: i >= 9 ? 'pair' : undefined,
      published_message_ids: [100 + i]
    }))
    s.detailRecords.value = records
    await vue.nextTick()
    assert.deepEqual(s.pageRecords.value, records.slice(0, 10))
    s.recordPage.value = 2
    assert.deepEqual(s.pageRecords.value, [records[10]])
    assert.equal(s.delivery.value.confirmed, 11)
    s.filterByAlbum('pair')
    await vue.nextTick()
    assert.equal(s.recordPage.value, 1)
    assert.deepEqual(s.pageRecords.value, records.slice(9))
    assert.equal(s.delivery.value.confirmed, 11)
    s.detailRelationFilter.value = null
    await vue.nextTick()
    s.recordPage.value = 2
    s.detailRecords.value = records.slice(0, 10)
    await vue.nextTick()
    assert.equal(s.recordPage.value, 1)
    assert.deepEqual(s.pageRecords.value, records.slice(0, 10))
    h.unmount()
  })
  await test('forwarded counts use receipts instead of the internal downloaded flag', async () => {
    const h = harness()
    const s = h.state
    s.detailTask.value = { rules: { publish_mode: 'forward' }, downloaded_count: 5 }
    const row = { status: 'downloaded', media_type: 'message' }
    s.detailRecords.value = [
      row,
      { ...row, publish_in_progress: true },
      { ...row, published_message_ids: [123] },
      { status: 'failed' },
      { status: 'skipped' }
    ]
    assert.equal(s.delivery.value.confirmed, 1)
    assert.equal(s.recordMediaTypeLabel('message'), '文字')
    assert.deepEqual(
      s.detailRecords.value.map((r) => s.recordStatusLabel(s.recordStatus(r))),
      ['待转发', '待核对', '已转发', '失败', '已跳过']
    )
    assert.equal(s.publishReceiptLabel(row), '—')
    assert.equal(s.publishReceiptLabel(s.detailRecords.value[2]), '123')
    s.detailTask.value = { rules: { publish_mode: 'none' } }
    assert.equal(s.recordStatusLabel(s.recordStatus(row)), '已下载')
    h.unmount()
  })
  await test('resuming a forward warns about missing receipts and possible duplicates', async () => {
    let text = ''
    const h = harness({
      confirm: async (message, title) => {
        text = title + message
      }
    })
    await h.state.toggleTaskPause({
      ...task('forward'),
      status: 'paused',
      rules: { publish_mode: 'forward' }
    })
    assert.match(text, /转发.*回执.*重复/)
    assert.doesNotMatch(text, /下载|上传|发布|预览/)
    h.unmount()
  })
  assert.ok(source.includes('v-else-if="needsSender"'))
  console.log(JSON.stringify({ passed: tests.length, tests }, null, 2))
})().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
