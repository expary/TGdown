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

const { taskProgress, historyPage } = load('views/Dashboard/taskHistory')
const tasks = Array.from({ length: 12 }, (_, i) => ({ task_id: String(i) }))

test('shows exactly five tasks per full page and keeps server order without gaps', () => {
  const pages = [1, 2, 3].map((page) => historyPage(tasks, page))
  assert.deepEqual(
    pages.map((p) => p.items.length),
    [5, 5, 2]
  )
  assert.deepEqual(
    pages.flatMap((p) => p.items),
    tasks
  )
  assert.deepEqual(historyPage([], 3), { page: 1, offset: 0, items: [] })
  assert.equal(historyPage(tasks.slice(0, 6), 3).page, 2)
  assert.equal(historyPage(tasks.slice(0, 5), 2).page, 1)
  const update = tasks.map((task) => ({ ...task, status: 'completed' }))
  assert.deepEqual(historyPage(update, 2).items, update.slice(5, 10))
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
    '@/api/tgdownload': {
      GetTgDownloadTasks: async () => ({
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
  const list = await api.getDashboardTasks()
  assert.deepEqual(
    list.map((task) => task.destination),
    ['f', 'p', undefined]
  )
  assert.equal(list[0].current_file_name, null)
  assert.equal(list[0].forwarded_count, 4)
  assert.ok(list.every((task) => !('rules' in task)))
})
