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

test('disk rates, real peaks and capacity snapshots follow the selected interval', () => {
  const read = createHistory()
  const resources = {
    cores: 4,
    threads: 8,
    memory: { used: 2 ** 30, total: 8 * 2 ** 30 },
    storage: { used: 64 * 2 ** 30, total: 128 * 2 ** 30 }
  }
  const live = { ...sample(now), resources, disk_read: 0, disk_write: 512 }
  const previous = {
    ...bucket(now - minute),
    disk_read: 100,
    disk_write: 12,
    peak_disk_read: 900,
    peak_disk_write: 77,
    resources: { ...resources, threads: 4 }
  }
  const current = {
    ...bucket(now),
    disk_read: 200,
    disk_write: 255,
    peak_disk_read: 800,
    peak_disk_write: 1024,
    resources
  }
  const history = read(frame(now, [live], [previous, current]), true)
  const hour = trendWindow(history, 60)
  assert.equal(metricSeries(hour.data, 'disk_read').peak, 900)
  assert.equal(metricSeries(hour.data, 'disk_write').peak, 1024)
  assert.equal(hour.current.disk_read, 0)
  assert.equal(hour.current.resources.threads, 8)
  const update = { ...live, from: now, to: now + 2000, resources: { ...resources, threads: 16 } }
  const latest = read(frame(now + 2000, [update], [], false), false)
  assert.equal(trendWindow(latest, 5).current.resources.threads, 16)
  assert.equal(trendWindow(history, 5, now).current.resources.threads, 8)
})

test('old archives and missing disk counters leave gaps and never fabricate zero-rate samples', () => {
  const legacy = sample(now - 4000)
  const unavailable = { ...sample(now - 2000), disk_read: null, disk_write: null }
  const idle = { ...sample(now), disk_read: 0, disk_write: 0 }
  const read = createHistory()
  const old = read(frame(now, [legacy, unavailable], []), true)
  assert.equal(metricSeries(old.recent, 'disk_read').peak, null)
  const series = metricSeries([legacy, unavailable, idle], 'disk_write')
  assert.equal(series.current, 0)
  assert.equal(series.peak, 0)
  assert.deepEqual(
    series.points.map(([, value]) => value),
    [null, null, null, 0]
  )
  assert.equal(read(frame(now, [{ ...idle, disk_read: -1 }], []), false), undefined)
  assert.equal(read(frame(now, [{ ...idle, disk_write: 'bad' }], []), false), undefined)
  assert.equal(
    read(frame(now, [], [{ ...bucket(now), peak_disk_read: -1, peak_disk_write: 123 }]), false),
    undefined
  )
})

test('ring labels use consistent units and ignore invalid or missing capacity', () => {
  const gib = 1024 ** 3
  assert.deepEqual(metrics.capacityReading({ used: 1.5 * gib, total: 8 * gib }), {
    percent: 18.75,
    text: '1.5 / 8 GiB',
    available: '6.5 GiB'
  })
  assert.equal(metrics.capacityReading({ used: 0, total: 100 }).percent, 0)
  assert.equal(metrics.capacityReading({ used: 20, total: 20 }).percent, 100)
  for (const invalid of [
    null,
    undefined,
    {},
    { used: 0, total: 0 },
    { used: 11, total: 10 },
    { used: -1, total: 8 },
    { used: 4, total: Infinity }
  ]) {
    assert.equal(metrics.capacityReading(invalid), null)
  }
})


test('playback snaps both ends to real bucket edges, preserves gaps and raw playback', () => {
  const base = now - 60 * minute + 1500
  const minutes = Array.from({ length: 10 }, (_, i) => ({
    ...bucket(base + (i + 1) * minute, i < 5 ? 10 : 20),
    received: i < 5 ? 1024 : 2048, sent: i < 5 ? 512 : 1024,
    peak_cpu: !i ? 100 : i < 5 ? 10 : 20,
    peak_received: !i ? 8192 : i < 5 ? 1024 : 2048,
    peak_sent: !i ? 4096 : i < 5 ? 512 : 1024
  }))
  const recent = Array.from({ length: 900 }, (_, i) => sample(now - (899 - i) * 2000, 30))
  const data = createHistory()(frame(now, recent, minutes), true)
  const first = trendWindow(data, 5, base + 5 * minute)
  assert.equal(metricSeries(first.data, 'cpu').peak, 100)
  const snapped = trendWindow(data, 5, base + 5.5 * minute)
  assert.equal(snapped.start, base + minute)
  assert.equal(snapped.end, base + 6 * minute)
  for (const [key, value] of [['cpu', 20], ['received', 2048], ['sent', 1024]]) {
    assert.equal(snapped.current[key], value)
    assert.equal(metricSeries(snapped.data, key).peak, value)
  }
  const gap = trendWindow(data, 5, base + 11 * minute)
  assert.equal(gap.current, undefined)
  assert.equal(gap.data.length, 4)
  const raw = trendWindow(data, 5, now - 24.5 * minute)
  assert.equal(raw.raw, true)
  assert.equal(raw.end, now - 24.5 * minute)
  assert.equal(raw.current.cpu, 30)
})
