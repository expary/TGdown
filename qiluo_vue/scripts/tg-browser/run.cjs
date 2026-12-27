// Optional Playwright regression suite. Run from qiluo_vue with node scripts/tg-browser/run.cjs.
const assert = require('node:assert/strict')
const path = require('node:path')
const { chromium } = require('playwright-core')

const report = { tests: [], pageErrors: [], unexpectedApi: [] }
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
const ok = (data) => ({ code: 200, message: 'ok', data })
const accounts = ['A', 'B'].map((id, index) => ({
  id,
  account_type: 'tg',
  name: '账号' + id,
  status: '0',
  phone: '',
  api_id: 0,
  api_hash: '',
  bot_token: '',
  session_path: '',
  remark: ''
}))
const group = (id) => ({
  peer_id: id,
  chat_type: 'channel',
  title: '群组' + id,
  username: '',
  joined: true
})
const proxy = {
  id: '1',
  enable: '1',
  proxy_type: 'socks5',
  host: 'saved.example',
  port: 1080,
  username: 'saved-user',
  has_password: true,
  remark: 'saved remark',
  last_check_ok: '0',
  last_latency: 0
}
const direct = {
  account: { ok: true, latency_ms: 86, message: '可直连' },
  bot: { ok: false, latency_ms: 5000, message: '连接超时' }
}
const appConfig = {
  id: '1',
  configured: true,
  app_id: 2040,
  effective_app_id: 2040,
  using_fallback: false,
  app_hash: '****masked',
  remark: 'saved app'
}
async function run(origin) {
  const browser = await chromium.launch({
    executablePath: process.env.TG_BROWSER_EXECUTABLE,
    headless: true
  })
  async function test(name, body) {
    const page = await browser.newPage({
      viewport: { width: 1440, height: 1100 },
      serviceWorkers: 'block'
    })
    page.setDefaultTimeout(12000)
    page.on('pageerror', (error) => report.pageErrors.push({ test: name, error: error.message }))
    let handler
    const calls = []
    await page.route('**/*', (route) => {
      const u = new URL(route.request().url())
      if (
        u.origin === origin &&
        route.request().method() === 'GET' &&
        !u.pathname.startsWith('/api/')
      )
        return route.continue()
      return route.abort()
    })
    await page.route(origin + '/api/**', async (route) => {
      const request = route.request()
      const url = new URL(request.url())
      calls.push({ path: url.pathname, method: request.method() })
      const result = await handler?.(url, request)
      if (result) {
        if (result.abort) return route.abort(result.abort)
        if (result.delay) await delay(result.delay)
        return route.fulfill({ status: result.status || 200, json: result.json || ok(result.data) })
      }
      const p = url.pathname
      let data
      if (p === '/api/tg/account/list') data = { list: accounts, total: accounts.length }
      else if (p.endsWith('/keyword-libraries') || p.endsWith('/templates') || p.endsWith('/tasks'))
        data = { list: [] }
      else if (p.endsWith('/avatar') || p.endsWith('/chat_avatar')) data = null
      else if (p.endsWith('/tasks/resources')) data = null
      else if (p.endsWith('/profile')) data = { avatar_data_url: null }
      else if (p.endsWith('/proxy/test_direct')) data = direct
      else {
        report.unexpectedApi.push({ test: name, path: p })
        return route.fulfill({ status: 500, json: { message: 'Unexpected mock request' } })
      }
      return route.fulfill({ json: ok(data) })
    })
    const open = async (component, responder) => {
      handler = responder
      await page.goto(origin + '/scripts/tg-browser/index.html?component=' + component, {
        waitUntil: 'domcontentloaded',
        timeout: 120000
      })
      await page.waitForFunction(() => window.auditReady, {}, { timeout: 120000 })
    }
    try {
      await body({ page, open, calls })
      report.tests.push({ name, passed: true })
      console.log('PASS ' + name)
    } catch (error) {
      report.tests.push({ name, passed: false, error: error.message })
      console.log('FAIL ' + name + ' ' + error.message)
    } finally {
      await page.close()
    }
  }
  try {
    await test('task and relationship windows stay bounded during search and polling', async ({ page, open }) => {
      await page.setViewportSize({ width: 1258, height: 960 })
      const client = await page.context().newCDPSession(page)
      const groups = Array.from({ length: 1000 }, (_, i) => String(9223372036854700000n + BigInt(i)))
      const task = (n) => ({
        task_id: String(n), account_id:'A', peer_id: '-100'+n, chat_type:'channel', monitor:false,
        status:'completed', template_name:'模板-'+n, order:'asc', target_count:5000,
        forwarded_count:5000, record_version:'r1', rules:{ publish_mode:'forward',preview_enabled:false }
      })
      let total = 20
      const details = []
      const samples = []
      const lists = []
      await open('download', async (url) => {
        const params = Object.fromEntries(url.searchParams)
        if (url.pathname.endsWith('/tasks')) {
          const count = params.keyword ? 1 : total
          const offset = (Number(params.page) - 1) * 20
          const data = {total:count, page:Number(params.page), list:Array.from({ length:Math.min(20,count-offset) }, (_,i) => task(params.keyword ? 499 : offset+i+1))}
          lists.push({params,bytes:Buffer.byteLength(JSON.stringify(ok(data)))})
          return {data}
        }
        if (url.pathname.endsWith('/tasks/detail')) {
          details.push(params)
          const offset = (Number(params.page) - 1) * 10
          const selected = params.grouped_id ? groups.indexOf(params.grouped_id) * 5 : 0
          const matched = params.grouped_id ? 5 : params.reply_to_message_id ? 2 : 5000
          const records = Array.from({length:Math.min(10,matched)},(_,i) => {
            const id = Number(params.reply_to_message_id || selected + offset + 1)+i
            return {message_id:id,record_id:id,media_type:'video',file_name:'clip.mp4',status:'downloaded',grouped_id:groups[Math.floor((id-1)/5)],reply_to_message_id:id>1?id-1:null,published_message_ids:[20000+id]}
          })
          const album_page=Number(params.album_page), reply_page=Number(params.reply_page)
          return {data:{task:task(1),total:5000,matched,records,page:Number(params.page),
            delivery:{confirmed:5000,excluded:0,videos:5000,previews:0,failed:0,uncertain:0,upload:{total:0,downloaded:0,confirmed:0}},
            albums:groups.slice((album_page-1)*10,album_page*10).map((group_id)=>({group_id,count:5,total_size:5})),
            album_page,album_total:1000,album_items:5000,album_sizes:Object.fromEntries(records.map((r)=>[r.grouped_id,5])),
            replies:Array.from({length:10},(_,i)=>({message_id:2+i+(reply_page-1)*10,reply_to_message_id:1+i+(reply_page-1)*10,target_exists:true})),
            reply_page,reply_total:4999,reply_targets:records.map((r)=>r.reply_to_message_id).filter(Boolean)}}
        }
      })
      const cards = page.locator('.tg-download__task')
      await cards.nth(19).waitFor()
      const refresh = page.getByRole('button',{name:'刷新任务'})
      const capture = async () => {
        await page.waitForTimeout(250)
        await client.send('HeapProfiler.collectGarbage')
        await client.send('HeapProfiler.collectGarbage')
        const heap = await client.send('Runtime.getHeapUsage')
        samples.push({total,bytes:lists.at(-1).bytes,nodes:await page.locator('*').count(),heapMiB: +(heap.usedSize/1048576).toFixed(2)})
        assert.equal(await cards.count(),20)
      }
      await capture()
      for(total of [100,500]) {
        await refresh.click()
        await page.locator('.tg-download__task-pages .el-pagination__total').filter({hasText:String(total)}).waitFor()
        await capture()
      }
      console.log('Task windows', JSON.stringify(samples))
      assert.equal(lists[0].params.view,'download')
      await page.locator('.tg-download__task-pages .btn-next').click()
      await cards.first().getByText('模板：模板-21',{exact:true}).waitFor()
      const search = page.getByPlaceholder('搜索任务 ID、账号、群组或状态')
      await search.fill('模板-499')
      await cards.first().getByText('模板：模板-499',{exact:true}).waitFor()
      assert.equal(await cards.count(),1)
      assert.equal(lists.at(-1).params.page,'1')
      await search.fill('')
      await cards.nth(19).waitFor()
      await cards.first().getByRole('button',{name:'转发记录'}).click()
      const detail = page.locator('.tg-download__detail')
      const rows = detail.locator('.el-table__body-wrapper .el-table__row')
      const chips = detail.locator('.tg-download__album-chip')
      const replies = detail.locator('.tg-download__reply-item')
      await rows.nth(9).waitFor()
      assert.equal(await rows.count(),10)
      assert.equal(await chips.count(),10)
      assert.equal(await replies.count(),0)
      console.log('Task detail nodes',await detail.locator('*').count())
      await detail.locator('.el-pagination').last().locator('.btn-next').click()
      await rows.first().getByText('11', { exact: true }).waitFor()
      assert.equal(details.at(-1).page,'2')
      await detail.locator('.tg-download__album-panel .btn-next').click()
      await detail.getByTitle('相册组 '+groups[10]+'，5 项',{exact:true}).waitFor()
      await chips.first().click()
      await detail.getByText('共 5 条',{exact:true}).waitFor()
      assert.equal(details.at(-1).grouped_id,groups[10])
      await detail.locator('summary').click()
      await replies.nth(9).waitFor()
      assert.equal(await replies.count(),10)
      const panel = detail.locator('.tg-download__reply-panel')
      await panel.locator('.btn-next').click()
      await panel.locator('.el-pager .is-active').filter({hasText:'2'}).waitFor()
      await replies.first().getByText('消息 #12 回复 #11', { exact: true }).waitFor()
      assert.equal(details.at(-1).reply_page,'2')
      assert.equal(await replies.count(),10)
      console.log('Reply panel with 4999 replies at 1258px', await panel.evaluate((el) => el.offsetHeight))
      await replies.first().getByRole('button').click()
      await detail.getByText('共 2 条',{exact:true}).waitFor()
      await detail.getByRole('button',{name:'显示全部记录'}).click()
      await rows.nth(9).waitFor()
      const before=details.length
      const poll = page.waitForRequest((r)=>new URL(r.url()).pathname.endsWith('/tasks'))
      await poll
      await page.waitForTimeout(300)
      assert.equal(details.length,before)
      assert.equal(lists.at(-1).params.selected_task_id,'1')
    })
    await test('daily sending applies to the entire backlog and remains editable in monitor-only mode', async ({ page, open }) => {
      const saves = []
      await page.setViewportSize({ width: 1258, height: 960 })
      await open('templates', async (url, request) => {
        if (url.pathname.endsWith('/templates/save')) {
          saves.push(request.postDataJSON())
          return { data: {id:'daily'} }
        }
      })
      for (const mode of ['下载后发布','原样转发']) {
        await page.getByText('新建模板', {exact:true}).click()
        const dialog = page.getByRole('dialog')
        await dialog.getByPlaceholder('模板名称').fill('每日发布')
        const field = dialog.getByRole('spinbutton', { name: '每日转发数量' })
        assert.equal(await field.count(), 0)
        await dialog.getByText(mode, {exact:true}).click()
        assert.equal(await dialog.getByRole('radio', { name:'全部历史' }).isChecked(),true)
        assert.equal(await field.inputValue(), '50')
        await field.fill('17')
        await field.blur()
        assert.equal(await dialog.getByText(/回溯媒体数量|回溯消息数量/).count(), 0)
        if (mode === '原样转发') {
          await dialog.getByText('仅监听新消息', {exact:true}).click()
          assert.equal(await field.inputValue(),'17')
          assert.equal(await dialog.getByText('历史回溯').count(),0)
        } else if (process.env.TG_QA_OUTPUT) {
          await page.screenshot({ animations: 'disabled',path:path.join(process.env.TG_QA_OUTPUT,'daily.png') })
        }
        await dialog.getByRole('button', {name:'保存模板'}).click()
        await dialog.waitFor({ state:'hidden' })
        const saved = saves.at(-1)
        assert.equal(saved.rules.daily_forward_limit,17)
        assert.equal(saved.initial_limit,50)
        assert.equal(saved.rules.download_mode,mode === '原样转发' ? 'monitor' : 'both')
        if (mode !== '原样转发') assert.equal(saved.rules.backfill_mode,'all')
      }
    })
    await test('cover dialog saves separate frame and original reply limits and cancels safely', async ({
      page,
      open
    }) => {
      let saved
      await page.setViewportSize({ width: 1258, height: 960 })
      await open('templates', async (url, request) => {
        if (url.pathname.endsWith('/templates/save')) {
          saved = { ...request.postDataJSON(), id: '42' }
          return { data: saved }
        }
        if (url.pathname.endsWith('/templates')) return { data: { list: saved ? [saved] : [] } }
      })
      const dialog = page.locator('.tg-template__dialog')
      const popup = page.getByRole('dialog', { name: '封面设置', exact: true })
      const tab = (name) => dialog.getByRole('tab', { name, exact: true }).click()
      const select = async (scope, label, name) => {
        const combo = page.getByRole('combobox', { name: label, exact: true })
        await scope.locator('.el-select__wrapper').filter({ has: combo }).click()
        const listId = await combo.getAttribute('aria-controls')
        await page.locator('#' + listId).getByRole('option', { name, exact: true }).click()
      }
      const form = () => select(dialog, '发布形式', '封面和文案，视频作为回复')
      const configure = () => dialog.getByRole('button', { name: '封面设置' }).click()
      const count = popup.getByRole('spinbutton', { name: '封面张数' })
      const limit = popup.getByRole('spinbutton', { name: '回复原图上限' })
      const change = async (input, value) => {
        await input.fill(value)
        await input.blur()
      }
      const finish = async (name = '应用设置') => {
        await popup.getByRole('button', { name, exact: true }).click()
        await popup.waitFor({ state: 'hidden' })
      }
      const save = async () => {
        await dialog.getByRole('button', { name: '保存模板' }).click()
        await dialog.waitFor({ state: 'hidden' })
      }
      const edit = async () => {
        await page.getByRole('article', { name: saved.name }).getByText('编辑').click()
        await tab('发布设置')
        await configure()
      }
      await page.getByText('新建模板', { exact: true }).click()
      await dialog.getByPlaceholder('模板名称').fill('封面取帧测试')
      await dialog.getByText('下载后发布', { exact: true }).click()
      await tab('发布设置')
      await form()
      assert.equal(await count.inputValue(), '4')
      await change(count, '1')
      await finish('取消')
      await dialog.getByText('合并为相册发布', { exact: true }).waitFor()
      await form()
      assert.equal(await count.inputValue(), '4')
      await change(count, '')
      assert.equal(await popup.getByRole('button', { name: '应用设置' }).isDisabled(), true)
      await change(count, '6')
      await popup.getByText('生成新封面，视频和原图同组回复').click()
      await popup.getByText(/视频和保留的原图按原顺序组成一个相册/).waitFor()
      assert.equal(await limit.count(), 0)
      await page.setViewportSize({ width: 803, height: 780 })
      await select(popup, '封面比例', '保持原始比例')
      assert.ok(await popup.evaluate((el) => el.scrollWidth <= el.clientWidth))
      if (process.env.TG_QA_OUTPUT) {
        await page.screenshot({ animations: 'disabled', path: path.join(process.env.TG_QA_OUTPUT, 'mixed-reply.png') })
      }
      await page.setViewportSize({ width: 1258, height: 960 })
      await change(count, '2')
      await popup.getByText('全部原图').click()
      await change(limit, '3')
      if (process.env.TG_QA_OUTPUT) {
        await page.screenshot({ animations: 'disabled', path: path.join(process.env.TG_QA_OUTPUT, 'cover-mode.png') })
      }
      await finish()
      assert.equal(saved, undefined)
      await tab('文案与封面')
      await dialog.locator('#pane-caption').getByText('生成 2 张新封面 · 视频与前 3 张原图同组回复').waitFor()
      await configure()
      await change(count, '7')
      await finish('取消')
      await save()
      await page.getByRole('article', { name: saved.name }).getByText('生成 2 张新封面 · 视频与前 3 张原图同组回复').waitFor()
      assert.equal(saved.rules.publish_mode, 'cover_reply')
      assert.equal(saved.rules.cover_source, 'video_reply')
      assert.equal(saved.rules.cover_count, 2)
      assert.equal(saved.rules.cover_reply_image_limit, 3)
      assert.equal(saved.rules.cover_layout, 'original')
      assert.equal(saved.rules.video_mode, 'compatible')
      assert.equal(saved.rules.preview_enabled, false)
      await edit()
      assert.equal(await count.inputValue(), '2')
      assert.equal(await limit.inputValue(), '3')
      await popup.getByText('生成新封面，不发原图').click()
      await popup.getByText(/只将视频整组回复到新封面/).waitFor()
      assert.equal(await limit.count(), 0)
      await change(count, '12')
      await finish()
      await save()
      assert.equal(saved.rules.cover_source, 'video')
      assert.equal(saved.rules.cover_count, 12)
      assert.equal(saved.rules.cover_reply_image_limit, undefined)
      await edit()
      await popup.getByText('使用原图作封面').click()
      await popup.getByText('没有原图时从视频取帧').click()
      await finish()
      await save()
      assert.equal(saved.rules.cover_source, 'original')
      await edit()
      await popup.locator('.el-switch').click()
      await finish()
      await save()
      assert.equal(saved.rules.cover_source, 'none')
      await edit()
      await popup.locator('.el-switch').click()
      await finish()
      await save()
      assert.equal(saved.rules.cover_source, 'auto')
    })
    await test('publishing template saves compatibility settings without modifying hashes', async ({
      page,
      open
    }) => {
      let saved
      await open('templates', async (url, request) => {
        if (url.pathname.endsWith('/templates/save')) {
          saved = request.postDataJSON()
          return { data: 'saved' }
        }
      })
      const text = (name) => page.getByText(name, { exact: true })
      await text('新建模板').click()
      await page.getByPlaceholder('模板名称').fill('兼容性验证')
      await text('下载后发布').click()
      await page.getByRole('tab', { name: '发布设置' }).click()
      const publishing = page.getByRole('tabpanel', { name: '发布设置' })
      await publishing.getByText('兼容播放（推荐）', { exact: true }).first().waitFor()
      await publishing.getByText(/Telegram 可播放的视频保留原画质/).waitFor()
      const sending = publishing.locator('.tg-template__field').filter({ hasText: '视频发送方式' })
      await sending.getByText('文件', { exact: true }).click()
      await publishing.getByText('作为文件发送时保留原件。').waitFor()
      await sending.getByText('视频', { exact: true }).click()
      await publishing.getByText(/不重新编码画面/).waitFor()
      if (process.env.TG_QA_OUTPUT)
        await page.screenshot({ animations: 'disabled', path: path.join(process.env.TG_QA_OUTPUT, 'video-mode.png') })
      await page.getByText('静态 WebP 可转为 JPEG').waitFor()
      await page.getByText('JPEG 不保留透明度').waitFor()
      await page.getByRole('tab', { name: '文件处理' }).click()
      const fileOptions = page.getByRole('tabpanel', { name: '文件处理' })
      await fileOptions.getByText(/不重新编码画面/).waitFor()
      const selectVideoMode = async (panel, name) => {
        const field = panel.locator('.tg-template__field').filter({ hasText: '视频处理' })
        await field.locator('.el-select__wrapper').click()
        const listId = await field.getByRole('combobox').getAttribute('aria-controls')
        await page.locator('#' + listId).getByRole('option', { name, exact: true }).click()
      }
      await selectVideoMode(fileOptions, '强制转码为 MP4')
      await fileOptions.getByText(/所有视频都会重新编码/).waitFor()
      await page.getByRole('tab', { name: '发布设置' }).click()
      await publishing.getByText(/所有视频都会重新编码/).waitFor()
      await selectVideoMode(publishing, '兼容播放（推荐）')
      await text('只下载').click()
      await page.getByRole('tab', { name: '文件处理' }).click()
      await fileOptions.getByText('保留原格式', { exact: true }).first().waitFor()
      await text('下载后发布').click()
      await page.getByRole('tab', { name: '文件处理' }).click()
      await fileOptions.getByText(/不重新编码画面/).waitFor()
      await text('计算 SHA-256').first().waitFor()
      await page.getByText('旧模板的哈希修改选项已停用').waitFor()
      assert.equal(await text('修改文件哈希').count(), 0)
      await text('保存模板').click()
      await page.getByText('模板已保存').first().waitFor()
      assert.equal(saved.rules.video_mode, 'compatible')
      assert.equal(saved.rules.checksum_mode, 'sha256')
      assert.equal(saved.rules.checksum_rewrite, false)
      assert.equal(saved.rules.cleanup_local_files, false)
    })
    await test('proxy preserves draft on success and failure and preserves saved remark', async ({
      page,
      open
    }) => {
      let mode = 'success'
      let saved
      await open('proxy', async (url, request) => {
        if (url.pathname.endsWith('/proxy/get')) return { data: proxy }
        if (url.pathname.endsWith('/proxy/test'))
          return mode === 'success'
            ? { data: { ok: true, message: '模拟检测成功', latency_ms: 5 } }
            : { status: 500, json: { message: '模拟连接失败' } }
        if (url.pathname.endsWith('/proxy/save')) {
          saved = request.postDataJSON()
          return { data: 'saved' }
        }
      })
      const host = page.getByPlaceholder('如 127.0.0.1 或 example.com')
      await host.waitFor()
      await page.waitForFunction(
        () =>
          document.querySelector('input[placeholder="如 127.0.0.1 或 example.com"]').value ===
          'saved.example'
      )
      await host.fill('draft.example')
      const secret = page.locator('input[type="password"]')
      await secret.fill('mock-draft')
      const remark = page.locator('textarea')
      for (const result of ['模拟检测成功', '模拟连接失败']) {
        await page.getByRole('button', { name: '测试草稿', exact: true }).click()
        await page.getByText(result, { exact: true }).first().waitFor()
        await page.waitForFunction(
          () => !document.querySelector('input[placeholder="如 127.0.0.1 或 example.com"]').disabled
        )
        assert.equal(await host.inputValue(), 'draft.example')
        assert.equal(await secret.inputValue(), 'mock-draft')
        assert.equal(await remark.inputValue(), 'saved remark')
        mode = 'failure'
      }
      await page.getByRole('button', { name: '保存', exact: true }).click()
      await page.waitForFunction(
        () =>
          document.querySelector('input[placeholder="如 127.0.0.1 或 example.com"]').value ===
          'saved.example'
      )
      assert.equal(saved.remark, 'saved remark')
      assert.equal(saved.host, 'draft.example')
    })
    await test('saved proxy check retains the unsaved draft and sends no draft body', async ({
      page,
      open,
      calls
    }) => {
      let body = 'unset'
      await open('proxy', async (url, request) => {
        if (url.pathname.endsWith('/proxy/get')) return { data: proxy }
        if (url.pathname.endsWith('/proxy/test_saved')) {
          body = request.postData()
          return { data: { ok: true, message: '模拟已保存代理成功', latency_ms: 5 } }
        }
      })
      const host = page.getByPlaceholder('如 127.0.0.1 或 example.com')
      await page.waitForFunction(
        () =>
          document.querySelector('input[placeholder="如 127.0.0.1 或 example.com"]')?.value ===
          'saved.example'
      )
      await host.fill('draft.example')
      await page.getByRole('button', { name: '测试已保存配置', exact: true }).click()
      await page
        .getByText(/已保存配置 · 模拟已保存代理成功/)
        .first()
        .waitFor()
      assert.equal(await host.inputValue(), 'draft.example')
      assert.ok(!body || body === '{}')
      assert.equal(calls.filter((c) => c.path.endsWith('/proxy/test_saved')).length, 1)
    })
    await test('server direct check is independent of proxy drafts, can fail and retry', async ({
      page,
      open,
      calls
    }) => {
      const requests = []
      await page.setViewportSize({ width: 1088, height: 960 })
      await open('proxy', async (url, request) => {
        if (url.pathname.endsWith('/proxy/get')) return { data: proxy }
        if (!url.pathname.endsWith('/proxy/test_direct')) return
        requests.push([request.method(), request.postData(), url.search])
        if (requests.length === 1) return { data: direct }
        if (requests.length === 2)
          return { delay: 400, status: 500, json: { message: '模拟检测中断' } }
        return {
          data: { account: { ok: false, latency_ms: 8, message: '直连失败' }, bot: direct.account }
        }
      })
      const bar = page.locator('.tg-proxy__direct')
      await bar.getByText('连接超时').waitFor()
      assert.match(await bar.innerText(), /个人账号\s*可直连\s*86 ms\s*机器人\s*连接超时/)
      assert.equal(requests.length, 1)
      const host = page.getByPlaceholder('如 127.0.0.1 或 example.com')
      await host.fill('draft.example')
      const retry = bar.getByRole('button', { name: '重新检测' })
      await retry.click()
      await bar.getByText(/正在检测/).waitFor()
      assert.equal(await host.isEnabled(), true)
      await bar.getByText('检测未完成，请重试').waitFor()
      await retry.click()
      await bar.getByText('直连失败').waitFor()
      assert.match(await bar.innerText(), /机器人\s*可直连\s*86 ms/)
      assert.equal(await host.inputValue(), 'draft.example')
      assert.equal(requests.length, 3)
      for (const [method, body, query] of requests) {
        assert.equal(method, 'POST')
        assert.ok(!body || body === '{}')
        assert.equal(query, '')
      }
      assert.equal(calls.filter((c) => c.path.endsWith('/proxy/get')).length, 1)
      assert.equal(
        calls.some((c) => c.path.endsWith('/proxy/save')),
        false
      )
      await page.setViewportSize({ width: 375, height: 812 })
      assert.ok(await bar.evaluate((el) => el.scrollWidth <= el.clientWidth))
    })
    await test('copy source code spans after an emoji on HTTPS and legacy HTTP', async ({ page, open }) => {
      const task = {
        task_id: '78', account_id: 'A', peer_id: '-123', monitor: false, order: 'asc',
        downloaded_count: 2, target_count: 2, status: 'completed', rules: { publish_mode: 'album' }
      }
      const code = 'TG_2026'
      const pre = '# 说明\n第二行   保留空格'
      const text = '🎬 影片说明\n复制码　' + code + '\n' + pre + '\n<b>纯文本</b>'
      const span = (type, part) => ({ type, offset: text.indexOf(part), length: part.length })
      const record = {
        message_id: 17, file_name: 'sample.mp4', media_type: 'video', status: 'downloaded',
        caption: text,
        caption_entities: [span('bold','影片说明'), span('code',code), { ...span('pre',pre), language: 'markdown' }]
      }
      const plain = { ...record, message_id: 18, caption_entities: undefined, caption: '普通原文' }
      await page.addInitScript(() => {
        Object.defineProperty(navigator, 'clipboard', { configurable:true, value:{ writeText: async (s) => { window.copiedSource = s } } })
      })
      await open('download', async (url) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records: [record,plain] } }
      })
      await page.getByRole('button', { name: '下载记录', exact: true }).click()
      await page.getByText('普通原文',{exact:true}).waitFor()
      const preview = page.locator('.tg-caption-preview')
      await page.locator('.tg-caption-trigger').click()
      await preview.getByText('影片说明',{exact:true}).waitFor()
      assert.equal(await preview.locator('b').count(), 0)
      await preview.getByTitle('复制行内代码').click()
      assert.equal(await page.evaluate(() => window.copiedSource),code)
      await page.evaluate(() => {
        Object.defineProperty(navigator, 'clipboard', { value:undefined })
        document.execCommand = (command) => {
          if (command !== 'copy') throw new Error('unexpected command')
          const field = document.activeElement
          window.copiedSource = field.value.slice(field.selectionStart, field.selectionEnd)
          return true
        }
      })
      await preview.getByTitle('复制代码块').click()
      assert.equal(await page.evaluate(() => window.copiedSource),pre)
      await page.setViewportSize({width:375,height:760})
      await delay(350)
      if (!await preview.isVisible()) await page.locator('.tg-caption-trigger').click()
      await preview.waitFor()
      await delay(350)
      const bounds=await preview.boundingBox()
      assert.ok(bounds.x>=0 && bounds.x+bounds.width<=375)
      if(process.env.TG_QA_OUTPUT)await page.screenshot({animations:'disabled',path:path.join(process.env.TG_QA_OUTPUT,'source-caption.png')})
    })
    await test('album receipts distinguish source, destination and preview parents', async ({ page, open }) => {
      await page.setViewportSize({ width: 1258, height: 960 })
      const task = {
        task_id: '752', account_id: 'A', peer_id: '-123', target_chat_id: '-456',
        monitor: false, order: 'asc', downloaded_count: 3, target_count: 3, status: 'completed',
        rules: { publish_mode: 'cover_reply', preview_enabled: true, group_mode: 'album' }
      }
      const base = {
        status: 'downloaded', cover_published: true, publish_root_message_id: 448,
        grouped_id: '9007199254740993'
      }
      const records = [
        ...[0, 1].map((i) => ({
          ...base, message_id: 17 + i, file_name: 'video-' + i + '.mp4', media_type: 'video',
          published_message_ids: [454 + i], published_album_id: '9007199254740995',
          preview_album_id: '9007199254740997', preview_reply_to_message_id: 460,
          preview_published: true, preview_frames_sent: 5 - i, preview_root_message_id: 469 + i
        })),
        { ...base, message_id: 19, file_name: 'photo.jpg', media_type: 'image',
          cover_image_reply: true, published_message_ids: [456], published_album_id: '9007199254740995' }
      ]
      await open('download', async (url) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records } }
      })
      await page.getByRole('button', { name: '下载记录', exact: true }).click()
      await page.getByText('原图回复 456', { exact: true }).waitFor()
      for (const [label, id, parent, count] of [
        ['目标', '9007199254740995', 448, 3], ['预览', '9007199254740997', 460, 2]
      ]) {
        const receipts = page.getByTitle(label + '相册 ID ' + id, { exact: true })
        assert.equal(await receipts.count(), count)
        assert.ok((await receipts.allTextContents()).every((s) => s.includes('回复 #' + parent)))
      }
      assert.equal(await page.locator('.tg-download__album-receipt').count(), 5)
      if (process.env.TG_QA_OUTPUT) {
        await page.screenshot({ animations: 'disabled', path: path.join(process.env.TG_QA_OUTPUT, 'grouped-preview.png') })
      }
    })
    await test('preview receipts and cancel resume', async ({ page, open, calls }) => {
      const task = {
        task_id: '76',
        account_id: 'A',
        peer_id: '-123',
        monitor: true,
        order: 'desc',
        limit: 30,
        downloaded_count: 1,
        target_count: 1,
        status: 'paused',
        rules: { publish_mode: 'none', preview_enabled: true }
      }
      const rec = {
        message_id: 22,
        file_name: 'sample.mp4',
        media_type: 'video',
        status: 'downloaded',
        preview_root_message_id: 502,
        preview_frames_sent: 10,
        preview_published: false
      }
      await open('download', async (url) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records: [rec] } }
      })
      await page.getByRole('button', { name: '继续', exact: true }).click()
      await page.getByText('确认继续发布任务', { exact: true }).waitFor()
      await page.getByRole('button', { name: '取消', exact: true }).click()
      await page.getByRole('button', { name: '下载记录', exact: true }).click()
      await page
        .getByText(/未完成.*502.*已发 10 帧/)
        .first()
        .waitFor()
      assert.equal(calls.filter((c) => c.path.endsWith('/tasks/resume')).length, 0)
    })
    await require('./task-flows.cjs')({ test, accounts, group, delay })
    await test('compact detail rings preserve full-task counts during album filtering', async ({
      page,
      open
    }) => {
      const task = {
        task_id: '104',
        account_id: 'A',
        peer_id: '-123',
        target_chat_id: '-456',
        monitor: false,
        order: 'asc',
        limit: 5,
        target_count: 5,
        downloaded_count: 4,
        status: 'paused',
        rules: { publish_mode: 'album', preview_enabled: true, download_mode: 'history' }
      }
      const records = [1, 2, 3, 4, 5].map((message_id) => ({
        message_id,
        file_name: 'clip-' + message_id + '.mp4',
        status: message_id <= 4 ? 'downloaded' : 'pending',
        media_type: 'video',
        grouped_id: message_id <= 3 ? '73' : '89',
        published_message_ids: message_id <= 3 ? [message_id + 20] : [],
        preview_published: message_id <= 2
      }))
      await open('download', async (url) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records } }
        if (url.pathname.endsWith('/tasks/resources'))
          return {
            data: {
              source_title: '来源',
              target_title: '目标',
              source_counts: { photos: 2, videos: 7, documents: 0, inexact: false },
              counts: { photos: 0, videos: 3, documents: 0, inexact: false }
            }
          }
      })
      await page.setViewportSize({ width: 1258, height: 960 })
      await page.getByRole('button', { name: '下载记录', exact: true }).click()
      const board = page.getByRole('region', { name: '任务进度看板' })
      await board.getByText('来源', { exact: true }).waitFor()
      const meters = board.getByRole('progressbar')
      const values = () =>
        meters.evaluateAll((bars) => bars.map((b) => b.getAttribute('aria-valuenow')))
      assert.deepEqual(await values(), ['80', '60', '40'])
      assert.deepEqual(
        await meters
          .locator('circle[stroke-dasharray]')
          .evaluateAll((arcs) => arcs.map((arc) => arc.getAttribute('stroke-dashoffset'))),
        ['20', '40', '60']
      )
      assert.ok((await board.boundingBox()).height < 190)
      const albums = page.getByRole('group', { name: '相册分组' }).getByRole('button')
      await albums.nth(1).click()
      await page.getByText('显示全部记录', { exact: true }).waitFor()
      assert.equal(await albums.nth(1).getAttribute('aria-pressed'), 'true')
      assert.equal(await page.locator('.tg-download__records .el-table__row').count(), 2)
      assert.deepEqual(await values(), ['80', '60', '40'])
      await page.getByRole('button', { name: '显示全部记录' }).click()
      assert.equal(await page.locator('.tg-download__records .el-table__row').count(), 5)
      await page.setViewportSize({ width: 320, height: 650 })
      assert.ok(await board.evaluate((el) => el.scrollWidth <= el.clientWidth + 1))
      const positions = await meters.evaluateAll((bars) =>
        bars.map((bar) => bar.getBoundingClientRect().top)
      )
      assert.ok(Math.max(...positions) - Math.min(...positions) < 1)
    })
    await test('a silent monitor leaves the dial empty until a total is available', async ({
      page,
      open
    }) => {
      const task = {
        task_id: '105',
        account_id: 'A',
        peer_id: '-123',
        monitor: true,
        order: 'desc',
        limit: 0,
        target_count: 0,
        downloaded_count: 0,
        status: 'monitoring',
        rules: { publish_mode: 'none', download_mode: 'monitor' }
      }
      await open('download', async (url) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records: [] } }
      })
      await page.getByRole('button', { name: '下载记录', exact: true }).click()
      const board = page.getByRole('region', { name: '任务进度看板' })
      const bar = board.getByRole('progressbar', { name: '下载进度' })
      await board.getByText('等待新消息', { exact: true }).waitFor()
      assert.equal(await bar.getAttribute('aria-valuenow'), null)
      assert.equal(await bar.getAttribute('aria-valuetext'), '等待新消息')
      assert.equal(
        await bar.locator('circle[stroke-dasharray]').getAttribute('stroke-dashoffset'),
        '100'
      )
    })
    await test('forward board separates group inventory, matches and confirmed receipts', async ({
      page,
      open,
      calls
    }) => {
      const task = {
        task_id: '101',
        account_id: 'A',
        peer_id: '-123',
        target_chat_id: '-456',
        monitor: true,
        order: 'desc',
        limit: 5000,
        target_count: 4,
        downloaded_count: 4,
        forwarded_count: 1,
        status: 'paused',
        rules: { publish_mode: 'forward', download_mode: 'monitor' }
      }
      const records = [1, 2, 3, 4].map((message_id) => ({
        message_id,
        status: 'downloaded',
        media_type: 'video',
        file_name: 'clip.mp4',
        published_message_ids: message_id === 1 ? [73] : [],
        publish_in_progress: message_id === 2
      }))
      await open('download', async (url) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records } }
        if (url.pathname.endsWith('/tasks/resources'))
          return {
            data: {
              source_title: '来源频道',
              source_counts: { photos: 40, videos: 55, documents: 7, inexact: false },
              source_protected: false,
              target_protected: false,
              target_title: '目标频道',
              counts: { photos: 3, videos: 8, documents: 2, inexact: true }
            }
          }
      })
      await page.getByRole('button', { name: '转发记录' }).click()
      const panel = page.getByRole('region', { name: '任务进度看板' })
      await panel.getByText('约 13').waitFor()
      await panel.getByText('102', { exact: true }).waitFor()
      assert.match(await panel.innerText(), /消息 ID 直接转发/)
      assert.match(await panel.innerText(), /已转发\s+1\s/)
      assert.match(await panel.innerText(), /未确认转发\s+3\s/)
      assert.equal(await panel.getByRole('progressbar').getAttribute('aria-valuenow'), '25')
      assert.equal(await panel.locator('.tg-transfer-progress').count(), 0)
      assert.equal(calls.filter((c) => c.path.endsWith('/tasks/resources')).length, 1)
      await page.setViewportSize({ width: 360, height: 740 })
      assert.ok(await panel.evaluate((el) => el.scrollWidth <= el.clientWidth + 1))
    })
    await test('retry a restricted source once and show real transfer stages', async ({
      page,
      open,
      calls
    }) => {
      let task = {
        task_id: '106',
        account_id: 'A',
        upload_account_id: 'B',
        upload_mode: 'account',
        peer_id: '-1001012345678',
        chat_type: 'channel',
        target_chat_id: '-456',
        target_chat_type: 'group',
        monitor: true,
        order: 'desc',
        limit: 10,
        target_count: 0,
        forwarded_count: 0,
        downloaded_count: 0,
        media_types: ['image', 'video'],
        status: 'error',
        error: '上次因来源限制直接转发而停止，尚未发送。',
        rules: { publish_mode: 'forward', download_mode: 'both' }
      }
      let records = []
      await open('download', async (url, request) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records } }
        if (url.pathname.endsWith('/tasks/resources'))
          return {
            data: {
              source_counts: { photos: 5, videos: 29, documents: 0, inexact: false },
              counts: { photos: 0, videos: 0, documents: 0, inexact: false },
              source_protected: true,
              target_protected: false,
              target_read_only: false,
              sender_can_reference_source: false
            }
          }
        if (url.pathname.endsWith('/tasks/resume')) {
          assert.equal(request.method(), 'POST')
          assert.deepEqual(request.postDataJSON(), { task_id: '106' })
          task = {
            ...task,
            status: 'running',
            error: null,
            target_count: 10,
            transfer_progress: {
              phase: 'downloading',
              active_files: 1,
              transferred_bytes: 25 * 1024 ** 2,
              total_bytes: 100 * 1024 ** 2,
              bytes_per_second: 1024 ** 2,
              eta_seconds: 75
            }
          }
          records = Array.from({ length: 10 }, (_, i) => ({
            record_id: i + 1,
            message_id: 120 - i,
            status: i === 0 ? 'downloading' : 'pending',
            media_type: 'video',
            file_name: 'sample.mp4',
            published_message_ids: [],
            forward_via_upload: true
          }))
          return { data: task }
        }
      })
      await page.getByRole('button', { name: '转发记录' }).click()
      const detail = page.locator('.tg-download__detail')
      const board = detail.getByRole('region', { name: '任务进度看板' })
      await board.getByText(/来源频道已开启内容保护/).waitFor()
      assert.match(await board.innerText(), /由来源账号下载、发布账号上传/)
      assert.doesNotMatch(await board.innerText(), /无法转发或保存|暂无匹配/)
      assert.equal(await board.getByRole('progressbar').count(), 3)
      const retries = () => calls.filter((c) => c.path.endsWith('/tasks/resume')).length
      await detail.getByRole('button', { name: '重试', exact: true }).click()
      await page.getByText(/将扫描来源并发送到 -456/).waitFor()
      await page.getByRole('button', { name: '取消', exact: true }).click()
      assert.equal(retries(), 0)
      await detail.getByRole('button', { name: '重试', exact: true }).click()
      await page.getByRole('button', { name: '确认继续', exact: true }).click()
      await board.locator('.tg-transfer-progress').getByText('25%', { exact: true }).waitFor()
      assert.equal(retries(), 1)
      assert.match(await board.innerText(), /下载中/)
      assert.match(await board.innerText(), /媒体下载\s+0 \/ 10/)
      assert.equal(await detail.getByRole('button', { name: '重试', exact: true }).count(), 0)
      assert.equal(await detail.locator('tbody tr').count(), 10)
      assert.match(await detail.locator('tbody').innerText(), /待下载/)
    })
    await test('paused forward refreshes failed inventory and separates upload receipts', async ({
      page,
      open,
      calls
    }) => {
      const task = {
        task_id: '102',
        account_id: 'A',
        upload_account_id: 'B',
        upload_mode: 'account',
        peer_id: '-1001012345678',
        chat_type: 'channel',
        target_chat_id: '-456',
        target_chat_type: 'group',
        monitor: true,
        order: 'desc',
        limit: 10,
        target_count: 3,
        downloaded_count: 2,
        forwarded_count: 2,
        status: 'paused',
        rules: { publish_mode: 'forward', download_mode: 'both' }
      }
      const records = [
        { message_id: 3, status: 'downloaded', media_type: 'message', published_message_ids: [70] },
        {
          message_id: 2,
          status: 'downloaded',
          media_type: 'video',
          forward_via_upload: true,
          published_message_ids: [71]
        },
        {
          message_id: 1,
          status: 'pending',
          media_type: 'image',
          forward_via_upload: true,
          published_message_ids: []
        }
      ]
      await open('download', async (url) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records } }
        if (url.pathname.endsWith('/tasks/resources')) {
          const refresh = url.searchParams.get('refresh') === 'true'
          return {
            data: {
              source_counts: { photos: 11, videos: 17, documents: 3, inexact: false },
              source_protected: false,
              target_protected: refresh ? true : null,
              counts: refresh ? { photos: 0, videos: 0, documents: 0, inexact: false } : null,
              target_error: refresh ? null : '统计超时，请刷新重试'
            }
          }
        }
      })
      await page.getByRole('button', { name: '转发记录' }).click()
      const panel = page.getByRole('region', { name: '任务进度看板' })
      await panel.getByText('统计超时，请刷新重试').waitFor()
      assert.match(await panel.innerText(), /来源频道资源\s+31/)
      await panel.getByRole('button', { name: '刷新资源' }).click()
      await panel.getByText(/会下载后重新上传/).waitFor()
      assert.match(await panel.innerText(), /目标群资源\s+0/)
      assert.match(await panel.innerText(), /含重新上传 1 条/)
      assert.deepEqual(
        await panel
          .getByRole('progressbar')
          .evaluateAll((bars) => bars.map((bar) => bar.getAttribute('aria-valuenow'))),
        ['66.6', '50', '50']
      )
      assert.equal(calls.filter((c) => c.path.endsWith('/tasks/resources')).length, 2)
      assert.equal(calls.filter((c) => c.path.endsWith('/tasks/resume')).length, 0)
    })
    await test('pause in progress disables the action and sends no control request', async ({
      page,
      open,
      calls
    }) => {
      const task = {
        task_id: '77',
        account_id: 'A',
        peer_id: '-123',
        monitor: true,
        order: 'asc',
        limit: 5,
        downloaded_count: 0,
        target_count: 1,
        status: 'pausing',
        rules: { publish_mode: 'none' }
      }
      await open('download', async (url) =>
        url.pathname.endsWith('/tasks') ? { data: { list: [task] } } : undefined
      )
      const button = page.getByRole('button', { name: '暂停中', exact: true })
      await button.waitFor()
      assert.equal(await button.isDisabled(), true)
      assert.equal(
        calls.some((c) => c.path.endsWith('/pause') || c.path.endsWith('/resume')),
        false
      )
    })
    await test('cover receipts distinguish confirmed images, legacy rows and unselected attachments', async ({
      page,
      open
    }) => {
      const task = {
        task_id: '78',
        account_id: 'A',
        peer_id: '-123',
        monitor: false,
        order: 'asc',
        limit: 5,
        downloaded_count: 4,
        target_count: 4,
        status: 'completed',
        rules: { publish_mode: 'cover_reply' }
      }
      const file = {
        file_name: 'a.jpg',
        media_type: 'image',
        status: 'downloaded',
        cover_published: true,
        published_message_ids: [501]
      }
      const records = [
        { ...file, message_id: 1, cover_image_confirmed: true },
        { ...file, message_id: 2, file_name: 'b.jpg' },
        {
          ...file,
          message_id: 3,
          file_name: 'c.bin',
          media_type: 'file',
          published_message_ids: []
        },
        {
          ...file,
          message_id: 4,
          file_name: 'vp9.webm',
          media_type: 'video',
          sent_as_document: true,
          published_message_ids: [502]
        }
      ]
      await open('download', async (url) => {
        if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
        if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records } }
      })
      await page.getByRole('button', { name: '下载记录', exact: true }).click()
      for (const [name, receipt] of [
        ['a.jpg', '501'],
        ['b.jpg', '历史封面，待核对'],
        ['c.bin', '未单独发布'],
        ['vp9.webm', '502'],
        ['vp9.webm', '按文件发送']
      ]) {
        const row = page.getByRole('row').filter({ hasText: name })
        await row.getByText(receipt, { exact: true }).first().waitFor()
      }
      assert.equal(await page.getByText('按文件发送', { exact: true }).count(), 1)
    })
    await test('proxy load failure prevents accidental save', async ({ page, open, calls }) => {
      await open('proxy', async (url) =>
        url.pathname.endsWith('/proxy/get')
          ? { status: 500, json: { message: '模拟读取失败' } }
          : undefined
      )
      await page.getByRole('button', { name: '重新加载', exact: true }).waitFor()
      await page.locator('.tg-proxy__direct').getByText('86 ms').waitFor()
      assert.equal(await page.getByRole('button', { name: '保存', exact: true }).isDisabled(), true)
      assert.equal(await page.getByPlaceholder('如 127.0.0.1 或 example.com').isDisabled(), true)
      assert.equal(
        calls.some((c) => c.path.endsWith('/proxy/save')),
        false
      )
    })
    await test('app reset clears secret and save rejects cleared API ID', async ({
      page,
      open,
      calls
    }) => {
      await open('app', async (url) =>
        url.pathname.endsWith('/app_config/get') ? { data: appConfig } : undefined
      )
      const secret = page.locator('input[type="password"]')
      await secret.waitFor()
      await page.waitForFunction(() => !document.querySelector('input[type="password"]').disabled)
      await secret.fill('0123456789abcdef0123456789abcdef')
      await page.getByRole('button', { name: '重置', exact: true }).click()
      await page.waitForFunction(
        () => document.querySelector('input[type="password"]').value === ''
      )
      const id = page.getByRole('spinbutton')
      await id.fill('')
      await id.blur()
      await page.getByRole('button', { name: '保存', exact: true }).click()
      await page.getByText('API ID 必须是 1 至 2147483647 之间的整数', { exact: true }).waitFor()
      assert.equal(
        calls.some((c) => c.path.endsWith('/app_config/save')),
        false
      )
    })
    await test('QR initial failure stops polling and reopening defaults to phone', async ({
      page,
      open,
      calls
    }) => {
      await open('login', async (url) =>
        url.pathname.endsWith('/login/do')
          ? { status: 503, json: { message: '模拟二维码网络失败' } }
          : undefined
      )
      await page.evaluate(() => {
        void window.auditOpen('A', '账号A')
      })
      await page.getByRole('tab', { name: '扫码登录', exact: true }).click()
      await page.getByRole('button', { name: '生成二维码', exact: true }).click()
      await page.getByText('模拟二维码网络失败', { exact: true }).first().waitFor()
      const before = calls.filter((c) => c.path.endsWith('/login/do')).length
      await delay(3500)
      assert.equal(calls.filter((c) => c.path.endsWith('/login/do')).length, before)
      await page.evaluate(() => {
        void window.auditOpen('B', '账号B')
      })
      await page.getByPlaceholder('国际格式，如 +8613800138000').waitFor()
      assert.equal(
        await page
          .getByRole('tab', { name: '手机号登录', exact: true })
          .getAttribute('aria-selected'),
        'true'
      )
    })
    await test('phone challenge survives network failure and resets on expiry', async ({
      page,
      open
    }) => {
      let codes = 0
      await open('login', async (url, request) => {
        if (!url.pathname.endsWith('/login/do')) return
        const body = request.postDataJSON()
        if (!body.code) return { data: { step: 'need_code', message: '已发送模拟验证码' } }
        codes++
        return codes === 1
          ? { abort: 'failed' }
          : { status: 400, json: { message: '验证码错误或已过期，请重新获取验证码' } }
      })
      await page.evaluate(() => {
        void window.auditOpen('A', '账号A')
      })
      const phone = page.getByPlaceholder('国际格式，如 +8613800138000')
      await phone.fill('+8613800138000')
      await page.getByRole('button', { name: '发送验证码', exact: true }).click()
      const code = page.getByPlaceholder('请输入 5 位验证码')
      await code.waitFor()
      assert.equal(await phone.isDisabled(), true)
      await code.fill('12345')
      await page.getByRole('button', { name: '提交验证码', exact: true }).click()
      await page.waitForFunction(
        () =>
          document.querySelector('input[placeholder="请输入 5 位验证码"]') &&
          !document.querySelector('input[placeholder="请输入 5 位验证码"]').disabled
      )
      assert.equal(await code.inputValue(), '12345')
      await page.getByRole('button', { name: '提交验证码', exact: true }).click()
      await page.getByRole('button', { name: '发送验证码', exact: true }).waitFor()
      assert.equal(await phone.isDisabled(), false)
    })
    await test('500 groups load just the current window of photos', async ({ page, open }) => {
      const photos = []
      await page.setViewportSize({ width: 1088, height: 960 })
      await open('groups', async (url) => {
        if (url.pathname.endsWith('/login/groups')) {
          return {
            data: Array.from({ length: 500 }, (_, i) => ({
              ...group(String(i + 1)),
              photo_id: String(i + 1)
            }))
          }
        }
        if (url.pathname.endsWith('/groups/avatar')) {
          photos.push(Number(url.searchParams.get('peer_id')))
          return { data: 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==' }
        }
      })
      await page.evaluate(() => window.auditOpen('A', '长列表'))
      const list = page.locator('.tg-group-list')
      await list.locator('img').nth(7).waitFor()
      await page.waitForFunction(
        () =>
          document.querySelectorAll('.tg-group-list img').length ===
          document.querySelectorAll('.tg-group-list .el-avatar').length
      )
      const first = photos.length
      assert.ok(first <= 14 && photos.includes(1))
      await list.evaluate((el) => {
        el.scrollTop = el.scrollHeight
      })
      await list.getByText('群组500', { exact: true }).locator('..').locator('img').waitFor()
      assert.ok(photos.includes(500) && photos.length - first <= 14)
      assert.ok(photos.every((n) => n <= 14 || n > 486))
      console.log('500 groups: first window ' + first + ', jump to end +' + (photos.length - first))
    })
    await test('groups ignore old account response without clearing current loading', async ({
      page,
      open
    }) => {
      await open('groups', async (url) =>
        url.pathname.endsWith('/login/groups')
          ? {
              delay: url.searchParams.get('id') === 'A' ? 150 : 650,
              data: [group(url.searchParams.get('id'))]
            }
          : undefined
      )
      await page.evaluate(() => {
        void window.auditOpen('A', '账号A')
      })
      await delay(40)
      await page.evaluate(() => {
        void window.auditOpen('B', '账号B')
      })
      await delay(250)
      await page.getByText('加载中...', { exact: true }).waitFor()
      assert.equal(await page.getByText('群组A', { exact: true }).count(), 0)
      await page.getByText('群组B', { exact: true }).waitFor()
    })
    await test('bot search reset and status check each refresh the list once', async ({
      page,
      open
    }) => {
      await page.setViewportSize({ width: 1088, height: 960 })
      const searches = []
      const checks = []
      await open('botAccounts', async (url) => {
        if (url.pathname.endsWith('/account/list')) {
          searches.push(url.searchParams.get('name') || '')
          return {
            data: { list: [{ ...accounts[0], name: '上传助手', account_type: 'bot' }], total: 1 }
          }
        }
        if (url.pathname.endsWith('/account/check')) {
          checks.push(url.searchParams.get('id'))
          return { data: { status: '0', message: '测试连接正常' } }
        }
      })
      const row = page.getByRole('row').filter({ hasText: '上传助手' })
      await row.waitFor()
      const field = page.locator('form input').first()
      const reset = page.getByRole('button', { name: '重置', exact: true })
      const check = row.getByRole('button', { name: '检测', exact: true })
      for (const btn of [reset, check]) {
        assert.notEqual(await btn.evaluate((b) => getComputedStyle(b).color), 'rgb(255, 255, 255)')
      }
      const clickAndRefresh = async (btn) => {
        const response = page.waitForResponse((res) =>
          new URL(res.url()).pathname.endsWith('/account/list')
        )
        await btn.click()
        await response
      }
      await field.fill('上传')
      await clickAndRefresh(page.getByRole('button', { name: /搜索|查询/ }).first())
      await clickAndRefresh(reset)
      assert.equal(await field.inputValue(), '')
      await clickAndRefresh(check)
      assert.deepEqual(searches, ['', '上传', '', ''])
      assert.deepEqual(checks, ['A'])
    })
    await test('bot form is compact, single column and responsive', async ({ page, open }) => {
      await page.setViewportSize({ width: 1088, height: 960 })
      await open('botAccounts', async (url) =>
        url.pathname.endsWith('/account/list') ? { data: { list: [], total: 0 } } : undefined
      )
      await page.getByRole('button', { name: '新增机器人' }).click()
      const dialog = page.getByRole('dialog').locator('.el-dialog')
      await dialog.waitFor()
      for (const width of [1088, 390]) {
        await page.setViewportSize({ width, height: 840 })
        await delay(350)
        const box = await dialog.boundingBox()
        assert.ok(box.width <= Math.min(481, width - 30) && box.height < 450, JSON.stringify(box))
        const [name, token] = await dialog
          .locator('input')
          .evaluateAll((nodes) => nodes.map((n) => n.getBoundingClientRect().toJSON()))
        assert.ok(
          token.y > name.bottom && token.width > box.width * 0.42,
          JSON.stringify({ name, token })
        )
      }
      const cancel = dialog.getByRole('button', { name: '取消' })
      assert.notEqual(await cancel.evaluate((b) => getComputedStyle(b).color), 'rgb(255, 255, 255)')
      await cancel.click()
      await dialog.waitFor({ state: 'hidden' })
    })
    await test('bot chats show photos, distinct labels and optional help', async ({
      page,
      open,
      calls
    }) => {
      await page.setViewportSize({ width: 1088, height: 960 })
      const chats = ['group', 'supergroup', 'channel', 'private'].map((chat_type, i) => ({
        id: String(i),
        chat_id: String(-1001 - i),
        chat_type,
        title: ['普通群', '测试频道 Chat', '新闻频道', '小林'][i],
        last_sync_at: '2026-10-01',
        is_admin: '1',
        member_count: 20 + i,
        admin_rights: 'invite_users'
      }))
      let synced = false
      await open('bots', async (url) => {
        if (url.pathname.endsWith('/bot_chat/list'))
          return { data: { list: chats, total: chats.length } }
        if (url.pathname.endsWith('/bot_chat/sync')) {
          synced = true
          return { data: '测试同步完成' }
        }
        if (
          url.pathname.endsWith('/chat_avatar') &&
          url.searchParams.get('chat_id') === (synced ? '-1001' : '-1002')
        ) {
          return { data: 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==' }
        }
      })
      await page.evaluate(() => window.auditOpen('A', '机器人 A'))
      const row = page.getByRole('row').filter({ hasText: '测试频道 Chat' })
      await row.locator('.tg-bot-chats__avatar img').waitFor()
      assert.ok(
        await row.locator('img').evaluate(async (img) => {
          await img.decode()
          return img.naturalWidth
        })
      )
      const colors = await page
        .locator('tbody tr td:nth-child(3) .el-tag')
        .evaluateAll((tags) => tags.map((tag) => getComputedStyle(tag).color))
      assert.equal(new Set(colors).size, 4)
      const help = page.getByText('已加入的群组或频道没有显示？')
      assert.equal(await help.isVisible(), false)
      await page.getByRole('button', { name: '查看会话同步说明' }).click()
      await help.waitFor()
      await page.getByRole('button', { name: '立即同步' }).click()
      await page
        .getByRole('row')
        .filter({ hasText: '普通群' })
        .locator('.tg-bot-chats__avatar img')
        .waitFor()
      await row.locator('img').waitFor({ state: 'hidden' })
      assert.equal(calls.filter((c) => c.path.endsWith('/bot_chat/sync')).length, 1)
      assert.equal(calls.filter((c) => c.path.endsWith('/bot_chat/list')).length, 2)
    })
    await test('bot chat list ignores previous bot response', async ({ page, open }) => {
      await open('bots', async (url) =>
        url.pathname.endsWith('/bot_chat/list')
          ? {
              delay: url.searchParams.get('bot_id') === 'A' ? 650 : 80,
              data: {
                list: [
                  {
                    id: url.searchParams.get('bot_id'),
                    bot_id: url.searchParams.get('bot_id'),
                    chat_id: '-1001',
                    chat_type: 'channel',
                    title: '机器人会话' + url.searchParams.get('bot_id'),
                    username: '',
                    is_admin: '1',
                    admin_rights: '',
                    member_count: 1
                  }
                ],
                total: 1
              }
            }
          : undefined
      )
      await page.evaluate(() => window.auditOpen('A', '机器人A'))
      await delay(40)
      await page.evaluate(() => window.auditOpen('B', '机器人B'))
      await page.getByText('机器人会话B', { exact: true }).waitFor()
      await delay(800)
      assert.equal(await page.getByText('机器人会话A', { exact: true }).count(), 0)
      assert.equal(await page.getByText('机器人会话B', { exact: true }).count(), 1)
    })
    await test('account profile, cached groups and failed manual sync', async ({ page, open }) => {
      const refreshes = []
      await page.setViewportSize({ width: 1088, height: 960 })
      await open('accounts', async (url) => {
        if (url.pathname.endsWith('/account/list'))
          return {
            data: {
              list: [{ ...accounts[0], name: '新TG账号 123', session_path: 'fixture' }],
              total: 1
            }
          }
        if (url.pathname.endsWith('/profile'))
          return { data: { phone: '+12025550123', display_name: '小林' } }
        if (url.pathname.endsWith('/login/groups')) {
          refreshes.push(url.searchParams.get('refresh'))
          return refreshes.length === 1
            ? { data: [group('A')] }
            : { status: 500, json: { message: '模拟同步失败' } }
        }
      })
      const row = page.getByRole('row').filter({ hasText: '小林' })
      await row.getByText('+12025550123').waitFor()
      assert.equal(await row.getByRole('button', { name: '编辑' }).count(), 0)
      const groups = row.getByRole('button', { name: '查看群组' })
      assert.notEqual(await groups.evaluate((b) => getComputedStyle(b).color), 'rgb(255, 255, 255)')
      await groups.click()
      await page.getByText('群组A', { exact: true }).waitFor()
      await page.getByRole('button', { name: '重新同步' }).click()
      await page.getByText(/仍显示上次的列表/).waitFor()
      assert.deepEqual(refreshes, [null, 'true'])
      assert.equal(await page.getByText('群组A', { exact: true }).isVisible(), true)
    })
    await test('account delete failure displays error and keeps row', async ({ page, open }) => {
      await open('accounts', async (url) =>
        url.pathname.endsWith('/account/del')
          ? { status: 500, json: { message: '模拟删除失败' } }
          : undefined
      )
      const row = page.getByRole('row').filter({ hasText: '账号A' })
      await row.waitFor()
      await row.getByRole('button', { name: '删除', exact: true }).click()
      await page.getByRole('button', { name: '确定', exact: true }).click()
      await page.getByText('模拟删除失败', { exact: true }).first().waitFor()
      assert.equal(await row.count(), 1)
      assert.equal(await page.getByText('已取消', { exact: true }).count(), 0)
    })
  } finally {
    await browser.close()
  }
  if (
    report.tests.some((t) => !t.passed) ||
    report.pageErrors.length ||
    report.unexpectedApi.length
  ) {
    console.error(report.pageErrors, report.unexpectedApi)
    process.exitCode = 1
  } else console.log('TG browser tests passed:', report.tests.length)
}

async function main() {
  process.chdir(path.resolve(__dirname, '../..'))
  Object.assign(process.env, {
    VITE_API_BASE_PATH: '/api',
    VITE_BASE_PATH: '/',
    VITE_TG_BROWSER_TEST: 'true',
    VITE_USE_MOCK: 'false',
    VITE_USE_ONLINE_ICON: 'false'
  })
  const { createServer, loadConfigFromFile } = await import('vite')
  const { config } = await loadConfigFromFile({ command: 'serve', mode: 'development' })
  // Leave the system clipboard and normal application's API proxy untouched.
  const plugins = config.plugins.filter((plugin) => plugin?.name !== 'server-url-copy')
  const server = await createServer({
    ...config,
    configFile: false,
    logLevel: 'error',
    server: { host: '127.0.0.1', port: 0, hmr: false, open: false },
    plugins
  })
  try {
    await server.listen()
    await run('http://127.0.0.1:' + server.httpServer.address().port)
  } finally {
    await server.close()
  }
}
main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
