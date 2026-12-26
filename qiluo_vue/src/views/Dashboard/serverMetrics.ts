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
export type Metric = 'received' | 'sent' | 'cpu'
export type Interval = {
  from: number
  to: number
  cpu: number
  received: number | null
  sent: number | null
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
    return history
  }
}

export function metricSeries(history: Interval[], key: Metric) {
  const points: [number, number | null][] = []
  let peak: number | null = null
  const cutoff = (history.at(-1)?.to ?? 0) - windowMs
  for (const item of history) {
    const value = item[key]
    if (value !== null) peak = Math.max(peak ?? 0, value)
    // Values describe the interval ending at 'to'. Break the line across pauses.
    if (points.at(-1)?.[0] !== item.from) {
      if (points.length) points.push([item.from, null])
      points.push([Math.max(item.from, cutoff), value])
    }
    points.push([item.to, value])
  }
  return { current: history.at(-1)?.[key] ?? null, peak, points }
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
