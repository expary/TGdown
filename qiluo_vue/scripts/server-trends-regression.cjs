const assert = require('node:assert/strict')
const { readFileSync } = require('node:fs')
const { join } = require('node:path')
const { test } = require('node:test')
const ts = require('typescript')

function dashboardModule(name, imports = {}) {
  const source = readFileSync(join(__dirname, '../src/views/Dashboard', name + '.ts'), 'utf8')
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

const metrics = dashboardModule('serverMetrics')
const { metricSeries, smoothPoints } = metrics
const { createHistory, trendWindow, speedScale } = dashboardModule('serverHistory', {
  './serverMetrics': metrics
})
const minute = 60_000
const now = 172800000
const sample = (to, cpu = 25) => ({ from: to - 2000, to, cpu, received: 1024, sent: 512 })
const bucket = (to, cpu = 25) => ({
  ...sample(to, cpu),
  from: to - minute,
  peak_cpu: 95,
  peak_received: 8192,
  peak_sent: 4096
})
const frame = (at, recent, minutes, reset = true) =>
  JSON.stringify({ sampled_at_ms: at, reset, recent, minutes })

test('incremental samples replace a rolling minute without shifting a frozen history view', () => {
  const read = createHistory()
  const before = read(frame(now, [sample(now)], [bucket(now)]), true)
  const updated = { ...bucket(now), to: now + 2000, cpu: 26 }
  const after = read(frame(now + 2000, [sample(now + 2000, 44)], [updated], false), false)
  assert.equal(before.recent.length, 1)
  assert.equal(before.minutes[0].cpu, 25)
  assert.deepEqual(after.minutes, [updated])
  assert.equal(after.recent.length, 2)
  const reset = read(frame(now + 4000, [sample(now + 4000)], [], true), false)
  assert.equal(reset.recent.length, 1)
  assert.equal(reset.minutes.length, 0)
})

test('recent windows use detail, older windows retain actual peaks and honor both boundaries', () => {
  const recent = Array.from({ length: 900 }, (_, i) => sample(now - (899 - i) * 2000, 30))
  const minutes = Array.from({ length: 1440 }, (_, i) => bucket(now - (1439 - i) * minute))
  const data = createHistory()(frame(now, recent, minutes), true)
  assert.equal(trendWindow(data, 5).data.length, 150)
  assert.equal(trendWindow(data, 30).data.length, 900)
  const hour = trendWindow(data, 60)
  assert.equal(hour.raw, false)
  assert.equal(hour.current.cpu, 30)
  assert.equal(hour.data.length, 60)
  assert.equal(metricSeries(hour.data, 'cpu').peak, 95)
  assert.equal(metricSeries(hour.data, 'sent').peak, 4096)
  const first = trendWindow(data, 5, 0)
  assert.equal(first.start, now - 1440 * minute)
  assert.equal(first.data.length, 5)
  assert.equal(first.current.cpu, 25)
  assert.equal(trendWindow(data, 1440, now).data.length, 1440)
  assert.equal(trendWindow(data, 5, now + minute).end, now)
  const sparse = createHistory()(
    frame(now, [sample(now)], [{ ...bucket(now), from: now - 2000 }]),
    true
  )
  assert.equal(trendWindow(sparse, 1440).raw, true)
})

test('smoothing softens an isolated spike, never crosses a gap or mutates samples', () => {
  const points = [0, 0, 0, 100, 0, 0, 0, null, 50, 50, 50].map((value, i) => [i * 2000, value])
  const result = smoothPoints(points)
  assert.deepEqual(
    result.map(([time]) => time),
    points.map(([time]) => time)
  )
  assert.equal(points[3][1], 100)
  assert.ok(result[3][1] > result[2][1] && result[3][1] < 100)
  assert.ok(result[2][1] > result[1][1] && result[1][1] > 0)
  assert.deepEqual(result[7], [14000, null])
  assert.ok(result.slice(8).every(([, value]) => Math.abs(value - 50) < 1e-8))
  const { points: broken, peak } = metricSeries([sample(now - 20000, 80), sample(now, 10)], 'cpu')
  assert.equal(peak, 80)
  assert.ok(broken.some(([, val]) => val === null))
  smoothPoints(broken).forEach(([at, value], index) => {
    const [time, original] = broken[index]
    assert.equal(at, time)
    if (original == null) assert.equal(value, null)
    else assert.ok(Math.abs(value - original) < 1e-8)
  })
})

test('rejects unordered, future and invalid samples and keeps the previous valid state', () => {
  const read = createHistory()
  read(frame(now, [sample(now)], []), true)
  for (const invalid of [
    'null',
    '{}',
    'bad',
    frame(now, [sample(now, 101)], []),
    frame(now, [sample(now + 1)], []),
    frame(now, [sample(now), sample(now)], []),
    frame(now, [], [sample(now)]),
    frame(now, [{ ...sample(now), sent: -100 }], [])
  ]) {
    assert.equal(read(invalid, false), undefined)
  }
  const next = read(frame(now + 2000, [sample(now + 2000)], [], false), false)
  assert.equal(next.recent.length, 2)
})

test('zero and high transfer rates have four evenly spaced divisions with one unit per axis', () => {
  for (const rate of [0, 16, 1023, 1024, 1555066, 8 * 1024 ** 3]) {
    const axis = speedScale(rate)
    assert.ok(axis.max >= rate && axis.max > 0)
    const ticks = Array.from({ length: 5 }, (_, i) => axis.format((axis.max * i) / 4))
    assert.equal(new Set(ticks).size, 5)
    assert.equal(new Set(ticks.map((t) => t.split(' ')[1])).size, 1)
  }
})
