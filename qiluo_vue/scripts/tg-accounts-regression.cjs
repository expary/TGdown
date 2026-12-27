const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const root = path.resolve(__dirname, '..')
const ts = require(root + '/node_modules/typescript')
const vue = require(root + '/node_modules/vue')
const results = []
const deferred = () => {
  let resolve, reject
  const promise = new Promise((yes, no) => {
    resolve = yes
    reject = no
  })
  return { promise, resolve, reject }
}
const flush = async () => {
  for (let i = 0; i < 8; i++) await vue.nextTick()
}
function mount(relative, overrides = {}, names = []) {
  const filename = path.join(root, 'src/views/Tg', relative)
  let source = fs.readFileSync(filename, 'utf8').match(/<script setup[^>]*>([\s\S]*?)<\/script>/)[1]
  const ast = ts.createSourceFile(
    filename + '.tsx',
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX
  )
  for (const node of [...ast.statements].reverse()) {
    if (ts.isImportDeclaration(node))
      source = source.slice(0, node.getStart(ast)) + source.slice(node.end)
  }
  const code = ts.transpileModule(source, {
    compilerOptions: {
      module: ts.ModuleKind.None,
      target: ts.ScriptTarget.ES2022,
      jsx: ts.JsxEmit.React
    },
    reportDiagnostics: true
  })
  assert.deepEqual(
    code.diagnostics.filter((d) => d.category === ts.DiagnosticCategory.Error),
    []
  )
  const unmounts = []
  const messages = []
  let tableConfig
  let listCalls = 0
  const scope = vue.effectScope()
  const message = Object.assign(
    (value) => messages.push(['info', value.message]),
    Object.fromEntries(
      ['error', 'success', 'warning', 'info'].map((type) => [
        type,
        (value) => messages.push([type, value])
      ])
    )
  )
  const env = {
    ...require('./tg-template-modules.cjs').loadModule('../../api/tgaccount/names.ts'),
    ref: vue.ref,
    reactive: vue.reactive,
    watch: vue.watch,
    unref: vue.unref,
    computed: vue.computed,
    defineModel: () => vue.ref(false),
    defineExpose: () => {},
    onBeforeUnmount: (fn) => unmounts.push(fn),
    ElMessage: message,
    ElMessageBox: { confirm: async () => {} },
    useTable: (config) => {
      tableConfig = config
      return {
        tableRegister: () => {},
        tableState: {
          dataList: vue.ref([]),
          loading: vue.ref(false),
          total: vue.ref(0),
          page_size: vue.ref(10),
          page_num: vue.ref(1)
        },
        tableMethods: {
          getList: async () => {
            listCalls++
          }
        }
      }
    },
    GetTgAccountList: async () => ({ data: { list: [], total: 0 } }),
    GetTgProfile: async () => ({ data: null }),
    GetTgBotAvatar: async () => ({ data: null }),
    GetTgBotChatAvatar: async () => ({ data: null }),
    GetTgBotChatList: async () => ({ data: { list: [], total: 0 } }),
    SyncTgBotChat: async () => ({ data: '同步完成' }),
    AddTgBotChat: async () => ({ data: '添加成功' }),
    DelTgBotChat: async () => ({}),
    DelTgAccount: async () => ({}),
    AddTgAccount: async () => ({ data: 'Successfully added record with id: 7539461212472251392' }),
    EditTgAccount: async () => ({}),
    CheckTgAccount: async () => ({ data: { status: '0' } }),
    RefreshTgAccountStatus: async () => ({ data: {} }),
    ...overrides
  }
  const state = scope.run(() =>
    new Function(...Object.keys(env), code.outputText + '\nreturn {' + names.join(',') + '}')(
      ...Object.values(env)
    )
  )
  return {
    state,
    messages,
    get config() {
      return tableConfig
    },
    get listCalls() {
      return listCalls
    },
    destroy() {
      for (const fn of unmounts) fn()
      scope.stop()
    }
  }
}
async function test(name, run) {
  await run()
  results.push({ name, passed: true })
  console.log('PASS ' + name)
}
;(async () => {
  await test('new personal accounts use no timestamp and labels follow the Telegram profile', async () => {
    let payload
    const h = mount('TgUser/TgUser.vue', {
      AddTgAccount: async (data) => {
        payload = data
        return { data: 'Successfully added record with id: 7539461212472251392' }
      }
    }, ['addAction', 'loginRef', 'profiles', 'displayName'])
    let title
    h.state.loginRef.value = { open: (_, value) => { title = value } }
    await h.state.addAction()
    assert.deepEqual(payload, { account_type: 'tg' })
    assert.equal(title, '待登录 · 251392')
    const row = { account_type: 'tg', id: '1', name: '新TG账号 1700000000001', display_name: '小林' }
    assert.equal(h.state.displayName(row), '小林')
    h.state.profiles.value['1'] = { display_name: '秋月' }
    assert.equal(h.state.displayName(row), '秋月')
    h.destroy()
  })
  for (const page of ['TgBot/TgBot.vue', 'Account/Account.vue']) {
    await test(page + ' prevents duplicate save and reports mutation failure', async () => {
      const validation = deferred()
      let submits = 0,
        mutations = 0
      const harness = mount(
        page,
        {
          EditTgAccount: async () => {
            mutations++
            throw new Error('模拟保存失败')
          }
        },
        ['action', 'writeRef', 'save', 'saveLoading', 'dialogVisible']
      )
      const s = harness.state
      s.action({ id: '123', account_type: 'tg' }, 'edit')
      s.writeRef.value = {
        submit: async () => {
          submits++
          return validation.promise
        }
      }
      const saving = s.save()
      await s.save()
      assert.equal(s.saveLoading.value, true)
      assert.equal(submits, 1)
      validation.resolve({ name: '修改名称', id: 'wrong-id' })
      await saving
      assert.equal(mutations, 1)
      assert.equal(s.saveLoading.value, false)
      assert.equal(s.dialogVisible.value, true)
      assert(harness.messages.some(([type, text]) => type === 'error' && text === '模拟保存失败'))
      harness.destroy()
    })
    await test(page + ' closes during validation without mutation', async () => {
      const validation = deferred()
      let mutations = 0
      const harness = mount(
        page,
        {
          EditTgAccount: async () => {
            mutations++
          }
        },
        ['action', 'writeRef', 'save', 'dialogVisible']
      )
      const s = harness.state
      s.action({ id: '123' }, 'edit')
      s.writeRef.value = { submit: () => validation.promise }
      const saving = s.save()
      s.dialogVisible.value = false
      validation.resolve({ name: '修改名称' })
      await saving
      assert.equal(mutations, 0)
      harness.destroy()
    })
  }
  for (const page of ['TgUser/TgUser.vue', 'TgBot/TgBot.vue', 'Account/Account.vue']) {
    await test(page + ' deletion failure stays distinct from cancellation', async () => {
      const confirmation = deferred()
      let confirms = 0,
        deletions = 0
      const harness = mount(
        page,
        {
          ElMessageBox: {
            confirm: () => {
              confirms++
              return confirmation.promise
            }
          },
          DelTgAccount: async () => {
            deletions++
            throw new Error('模拟删除失败')
          }
        },
        ['delAction', 'deletingIds']
      )
      const s = harness.state
      const row = { id: '123' }
      const deleting = s.delAction(row)
      await s.delAction(row)
      assert.equal(confirms, 1)
      confirmation.resolve()
      await deleting
      assert.equal(deletions, 1)
      assert.equal(s.deletingIds.size, 0)
      assert(harness.messages.some(([type, text]) => type === 'error' && text === '模拟删除失败'))
      assert(!harness.messages.some(([, text]) => text === '已取消'))
      harness.destroy()
    })
    await test(page + ' rejects stale account list results', async () => {
      const first = deferred(),
        second = deferred()
      let count = 0
      const harness = mount(page, {
        GetTgAccountList: () => (++count === 1 ? first.promise : second.promise)
      })
      const old = harness.config.fetchDataApi().catch((e) => e)
      const latest = harness.config.fetchDataApi()
      second.resolve({ data: { list: [{ id: 'new' }], total: 1 } })
      assert.equal((await latest).list[0].id, 'new')
      first.resolve({ data: { list: [{ id: 'old' }], total: 1 } })
      assert((await old) instanceof Error)
      harness.destroy()
    })
  }
  await test('BotChats ignores robot A response after opening robot B', async () => {
    const a = deferred(),
      b = deferred()
    const h = mount(
      'TgBot/components/BotChats.vue',
      {
        GetTgBotChatList: ({ bot_id }) => (bot_id === 'a' ? a.promise : b.promise)
      },
      ['open', 'dataList', 'loading']
    )
    h.state.open('a', 'A')
    h.state.open('b', 'B')
    b.resolve({ data: { list: [{ id: 'b', chat_id: '-2', avatar_data_url: 'cached' }], total: 1 } })
    await flush()
    a.resolve({ data: { list: [{ id: 'a', chat_id: '-1', avatar_data_url: 'cached' }], total: 1 } })
    await flush()
    assert.equal(h.state.dataList.value[0].id, 'b')
    assert.equal(h.state.loading.value, false)
    h.destroy()
  })
  await test('BotChats ignores old sync completion after reopening same robot', async () => {
    const old = deferred(),
      latest = deferred()
    let count = 0
    const h = mount(
      'TgBot/components/BotChats.vue',
      {
        SyncTgBotChat: () => (++count === 1 ? old.promise : latest.promise)
      },
      ['open', 'handleSync', 'visible', 'syncLoading', 'syncResult']
    )
    const s = h.state
    s.open('a', 'A')
    await flush()
    const first = s.handleSync()
    s.visible.value = false
    s.open('a', 'A')
    await flush()
    const second = s.handleSync()
    old.resolve({ data: '旧结果' })
    await first
    assert.equal(s.syncLoading.value, true)
    assert.equal(s.syncResult.value, '')
    latest.resolve({ data: '新结果' })
    await second
    assert.equal(s.syncResult.value, '新结果')
    assert.equal(s.syncLoading.value, false)
    h.destroy()
  })
  await test('BotChats does not delete after confirmation from a closed dialog', async () => {
    const confirmation = deferred()
    let deletions = 0
    const h = mount(
      'TgBot/components/BotChats.vue',
      {
        ElMessageBox: { confirm: () => confirmation.promise },
        DelTgBotChat: async () => {
          deletions++
        }
      },
      ['open', 'delAction', 'visible']
    )
    h.state.open('a', 'A')
    const pending = h.state.delAction({ id: 'chat', title: '测试' })
    h.state.visible.value = false
    h.state.open('a', 'A')
    confirmation.resolve()
    await pending
    assert.equal(deletions, 0)
    h.destroy()
  })
  await test('BotChats stops queued avatar requests when closed and retries interrupted rows', async () => {
    const requests = []
    const rows = Array.from({ length: 8 }, (_, i) => ({ id: String(i), chat_id: String(-100 - i) }))
    const h = mount(
      'TgBot/components/BotChats.vue',
      {
        GetTgBotChatList: async () => ({
          data: { list: rows.map((row) => ({ ...row })), total: rows.length }
        }),
        GetTgBotChatAvatar: (input) => {
          const d = deferred()
          requests.push({ ...input, ...d })
          return d.promise
        }
      },
      ['open', 'visible']
    )
    h.state.open('a', 'A')
    await flush()
    assert.equal(requests.length, 3)
    h.state.visible.value = false
    for (const r of [...requests]) r.resolve({ data: null })
    await flush()
    assert.equal(requests.length, 3)
    h.state.open('a', 'A')
    await flush()
    assert.equal(requests.length, 6)
    assert(
      requests.slice(3).every((r) => requests.slice(0, 3).some((old) => old.chat_id === r.chat_id))
    )
    h.destroy()
    for (const r of requests) r.resolve({ data: null })
    await flush()
  })
  await test('BotChats retries failed photos but keeps a confirmed empty photo until sync', async () => {
    const requests = []
    const h = mount(
      'TgBot/components/BotChats.vue',
      {
        GetTgBotChatList: async () => ({
          data: { list: [{ chat_id: '-1' }, { chat_id: '-2' }], total: 2 }
        }),
        GetTgBotChatAvatar: async ({ chat_id }) => {
          requests.push(chat_id)
          if (requests.length === 1) throw new Error('offline')
          return { data: requests.length === 2 ? null : 'photo' + chat_id }
        }
      },
      ['open', 'visible', 'dataList', 'handleSync']
    )
    h.state.open('a', 'A')
    await flush()
    h.state.visible.value = false
    h.state.open('a', 'A')
    await flush()
    assert.deepEqual(requests, ['-1', '-2', '-1'])
    assert.equal(h.state.dataList.value[0].avatar_data_url, 'photo-1')
    await h.state.handleSync()
    await flush()
    assert.equal(h.state.dataList.value[1].avatar_data_url, 'photo-2')
    h.destroy()
  })
  await test('BotChats drops pending list after unmount', async () => {
    const pending = deferred()
    const h = mount('TgBot/components/BotChats.vue', { GetTgBotChatList: () => pending.promise }, [
      'open',
      'dataList'
    ])
    h.state.open('a', 'A')
    h.destroy()
    pending.resolve({ data: { list: [{ id: 'late' }], total: 1 } })
    await flush()
    assert.equal(h.state.dataList.value.length, 0)
  })
  for (const form of ['TgBot/components/Write.vue', 'Account/components/Write.vue']) {
    await test(form + ' omits unchanged credentials and response-only fields', async () => {
      const values = {}
      const row = {
        id: '123',
        name: '原名称',
        account_type: form.startsWith('TgBot') ? 'bot' : 'tg',
        api_hash: 'masked-api-hash',
        bot_token: 'masked-bot-token',
        phone: '+123',
        session_path: 'private-session'
      }
      const h = mount(
        form,
        {
          defineProps: () => vue.reactive({ currentRow: row, actionType: 'edit' }),
          useMediaQuery: () => vue.ref(false),
          useValidator: () => ({ required: () => ({ required: true }) }),
          useForm: () => ({
            formRegister: () => {},
            formMethods: {
              setValues: (data) => Object.assign(values, data),
              getFormData: async () => ({
                ...values,
                session_path: 'should-never-submit',
                created_at: 'server-time'
              }),
              getElFormExpose: async () => ({ validate: async () => true })
            }
          })
        },
        ['submit']
      )
      assert.notEqual(values.api_hash, 'masked-api-hash')
      assert.notEqual(values.bot_token, 'masked-bot-token')
      const payload = await h.state.submit()
      assert.equal(payload.id, '123')
      assert.equal(payload.session_path, undefined)
      assert.equal(payload.created_at, undefined)
      assert.equal(payload.api_hash, undefined)
      assert.equal(payload.bot_token, undefined)
      h.destroy()
    })
  }
  await test('proxy draft checks leave saved history unchanged and saved checks preserve drafts', async () => {
    let reads = 0
    const calls = []
    const h = mount(
      'Proxy/Proxy.vue',
      {
        onMounted: () => {},
        GetTgProxy: async () => ({
          data: {
            host: 'saved.example',
            username: 'saved',
            port: 1080,
            has_password: true,
            last_latency: ++reads
          }
        }),
        TestTgProxy: async (draft) => {
          calls.push(draft.host)
          return { data: { ok: true, message: 'draft ok' } }
        },
        TestSavedTgProxy: async (...args) => {
          assert.equal(args.length, 0)
          calls.push('saved')
          return { data: { ok: true, message: 'saved ok' } }
        }
      },
      ['load', 'form', 'handleTest', 'handleTestSaved', 'lastLatency', 'busy']
    )
    const s = h.state
    await s.load()
    s.form.value.host = 'draft.example'
    s.form.value.password = 'mock-draft'
    await s.handleTest()
    assert.equal(reads, 1)
    assert.equal(s.lastLatency.value, 1)
    await s.handleTestSaved()
    assert.equal(s.lastLatency.value, 2)
    assert.deepEqual(calls, ['draft.example', 'saved'])
    assert.equal(s.form.value.host, 'draft.example')
    assert.equal(s.form.value.password, 'mock-draft')
    assert.equal(s.busy.value, false)
    h.destroy()
  })
  await test('proxy password clearing is explicit and existing values are never re-posted', async () => {
    const saved = []
    const h = mount(
      'Proxy/Proxy.vue',
      {
        onMounted: () => {},
        GetTgProxy: async () => ({
          data: { host: 'saved.example', username: 'demo', port: 1080, has_password: true }
        }),
        SaveTgProxy: async (payload) => saved.push(payload)
      },
      ['load', 'clearPassword', 'handleSave']
    )
    await h.state.load()
    await h.state.handleSave()
    h.state.clearPassword.value = true
    await h.state.handleSave()
    assert.equal(saved[0].password, undefined)
    assert.equal(saved[1].password, '')
    h.destroy()
  })
  await test('group refresh follows continuation pages before replacing the selector', async () => {
    const file = fs.readFileSync(path.join(root, 'src/api/tglogin/index.ts'), 'utf8')
    const { outputText } = ts.transpileModule(file, {
      compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
    })
    const api = {}
    const calls = []
    const responses = [{ continuation: 'next' }, [{ peer_id: '-42' }], [], { continuation: 'n' }, { continuation: 'n' }]
    const get = async ({ params }) => {
      calls.push(params)
      return { data: responses.shift() }
    }
    new Function('exports', 'require', outputText)(api, () => ({ default: { get } }))
    const result = await api.GetTgGroups({ id: '7', refresh: true })
    assert.deepEqual(result.data, [{ peer_id: '-42' }])
    assert.equal(calls[1].continuation, 'next')
    assert.equal(calls[1].id, '7')
    assert.deepEqual((await api.GetTgGroups({ id: '7' })).data, [])
    await assert.rejects(api.GetTgGroups({ id: '7' }), /群组同步未完成/)
  })
  if (process.env.TG_AUDIT_REPORT)
    fs.writeFileSync(
      process.env.TG_AUDIT_REPORT,
      JSON.stringify({ passed: results.length, results }, null, 2)
    )
  console.log(JSON.stringify({ passed: results.length, failed: 0 }))
})().catch((error) => {
  console.error(error.stack)
  process.exitCode = 1
})
