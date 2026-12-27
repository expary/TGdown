const fs = require('node:fs')
const path = require('node:path')
const vm = require('node:vm')
const assert = require('node:assert/strict')
const { createRequire } = require('node:module')
const appRequire = createRequire(path.resolve(__dirname, '../package.json'))
const vue = appRequire('vue')
const compiler = appRequire('vue/compiler-sfc')
const ts = appRequire('typescript')

const file = path.resolve(__dirname, '../src/views/Tg/Download/components/TransferProgress.vue')
const source = fs.readFileSync(file, 'utf8')
const parsed = compiler.parse(source, { filename: file })
assert.deepEqual(parsed.errors, [])
const script = compiler.compileScript(parsed.descriptor, { id: 'transfer-progress-regression' })
const compiled = ts.transpileModule(script.content, {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText
const moduleState = { exports: {} }
vm.runInNewContext(
  compiled,
  {
    require(id) {
      if (id === 'vue') return vue
      if (id === 'element-plus') return {}
      throw new Error('Unexpected import ' + id)
    },
    exports: moduleState.exports,
    module: moduleState
  },
  { filename: file }
)

const props = vue.reactive({ progress: undefined, taskStatus: 'running' })
const scope = vue.effectScope()
const state = scope.run(() => moduleState.exports.default.setup(props, { expose() {} }))
const transfer = () => state.transfer.value
const progress = (overrides = {}) => ({
  phase: 'downloading',
  active_files: 2,
  transferred_bytes: 1024 ** 2,
  total_bytes: 4 * 1024 ** 2,
  bytes_per_second: 512 * 1024,
  eta_seconds: 6,
  ...overrides
})

assert.equal(transfer(), null, 'legacy tasks have no byte progress')
props.progress = progress({ phase: 'idle' })
assert.equal(transfer(), null, 'idle transfers are hidden')
props.progress = progress({ phase: 'processing' })
assert.equal(transfer(), null, 'local media work never displays a stale network speed')

props.progress = progress()
assert.equal(transfer().label, '下载中')
assert.equal(transfer().activeFiles, 2)
assert.equal(transfer().amount, '1.00 MiB / 4.00 MiB')
assert.equal(transfer().percentage, 25)
assert.equal(transfer().speed, '512.0 KiB/s')
assert.equal(transfer().remaining, '预计剩余 6 秒')

props.progress = progress({ phase: 'queued', active_files: 0 })
assert.equal(transfer().queued, true)
assert.equal(transfer().label, '等待传输名额')

props.progress = progress({ total_bytes: null, eta_seconds: null })
assert.equal(transfer().amount, '1.00 MiB')
assert.equal(transfer().totalKnown, false)
assert.equal(transfer().remaining, '剩余时间计算中')

props.progress = progress({
  active_files: -2,
  transferred_bytes: Number.NaN,
  total_bytes: Number.POSITIVE_INFINITY,
  bytes_per_second: -20,
  eta_seconds: -1
})
assert.equal(transfer().activeFiles, 0)
assert.equal(transfer().amount, '0 B')
assert.equal(transfer().speed, '0 B/s')
assert.equal(transfer().totalKnown, false)
props.progress = progress({ bytes_per_second: 0.5 })
assert.equal(transfer().speed, '0 B/s')

props.progress = progress({ phase: 'uploading', transferred_bytes: 8 * 1024 ** 2 })
assert.equal(transfer().percentage, 100, 'percentage is bounded')
assert.equal(transfer().uploaded, true)
assert.equal(transfer().remaining, '等待 Telegram 确认')
assert.equal(props.taskStatus, 'running', 'byte completion does not complete the task')

for (const taskStatus of ['paused', 'monitoring', 'completed', 'error']) {
  props.taskStatus = taskStatus
  assert.equal(transfer(), null, 'finished/inactive tasks do not show stale transfer activity')
}
scope.stop()
console.log(
  'Transfer progress regression passed for legacy, queued, active, unknown and confirmed states.'
)
