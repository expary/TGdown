const assert = require('node:assert/strict')
const { readFileSync } = require('node:fs')
const { join } = require('node:path')
const { test } = require('node:test')
const ts = require('typescript')

function load(name, imports = {}) {
  const source = readFileSync(join(__dirname, '../src', name + '.ts'), 'utf8')
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
  })
  const exports = {}
  new Function('require', 'exports', outputText)((id) => {
    assert.ok(Object.hasOwn(imports, id), 'Unexpected import ' + id)
    return imports[id]
  }, exports)
  return exports
}

const { taskProgress, receiptLabels, dashboardDate } = load('views/Dashboard/taskHistory')
const tasks = Array.from({ length: 12 }, (_, i) => ({ task_id: String(12 - i), status: 'completed' }))

test('legacy responses use stable chronological paging without losing rows', async () => {
  let rows = tasks
  const api = load('api/dashboard/tg', {
    '@/api/tgaccount': {},
    '@/api/tgaccount/names': load('api/tgaccount/names'),
    '@/api/tgdownload': { GetTgTaskSummary: async () => ({ data: { list: rows } }) }
  })
  const pages = await Promise.all([1, 2, 3].map(page => api.getDashboardTasks('workplace', page)))
  assert.deepEqual(pages.map(p => p.list.length), [5, 5, 2])
  assert.deepEqual(pages.flatMap(p => p.list.map(row => row.task_id)), tasks.map(row => row.task_id))
  rows = []
  assert.equal((await api.getDashboardTasks('workplace', 3)).page, 1)
  rows = tasks.slice(0, 6)
  assert.equal((await api.getDashboardTasks('workplace', 3)).page, 2)
  rows = tasks.slice(0, 5)
  assert.equal((await api.getDashboardTasks('workplace', 2)).page, 1)
})

test('counts use integer-safe flooring for records and large transfers', () => {
  for (const [downloaded_count, deduplicated_count, expected] of [[29, 0, 29], [55, 2, 57], [58, 0, 58]]) {
    const row = taskProgress({ downloaded_count, deduplicated_count, target_count: 100 })
    assert.equal(Math.floor(row.percent), expected)
  }
  for (const [done, total, percent] of [[29, 100, 29], [999, 1000, 99.9], [0, 0, null],
    [5, undefined, null], [Number.MAX_SAFE_INTEGER - 1, Number.MAX_SAFE_INTEGER, 99.9]]) {
    const row = taskProgress({ status: 'running', transfer_progress: {
      phase: 'downloading', transferred_bytes: done, total_bytes: total
    } })
    assert.equal(row.transfer.percent, percent)
  }
  assert.deepEqual(receiptLabels({published_count: 1, publish_total: 3, preview_count: 0, preview_total: 2}, 'published', 'preview'), ['published 1 / 3', 'preview 0 / 2'])
  assert.deepEqual(receiptLabels({}, 'published', 'preview'), [])
})

test('server offset timestamps display the same instant and legacy values stay labelled', () => {
  const original = process.env.TZ
  try {
    for (const zone of ['UTC', 'Asia/Shanghai']) {
      process.env.TZ = zone
      assert.equal(dashboardDate('2026-01-10T01:02:03+00:00'), dashboardDate('2026-01-10T09:02:03+08:00'))
      assert.equal(dashboardDate('2026-01-10T01:02:03', 'unknown'), '2026-01-10T01:02:03 · unknown')
    }
  } finally {
    if (original === undefined) delete process.env.TZ
    else process.env.TZ = original
  }
})

test('uses confirmed receipts for forward progress and counts skipped downloads only once', () => {
  const task = { target_count: 10, downloaded_count: 5, deduplicated_count: 2, forwarded_count: 3 }
  const forward = taskProgress({ ...task, forward: true })
  assert.equal(forward.done, 3)
  assert.equal(forward.skipped, 0)
  assert.equal(forward.percent, 30)
  assert.equal(taskProgress(task).percent, 70)
  assert.equal(taskProgress({ ...task, forward: true, forwarded_count: undefined }).percent, null)
  assert.equal(taskProgress({ ...task, target_count: 0 }).percent, null)
  assert.equal(taskProgress({ downloaded_count: 9999, target_count: 10000 }).percent, 99.9)
  assert.equal(taskProgress({ downloaded_count: -1, target_count: 10 }).percent, null)
  assert.equal(taskProgress({ downloaded_count: 0, target_count: 10 }).percent, 0)
})

test('separates current byte transfers from counts and never carries stale speed into a pause', () => {
  const transfer = {
    phase: 'uploading',
    active_files: 2,
    total_bytes: 8,
    transferred_bytes: 3,
    bytes_per_second: 8192
  }
  const task = {
    status: 'running',
    forward: true,
    forwarded_count: 4,
    target_count: 10,
    transfer_progress: transfer
  }
  assert.equal(taskProgress(task).percent, 40)
  assert.deepEqual(taskProgress(task).transfer, {
    phase: 'uploading',
    files: 2,
    percent: 37.5,
    speed: 8192
  })
  for (const status of ['pausing', 'paused', 'completed', 'error', 'monitoring']) {
    assert.equal(taskProgress({ ...task, status }).transfer, null)
  }
  assert.equal(taskProgress(task, true).transfer, null)
  transfer.phase = 'downloading'
  transfer.total_bytes = null
  assert.equal(taskProgress(task).transfer.percent, null)
  assert.equal(taskProgress(task).transfer.speed, 8192)
  transfer.phase = 'queued'
  assert.equal(taskProgress(task).transfer, null)
  assert.equal(taskProgress(task).queued, true)
})

test('maps the destination without exposing private task rules or local names for forwarding', async () => {
  const api = load('api/dashboard/tg', {
    '@/api/tgaccount': {},
    '@/api/tgaccount/names': load('api/tgaccount/names'),
    '@/api/tgdownload': {
      GetTgTaskSummary: async () => ({
        data: {
          list: [
            {
              rules: { publish_mode: 'forward' },
              target_chat_id: 'f',
              forwarded_count: 4,
              current_file_name: 'private'
            },
            { rules: { publish_mode: 'none', preview_enabled: true, preview_target_chat_id: 'p' } },
            { rules: { publish_mode: 'none' }, target_chat_id: 'unused' }
          ]
        }
      })
    }
  })
  const { list } = await api.getDashboardTasks()
  assert.deepEqual(
    list.map((task) => task.destination),
    ['f', 'p', undefined]
  )
  assert.equal(list[0].current_file_name, null)
  assert.equal(list[0].forwarded_count, 4)
  assert.ok(list.every((task) => !('rules' in task)))
})
