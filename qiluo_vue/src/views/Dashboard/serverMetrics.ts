const windowMs = 5 * 60 * 1000
const maxGapMs = 10000

type Counters = { received: number; sent: number }
type Snapshot = {
  at: number
  cpu: number
  networks: Map<string, Counters>
  measuredAt?: number
  started?: number
}
export type Metric = 'received' | 'sent' | 'cpu' | 'disk_read' | 'disk_write'
export type Capacity = { used: number; total: number }
export type Resources = {
  cores: number | null
  threads: number
  memory: Capacity | null
  storage: Capacity | null
}
type ChartPoint = [number, number | null]
export type Interval = {
  from: number
  to: number
  cpu: number
  received: number | null
  sent: number | null
  disk_read?: number | null
  disk_write?: number | null
  resources?: Resources | null
  peak_cpu?: number
  peak_received?: number | null
  peak_sent?: number | null
  peak_disk_read?: number | null
  peak_disk_write?: number | null
}

function readSnapshot(raw: string, at: number): Snapshot | undefined {
  let sample
  try {
    sample = JSON.parse(raw)
  } catch {
    return
  }
  const cpu = sample?.cpu?.total_use
  if (!Number.isFinite(cpu) || cpu < 0 || !Array.isArray(sample.network)) return
  const networks = new Map<string, Counters>()
  for (const item of sample.network) {
    if (!item?.name || /^(lo\d*|loopback.*)$/i.test(item.name)) continue
    const { total_received: received, total_transmitted: sent } = item
    if (Number.isFinite(received) && received >= 0 && Number.isFinite(sent) && sent >= 0) {
      networks.set(item.name, { received, sent })
    }
  }
  const measuredAt = sample.sampled_at_ms || sample.process?.run_time * 1000
  return {
    at,
    cpu: Math.min(cpu, 100),
    networks,
    measuredAt: Number.isFinite(measuredAt) && measuredAt > 0 ? measuredAt : undefined,
    started: sample.process?.start_time
  }
}

// The server may share one sample between clients. Use its time interval when
// available, and never turn a reconnect or a new network interface into a spike.
export function createMetrics() {
  let previous: Snapshot | undefined
  let history: Interval[] = []
  return (raw: string, first: boolean, at = Date.now()) => {
    const sample = readSnapshot(raw, at)
    if (!sample) return
    history = history.filter((item) => item.to > at - windowMs && item.to <= at)
    const last = first ? undefined : previous
    if (last && last.started === sample.started) {
      const gap = at - last.at
      const elapsed =
        sample.measuredAt != null && last.measuredAt != null
          ? sample.measuredAt - last.measuredAt
          : gap
      if (elapsed === 0 && gap < maxGapMs) return history
      if (gap > 0 && gap <= maxGapMs && elapsed >= 500 && elapsed <= maxGapMs) {
        let received = 0
        let sent = 0
        let matched = false
        for (const [name, counters] of sample.networks) {
          const before = last.networks.get(name)
          if (!before || counters.received < before.received || counters.sent < before.sent)
            continue
          received += counters.received - before.received
          sent += counters.sent - before.sent
          matched = true
        }
        history.push({
          from: last.at,
          to: at,
          cpu: sample.cpu,
          received: matched ? (received * 1000) / elapsed : null,
          sent: matched ? (sent * 1000) / elapsed : null
        })
      }
    }
    previous = sample
    // A fresh baseline has no rate. Retain older points for the next interval.
    return history.at(-1)?.to === at ? history : []
  }
}

export function metricSeries(history: Interval[], key: Metric, from?: number) {
  const points: ChartPoint[] = []
  let peak: number | null = null
  const cutoff = from ?? (history.at(-1)?.to ?? 0) - windowMs
  for (const item of history) {
    const value = item[key] ?? null
    const high = item[`peak_${key}`] ?? value
    if (high !== null) peak = Math.max(peak ?? 0, high)
    // Values describe the interval ending at 'to'. Break the line across pauses.
    if (points.at(-1)?.[0] !== item.from) {
      if (points.length) points.push([item.from, null])
      points.push([Math.max(item.from, cutoff), value])
    }
    points.push([item.to, value])
  }
  return { current: history.at(-1)?.[key] ?? null, peak, points }
}

// Smooth only the path. Keep the original index and timestamp for hover values,
// and never average across a missing reading or a restart.
export function smoothPoints(points: ChartPoint[]): ChartPoint[] {
  if (points.length < 4) return points
  const sigma = Math.min(5, Math.max(1.5, points.length / 150))
  const weights = Array.from({ length: Math.ceil(2.5 * sigma) }, (_, i) =>
    Math.exp(-0.5 * ((i + 1) / sigma) ** 2)
  )
  return points.map(([at, value], index) => {
    if (value == null) return [at, null]
    let sum = value
    let total = 1
    for (const direction of [-1, 1]) {
      for (let i = 0; i < weights.length; i++) {
        const sample = points[index + direction * (i + 1)]?.[1]
        if (sample == null) break
        sum += sample * weights[i]
        total += weights[i]
      }
    }
    return [at, sum / total]
  })
}

export function formatSpeed(bytes: number) {
  const units = ['B/s', 'KiB/s', 'MiB/s', 'GiB/s', 'TiB/s']
  let index = 0
  while (bytes >= 1024 && index < units.length - 1) {
    bytes /= 1024
    index++
  }
  return Number(bytes.toFixed(index && bytes < 100 ? 1 : 0)) + ' ' + units[index]
}

// Use one binary unit for both numbers so the fraction agrees with the ring.
export function capacityReading(value?: Capacity | null) {
  if (
    !value ||
    !Number.isFinite(value.total) ||
    !Number.isFinite(value.used) ||
    value.total <= 0 ||
    value.used < 0 ||
    value.used > value.total
  )
    return null
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']
  let index = 0
  while (index < units.length - 1 && value.total >= 1024 ** (index + 1)) index++
  const size = (bytes: number) => Number((bytes / 1024 ** index).toFixed(1))
  return {
    percent: (value.used / value.total) * 100,
    text: size(value.used) + ' / ' + size(value.total) + ' ' + units[index],
    available: size(value.total - value.used) + ' ' + units[index]
  }
}
