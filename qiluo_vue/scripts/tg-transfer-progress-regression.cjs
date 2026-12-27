const fs = require('node:fs')
const path = require('node:path')
const vm = require('node:vm')
const assert = require('node:assert/strict')
const { createRequire } = require('node:module')
const appRequire = createRequire(path.resolve(__dirname, '../package.json'))
const vue = appRequire('vue')
const compiler = appRequire('vue/compiler-sfc')
const ts = appRequire('typescript')

function setup(component, props) {
  const file = path.resolve(__dirname, '../src/views/Tg/Download/components/', component + '.vue')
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
  return moduleState.exports.default.setup(props, { expose() {} })
}

const props = vue.reactive({ progress: undefined, taskStatus: 'running' })
const scope = vue.effectScope()
const state = scope.run(() => setup('TransferProgress', props))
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

const meterProps = vue.reactive({ done: 2, total: 5, taskStatus: 'running', transfer: null })
const meter = scope.run(() => setup('ProgressMeter', meterProps))
const primary = (percent, i) => ({
  message_id: i + 3,
  phase: 'uploading',
  percent,
  primary_upload: true
})
const label = () => meter.progressText.value
assert.equal(label(), '40%')
meterProps.transfer = progress({ phase: 'uploading' })
assert.equal(label(), '40%', 'old servers report confirmed items only')
meterProps.transfer.files = [primary(100, 0), primary(25, 1)]
assert.equal(label(), '65%')
assert.equal(meter.confirmedPercent.value, 40)
assert.equal(meter.live.value.pending, 1)
assert.equal(meter.live.value.sending, 1)
for (const status of ['paused', 'pausing', 'completed', 'monitoring', 'error']) {
  meterProps.taskStatus = status
  assert.equal(label(), '40%', 'stale polls cannot inflate inactive progress')
}
meterProps.taskStatus = 'running'
meterProps.transfer.files = [primary(100, 0), primary(null, 1), primary(101, 2)]
assert.equal(label(), '60%', 'unknown or malformed sizes do not advance progress')
meterProps.transfer.files = [100, 100, 100].map(primary)
assert.equal(label(), '等待确认')
assert.equal(meter.confirmedPercent.value, 40)
meterProps.done = 3
assert.equal(label(), '60%', 'a late album snapshot cannot count a confirmed file twice')
meterProps.transfer.files = [{ ...primary(78, 0), primary_upload: false }]
assert.equal(label(), '60%', 'previews, covers and frames do not count as primary media')
meterProps.done = 5
assert.equal(label(), '100%')
assert.equal(meter.live.value, null)
scope.stop()
console.log(
  'Transfer progress regression passed for legacy, queued, active, unknown and confirmed states.'
)
