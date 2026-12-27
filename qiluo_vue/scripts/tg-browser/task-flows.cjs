// Runs against the same isolated browser and mocked /api routes as run.cjs.
const assert = require('node:assert/strict')
const path = require('node:path')

const photo =
  'data:image/svg+xml,' +
  encodeURIComponent(
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#3476b8"/><circle cx="12" cy="9" r="4" fill="#d9f6ff"/><circle cx="12" cy="23" r="9" fill="#d9f6ff"/></svg>'
  )
const groupPhoto =
  'data:image/svg+xml,' +
  encodeURIComponent(
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#21a081"/><path fill="white" d="M3 16l6-8 5 6 3-4 5 6z"/></svg>'
  )

module.exports = async function taskFlows({ test, accounts, group, delay }) {
  await test('the task list follows profile and template changes on the next poll', async ({
    page,
    open,
    calls
  }) => {
    let updated = false
    const card = (account_id, peer_id) => ({
      task_id: account_id,
      account_id,
      peer_id,
      account_name: account_id === 'C' ? '青山' : updated ? '小林' : undefined,
      status: updated ? 'monitoring' : 'completed',
      monitor: updated,
      template_name: updated ? '持续发布' : '历史发布',
      order: updated ? 'desc' : 'asc',
      target_count: 5,
      downloaded_count: 5,
      rules: { publish_mode: 'album', preview_enabled: true }
    })
    await page.setViewportSize({ width: 1258, height: 960 })
    await open('download', async (url) => {
      if (url.pathname.endsWith('/account/list')) {
        return { data: { list: [{ ...accounts[0], name: '新TG账号 1700000000001', display_name: '山林', session_path: 'local' }] } }
      }
      if (url.pathname.endsWith('/tasks')) {
        return { data: { list: [card('A', '-123'), card('C', '-456')], total: 2, page: 1 } }
      }
    })
    const rows = page.locator('.tg-download__task-main')
    await rows.first().getByText('山林 · -123', { exact: true }).waitFor()
    await rows.nth(1).getByText('青山 · -456', { exact: true }).waitFor()
    assert.doesNotMatch(await page.locator('body').innerText(), /新TG账号|1700000000001/)
    updated = true
    await rows.first().getByText('小林 · -123', { exact: true }).waitFor()
    await rows.first().getByText('持续监听', { exact: true }).waitFor()
    assert.match(await rows.first().innerText(), /持续发布/)
    assert.doesNotMatch(await rows.first().innerText(), /山林|历史发布|仅历史消息/)
    assert.equal(await page.getByRole('button', { name: /更新模[版板]|同步模[版板]/ }).count(), 0)
    assert.equal(calls.filter((entry) => entry.method !== 'GET').length, 0)
    if (process.env.TG_QA_OUTPUT) {
      await page.evaluate(() => document.documentElement.classList.add('dark'))
      await page.screenshot({ animations: 'disabled', path: path.join(process.env.TG_QA_OUTPUT, 'template-follow.png') })
    }
  })
  await test('preview sender and group display the Telegram identity in both select states', async ({
    page,
    open
  }) => {
    const users = accounts.map((a, i) => ({
      ...a,
      name: '新TG账号 ' + (100001 + i),
      session_path: 'local',
      display_name: i ? '青山' : '小林'
    }))
    const requests = []
    let active = 0,
      peak = 0
    await page.setViewportSize({ width: 1258, height: 960 })
    await open('templates', async (url) => {
      const id = url.searchParams.get('id')
      if (url.pathname.endsWith('/templates'))
        return {
          data: {
            list: [
              {
                id: 'template',
                name: '发布预览',
                revision: 'v1',
                media_types: ['video'],
                caption_keywords: [],
                order: 'asc',
                initial_limit: 20,
                rules: {
                  publish_mode: 'album',
                  upload_mode: 'account',
                  preview_enabled: true,
                  preview_account_id: 'A',
                  preview_target_chat_id: '-99',
                  preview_target_chat_type: 'channel'
                }
              }
            ]
          }
        }
      if (url.pathname.endsWith('/account/list')) return { data: { list: users } }
      if (url.pathname.endsWith('/profile'))
        return {
          data: {
            display_name: id === 'A' ? '林檎' : '青山',
            username: id === 'A' ? 'apple' : 'green',
            avatar_data_url: photo
          }
        }
      if (url.pathname.endsWith('/groups'))
        return {
          data: Array.from({ length: 200 }, (_, i) => ({
            ...group('-' + (99 + i)),
            title: id + ' 频道 ' + i,
            photo_id: 'photo-' + i
          }))
        }
      if (url.pathname.endsWith('/groups/avatar')) {
        requests.push([id, url.searchParams.get('peer_id'), url.searchParams.get('chat_type')])
        peak = Math.max(peak, ++active)
        await delay(40)
        active--
        return { data: id === 'A' ? groupPhoto : null }
      }
    })
    await page.getByRole('button', { name: '编辑', exact: true }).click()
    const scope = page.locator('#pane-scope')
    await scope.getByText('下载顺序', { exact: true }).waitFor()
    assert.equal(await scope.getByRole('radio', { name: '旧到新' }).isChecked(), true)
    const backfill = scope.locator('.tg-template__field').filter({ hasText: '首次仅取最近' })
    assert.equal(await backfill.getByRole('spinbutton').inputValue(), '20')
    await page.getByRole('tab', { name: '发布设置' }).click()
    const field = (label) =>
      page
        .locator('#pane-publish .tg-template__field')
        .filter({ has: page.getByText(label, { exact: true }) })
        .locator('.el-select')
    const account = field('发送账号'),
      target = field('发送群组或频道')
    await account.getByText('林檎').waitFor()
    await account.getByText('@apple').waitFor()
    await target.locator('.tg-identity img').waitFor()
    assert.equal(await account.locator('.tg-identity img').getAttribute('src'), photo)
    assert.equal(await target.locator('.tg-identity img').getAttribute('src'), groupPhoto)
    assert.deepEqual(requests, [['A', '-99', 'channel']])
    await account.scrollIntoViewIfNeeded()
    await target.scrollIntoViewIfNeeded()
    if (process.env.TG_QA_OUTPUT)
      await page.screenshot({
        animations: 'disabled',
        path: path.join(process.env.TG_QA_OUTPUT, 'identities.png')
      })
    await target.click()
    await page.getByRole('option').filter({ hasText: 'A 频道 1' }).first().locator('img').waitFor()
    await delay(280)
    assert.ok(
      peak <= 2 && requests.length > 1 && requests.length < 22,
      'only visible photos should be fetched'
    )
    await page.keyboard.press('Escape')
    await account.click()
    const next = page.getByRole('option').filter({ hasText: '青山' })
    await next.locator('img').waitFor()
    await next.click()
    await account.getByText('@green').waitFor()
    assert.doesNotMatch(await target.innerText(), /A 频道/)
    await target.click()
    await page.getByRole('option', { name: 'B 频道 0', exact: true }).click()
    await target.getByText('B 频道 0').waitFor()
    await delay(180)
    assert.equal(await target.locator('img').count(), 0)
    assert.ok(requests.some(([id, peer]) => id === 'B' && peer === '-99'))
  })
  await test('task creation follows the selected template and submits only its configured sender', async ({
    page,
    open
  }) => {
    await page.setViewportSize({ width: 1258, height: 960 })
    const payloads = []
    const bots = [
      { id: '7', name: '发布助手' },
      { id: '8', name: '转存助手' },
      { id: '9', name: '停用助手', status: '1' }
    ].map((b) => ({ account_type: 'bot', status: '0', ...b }))
    const users = accounts.map((a, i) => ({
      ...a,
      session_path: 'local',
      display_name: i ? '青山' : '小林'
    }))
    const templates = ['个人发送', '机器人发送', '固定预览'].map((name, i) => ({
      id: String(i + 1),
      name,
      initial_limit: 10,
      revision: 'v' + i,
      order: 'desc',
      rules: {
        download_mode: 'history',
        publish_mode: i === 2 ? 'none' : 'album',
        upload_mode: i === 1 ? 'bot' : 'account',
        preview_enabled: i === 2,
        preview_account_id: i === 2 ? 'B' : null,
        preview_target_chat_id: i === 2 ? '-100' : null,
        preview_target_chat_type: 'channel'
      }
    }))
    await open('download', async (url, request) => {
      if (url.pathname.endsWith('/templates')) return { data: { list: templates } }
      if (url.pathname.endsWith('/account/list'))
        return { data: { list: url.searchParams.get('account_type') === 'bot' ? bots : users } }
      if (url.pathname.endsWith('/groups'))
        return {
          data: [
            { ...group(url.searchParams.get('id') === 'A' ? '-11' : '-22'), photo_id: 'photo' }
          ]
        }
      if (url.pathname.endsWith('/groups/avatar')) return { data: groupPhoto }
      if (url.pathname.endsWith('/profile')) return { data: { avatar_data_url: photo } }
      if (url.pathname.endsWith('/bot_chat/list')) {
        const id = url.searchParams.get('bot_id')
        return {
          data: {
            list: [{ bot_id: id, chat_id: '-9' + id, chat_type: 'channel', title: '频道' + id }]
          }
        }
      }
      if (url.pathname.endsWith('/tasks/create')) {
        payloads.push(request.postDataJSON())
        return { data: { task_id: '12', status: 'running' } }
      }
    })
    const dialog = page.getByRole('dialog')
    const field = (label) =>
      dialog
        .locator('.tg-download__dialog-field')
        .filter({ has: page.getByText(label, { exact: true }) })
        .locator('.el-select')
    const choose = async (label, text) => {
      await field(label).click()
      await page.getByRole('option').filter({ hasText: text }).click()
    }
    const create = async () => {
      await dialog.getByRole('button', { name: '确认创建' }).click()
      await dialog.waitFor({ state: 'hidden' })
    }
    await page.getByRole('button', { name: '创建任务', exact: true }).click()
    await dialog.waitFor()
    assert.equal(await dialog.getByText(/首次回溯数量|下载顺序|转发顺序/).count(), 0)
    assert.equal(await dialog.getByRole('spinbutton').count(), 0)
    await field('来源群组').locator('img').waitFor()
    assert.equal(await field('来源群组').locator('img').getAttribute('src'), groupPhoto)
    await choose('任务模板', '个人发送')
    assert.equal(await dialog.getByRole('spinbutton').count(), 0)
    await dialog.getByText(/不监听新消息/).waitFor()
    assert.equal(await dialog.getByText(/下载顺序|转发顺序|正序|倒序/).count(), 0)
    await choose('上传账号', '青山')
    await field('发布目标').getByText('群组-22').waitFor()
    assert.match(await field('来源账号').innerText(), /小林/)
    assert.equal(await dialog.getByText('群组-11', { exact: true }).count(), 1)
    if (process.env.TG_QA_OUTPUT)
      await page.screenshot({
        animations: 'disabled',
        path: path.join(process.env.TG_QA_OUTPUT, 'task-create.png')
      })
    await create()
    for (const key of ['limit', 'order', 'reverse', 'monitor', 'upload_mode'])
      assert.ok(!(key in payloads[0]), 'task must not override template ' + key)
    assert.equal(payloads[0].upload_account_id, 'B')
    assert.equal(payloads[0].account_id, 'A')
    assert.equal(payloads[0].target_chat_id, '-22')
    assert.ok(!('bot_id' in payloads[0]))
    await page.getByRole('button', { name: '创建任务', exact: true }).click()
    await choose('任务模板', '固定预览')
    await field('预览发送账号').getByText('青山').waitFor()
    assert.equal(await field('预览发送账号').locator('input').isDisabled(), true)
    await choose('任务模板', '机器人发送')
    assert.equal(await field('上传账号').count(), 0)
    await field('上传机器人').click()
    assert.equal(await page.getByRole('option').filter({ hasText: '停用助手' }).count(), 0)
    await page.getByRole('option').filter({ hasText: '转存助手' }).click()
    await choose('发布目标', '频道8')
    await choose('任务模板', '个人发送')
    assert.doesNotMatch(await field('发布目标').innerText(), /频道8/)
    await choose('任务模板', '机器人发送')
    assert.equal(await dialog.getByRole('button', { name: '确认创建' }).isDisabled(), true)
    await choose('发布目标', '频道8')
    if (process.env.TG_QA_OUTPUT)
      await page.screenshot({
        animations: 'disabled',
        path: path.join(process.env.TG_QA_OUTPUT, 'bot-task.png')
      })
    await create()
    assert.equal(payloads[1].bot_id, '8')
    assert.equal(payloads[1].target_chat_id, '-98')
    assert.equal(payloads[1].account_id, 'A')
    assert.ok(!('upload_account_id' in payloads[1]))
  })
  await test('message status rings follow each live file across unversioned byte and FFmpeg updates', async ({
    page,
    open,
    calls
  }) => {
    let phase = 0
    const progress = () => ({
      phase: phase ? 'processing' : 'downloading',
      active_files: phase ? 0 : 2,
      transferred_bytes: 52,
      total_bytes: 200,
      bytes_per_second: 23,
      files: phase
        ? [
            { message_id: 2, phase: 'audio_transcoding', percent: 72 },
            { message_id: 3, phase: 'transcoding', percent: 46 },
            { message_id: 4, phase: 'preview_frames', percent: 55 },
            { message_id: 5, phase: 'remuxing', percent: null }
          ]
        : [
            { message_id: 3, phase: 'downloading', percent: 21 },
            { message_id: 4, phase: 'downloading', percent: 31 },
            { message_id: 5, phase: 'queued', percent: null }
          ]
    })
    const task = () => ({
      task_id: '43',
      account_id: 'A',
      peer_id: '-123',
      status: phase === 2 ? 'paused' : 'running',
      template_name: '媒体处理',
      order: 'asc',
      downloaded_count: 2,
      target_count: 5,
      record_version: 'same',
      rules: { publish_mode: 'album', preview_enabled: true },
      transfer_progress: progress()
    })
    const records = ['downloaded', 'downloaded', 'downloading', 'downloading', 'pending'].map(
      (status, i) => ({
        message_id: i + 1,
        file_name: 'album-' + (i + 1) + '.mp4',
        media_type: 'video',
        status,
        grouped_id: '12345',
        size: 100000000
      })
    )
    await page.setViewportSize({ width: 1258, height: 960 })
    await open('download', async (url) => {
      if (url.pathname.endsWith('/tasks')) return { data: { list: [task()] } }
      if (url.pathname.endsWith('/tasks/detail')) return { data: { task: task(), records } }
    })
    await page.getByRole('button', { name: '下载记录', exact: true }).click()
    const detail = page.locator('.tg-download__detail')
    const rings = detail.locator('tbody .tg-file-progress')
    await rings.nth(4).waitFor()
    // The status ring and deduplication column should both fit at desktop
    // width, even when video previews are enabled. Later columns may scroll.
    const table = detail.locator('.tg-download__records')
    const dedup = table.getByRole('columnheader', { name: '去重', exact: true })
    await dedup.waitFor()
    await page.waitForFunction((header) => {
      const root = header.closest('.tg-download__records')
      return root && header.getBoundingClientRect().right <= root.getBoundingClientRect().right + 1
    }, await dedup.elementHandle())
    const values = () =>
      rings
        .locator('[role=progressbar]')
        .evaluateAll((els) => els.map((e) => e.getAttribute('aria-valuenow')))
    assert.deepEqual(await values(), ['100', '100', '21', '31', null])
    assert.match(await rings.nth(0).innerText(), /已下载/)
    assert.match(await rings.nth(4).innerText(), /排队中/)
    assert.equal(
      await detail.locator('tbody tr:first-child td:nth-child(2) .tg-file-progress').count(),
      1
    )
    if (process.env.TG_QA_OUTPUT)
      await page.screenshot({
        animations: 'disabled',
        path: path.join(process.env.TG_QA_OUTPUT, 'files.png')
      })
    phase = 1
    await rings
      .nth(2)
      .getByText(/视频转码/)
      .waitFor()
    assert.deepEqual(await values(), ['100', '72', '46', '55', null])
    assert.equal(
      await rings.nth(1).getByRole('progressbar', { name: 'FFmpeg 音频转码' }).count(),
      1
    )
    assert.equal(
      await rings.nth(3).getByRole('progressbar', { name: 'FFmpeg 预览取帧' }).count(),
      1
    )
    assert.match(await rings.nth(4).innerText(), /重封装/)
    assert.equal(await detail.locator('.tg-transfer-progress').count(), 0)
    assert.equal(calls.filter((c) => c.path.endsWith('/tasks/detail')).length, 1)
    if (process.env.TG_QA_OUTPUT) {
      await page.evaluate(() => document.documentElement.classList.add('dark'))
      await page.screenshot({
        animations: 'disabled',
        path: path.join(process.env.TG_QA_OUTPUT, 'ffmpeg.png')
      })
    }
    phase = 2
    await rings.nth(2).getByText('已暂停').waitFor()
    assert.deepEqual(await values(), ['100', '100', null, null, null])
    assert.equal(await rings.locator('.is-spinning').count(), 0)
  })
  await test('daily queue reports reservations separately from receipts on tasks and detail', async ({ page, open }) => {
    await page.setViewportSize({ width: 1258, height: 960 })
    const task = {
      task_id: '390', account_id: 'A', peer_id: '-123', target_chat_id: '-456',
      status: 'monitoring', monitor: true, order: 'asc', template_name: '每日转发',
      forwarded_count: 2, target_count: 5, record_version: 'queued',
      rules: { publish_mode: 'forward', daily_forward_limit: 2, download_mode: 'both' },
      daily: { day: '2026-12-27', used: 2, queued: 3, next_group: 1, admitted: 0 }
    }
    const records = Array.from({ length: 5 }, (_, i) => ({
      message_id: i + 1, status: i < 2 ? 'downloaded' : 'queued', file_name: 'media-' + (i + 1) + '.mp4',
      media_type: 'video', size: 2000000, published_message_ids: i < 2 ? [100 + i] : []
    }))
    await open('download', async (url) => {
      if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
      if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records } }
    })
    const summary = '今日已安排 2 / 2 条 · 排队 3 条 · 明日续发'
    await page.locator('.tg-download__task').getByText(summary, {exact: true}).waitFor()
    await page.getByRole('button', { name: '转发记录', exact: true }).click()
    const detail = page.locator('.tg-download__detail')
    await detail.getByText(summary, {exact: true}).waitFor()
    const cells = detail.locator('.tg-download__records tbody tr td:nth-child(2)')
    await cells.nth(4).getByRole('progressbar', { name: '已排队' }).waitFor()
    assert.equal(await detail.getByText(/未确认转发/).count(), 0)
    assert.equal(await cells.locator('[role=progressbar][aria-valuenow="100"]').count(), 2)
    assert.equal(await cells.getByRole('progressbar', { name: '已排队' }).count(), 3)
    if (process.env.TG_QA_OUTPUT) {
      await page.screenshot({ animations: 'disabled', path: path.join(process.env.TG_QA_OUTPUT, 'daily-queue.png') })
    }
  })
  await test('monitoring shows per-row rings and FFmpeg results only for confirmed previews', async ({
    page,
    open
  }) => {
    await page.setViewportSize({ width: 1258, height: 960 })
    const task = {
      task_id: '64', account_id: 'A', peer_id: '-123', target_chat_id: '-456',
      status: 'monitoring', monitor: true, order: 'asc', template_name: '视频发布',
      downloaded_count: 10, target_count: 10, record_version: 'idle',
      rules: { publish_mode: 'album', preview_enabled: true, download_mode: 'both' },
      transfer_progress: { files: [{ message_id: 1, phase: 'transcoding', percent: 25 }] }
    }
    const records = Array.from({ length: 10 }, (_, i) => ({
      message_id: i + 1, status: 'downloaded', file_name: 'media-' + (i + 1),
      media_type: i === 9 ? 'image' : 'video', size: 2000000,
      published_message_ids: [100 + i], preview_published: i !== 7,
      preview_root_message_id: i === 8 ? null : 200 + i, preview_frames_sent: 9
    }))
    await open('download', async (url) => {
      if (url.pathname.endsWith('/tasks')) return { data: { list: [task] } }
      if (url.pathname.endsWith('/tasks/detail')) return { data: { task, records } }
    })
    await page.getByRole('button', { name: '下载记录', exact: true }).click()
    const cells = page.locator('.tg-download__records tbody tr td:nth-child(2)')
    await cells.nth(9).locator('.tg-file-progress').waitFor()
    assert.equal(await cells.locator('[role=progressbar][aria-valuenow="100"]').count(), 10)
    assert.equal(await cells.getByText('FFmpeg 完成', { exact: true }).count(), 7)
    assert.equal(await cells.getByRole('progressbar', { name: '已下载 · FFmpeg 预览完成' }).count(), 7)
    assert.equal(await cells.getByRole('progressbar', { name: '已下载', exact: true }).count(), 3)
    assert.equal(await cells.locator('.el-tag, .is-spinning').count(), 0)
    assert.ok(await cells.locator('.tg-file-progress__label').evaluateAll((labels) =>
      labels.every((label) => label.getBoundingClientRect().right <= label.closest('td').getBoundingClientRect().right)
    ))
  })
  await test('primary uploads move before album confirmation, with preview traffic and stale polls excluded', async ({
    page,
    open
  }) => {
    let step = 0
    const task = () => ({
      task_id: '63',
      account_id: 'A',
      peer_id: '-100',
      target_chat_id: '-200',
      status: step === 3 ? 'completed' : 'running',
      monitor: false,
      downloaded_count: 5,
      target_count: 5,
      order: 'asc',
      template_name: '相册发布',
      record_version: step < 2 ? 'active' : 'published',
      rules: { publish_mode: 'album', preview_enabled: true },
      transfer_progress:
        step === 3
          ? null
          : {
              phase: 'uploading',
              active_files: step === 0 ? 3 : 5,
              transferred_bytes: step === 0 ? 225 : 500,
              total_bytes: step === 0 ? 300 : 500,
              bytes_per_second: 100,
              files: (step === 0
                ? [100, 100, 25]
                : step === 1
                  ? [100, 100, 100, 100, 100]
                  : [44]
              ).map((percent, i) => ({
                message_id: i + 1,
                phase: 'uploading',
                percent,
                primary_upload: step < 2
              }))
            }
    })
    const records = () =>
      Array.from({ length: 5 }, (_, i) => ({
        message_id: i + 1,
        status: 'downloaded',
        media_type: 'video',
        file_name: 'sample-' + (i + 1) + '.mp4',
        size: 100,
        published_message_ids: step < 2 ? [] : [100 + i],
        grouped_id: '22'
      }))
    await page.setViewportSize({ width: 1258, height: 960 })
    await open('download', async (url) => {
      if (url.pathname.endsWith('/tasks')) return { data: { list: [task()] } }
      if (url.pathname.endsWith('/tasks/detail'))
        return { data: { task: task(), records: records() } }
    })
    await page.getByRole('button', { name: '下载记录', exact: true }).click()
    const detail = page.locator('.tg-download__detail')
    const meter = detail
      .locator('.meter')
      .filter({ has: page.getByText('上传进度', { exact: true }) })
    const bar = meter.getByRole('progressbar')
    await meter.getByText('45%', { exact: true }).waitFor()
    assert.match(await meter.innerText(), /已确认 0 \/ 5/)
    assert.match(await meter.innerText(), /2 个待确认/)
    assert.equal(await bar.getAttribute('aria-valuenow'), '45')
    assert.equal(await bar.locator('.meter-arc').getAttribute('stroke-dashoffset'), '55')
    assert.equal(await detail.locator('.tg-file-progress').filter({ hasText: '待确认' }).count(), 2)
    if (process.env.TG_QA_OUTPUT) {
      await page.evaluate(() => document.documentElement.classList.add('dark'))
      await detail.locator('.el-loading-mask').first().waitFor({ state: 'hidden' })
      await page.screenshot({
        animations: 'disabled',
        path: path.join(process.env.TG_QA_OUTPUT, 'upload.png')
      })
    }
    step = 1
    await meter.getByText('等待确认', { exact: true }).waitFor()
    assert.doesNotMatch(await meter.innerText(), /100%/)
    assert.match(await meter.innerText(), /已确认 0 \/ 5/)
    step = 2
    await meter.getByText('100%', { exact: true }).waitFor()
    assert.match(await meter.innerText(), /5 \/ 5/)
    assert.doesNotMatch(await meter.innerText(), /上传中|待确认/)
    await detail.locator('.tg-file-progress').first().getByText('44%').waitFor()
    step = 3
    await detail.locator('.tg-file-progress').first().getByText('100%').waitFor()
    assert.equal(await bar.getAttribute('aria-valuenow'), '100')
    await detail.getByText(/刷新资源只更新统计/).waitFor()
    await detail.getByText(/在关联模板中开启监听并保存/).waitFor()
    assert.equal(await page.getByRole('button', { name: /更新模板|同步模板/ }).count(), 0)
  })
}
