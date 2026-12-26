import { createMetrics, type Interval } from './serverMetrics'

const minute = 60_000
export const ranges = [5, 30, 60, 360, 1440] as const
export type TimeRange = (typeof ranges)[number]
export type TrendHistory = {
  now: number
  recent: Interval[]
  minutes: Interval[]
  legacy: boolean
}

const validRate = (n: unknown) =>
  n === null || (typeof n === 'number' && Number.isFinite(n) && n >= 0)
const validCpu = (n: number) => Number.isFinite(n) && n >= 0 && n <= 100
// Both fields are absent when the dashboard connects to a pre-I/O server.
const validDisk = (read?: number | null, write?: number | null) =>
  (read === undefined && write === undefined) || (validRate(read) && validRate(write))
function validSeries(points: Interval[], minutes: boolean, now: number): boolean {
  return (
    Array.isArray(points) &&
    points.length <= (minutes ? 2880 : 1000) &&
    points.every(
      (p, i) =>
        p &&
        Number.isSafeInteger(p.from) &&
        Number.isSafeInteger(p.to) &&
        p.from < p.to &&
        p.to <= now &&
        (!i || p.from >= points[i - 1].to) &&
        validCpu(p.cpu) &&
        validRate(p.received) &&
        validRate(p.sent) &&
        validDisk(p.disk_read, p.disk_write) &&
        (!minutes ||
          (validCpu(p.peak_cpu!) &&
            validRate(p.peak_received) &&
            validRate(p.peak_sent) &&
            validDisk(p.peak_disk_read, p.peak_disk_write)))
    )
  )
}

// The newest minute is replaced on each sample. Keep old arrays immutable so
// that looking at a specific time never shifts as live samples arrive.
function merge(previous: Interval[], updates: Interval[], cutoff: number, limit: number) {
  const first = updates[0]?.from ?? Infinity
  return previous
    .filter((p) => p.to > cutoff && p.to <= first)
    .concat(updates)
    .slice(-limit)
}

export function createHistory() {
  let history: TrendHistory | undefined
  const legacy = createMetrics()
  return (raw: string, first: boolean): TrendHistory | undefined => {
    let data
    try {
      data = JSON.parse(raw)
    } catch {
      return
    }
    // Older servers only stream cumulative counters. Keep the live five-minute view working.
    if (data?.cpu && Array.isArray(data.network)) {
      const recent = legacy(raw, first)
      if (!recent) return
      return { now: Date.now(), recent, minutes: [], legacy: true }
    }
    const now = data?.sampled_at_ms
    if (
      !Number.isSafeInteger(now) ||
      now < 1 ||
      typeof data.reset !== 'boolean' ||
      !validSeries(data.recent, false, now) ||
      !validSeries(data.minutes, true, now)
    )
      return
    const reset = first || data.reset
    history = {
      now,
      legacy: false,
      recent: merge(reset ? [] : (history?.recent ?? []), data.recent, now - 30 * minute, 1000),
      minutes: merge(reset ? [] : (history?.minutes ?? []), data.minutes, now - 1440 * minute, 2880)
    }
    return history
  }
}

// Archive buckets can start a few seconds off the clock minute or be split by a
// restart. Their peaks cannot be apportioned across a partial playback window.
function snapBoundary(buckets: Interval[], at: number, lower: number) {
  const bucket = buckets.find(({ from, to }) => from < at && at < to)
  if (!bucket) return at // keep gaps empty, including the end of a gap
  return bucket.from >= lower && at - bucket.from < bucket.to - at ? bucket.from : bucket.to
}

export function trendWindow(history: TrendHistory, range: TimeRange, until?: number) {
  const { recent, minutes, now } = history
  const span = range * minute
  const earliest = Math.max(minutes[0]?.from ?? recent[0]?.from ?? now, now - 1440 * minute)
  const latest = Math.min(now, Math.max(recent.at(-1)?.to ?? 0, minutes.at(-1)?.to ?? 0) || now)
  const minEnd = Math.min(earliest + span, latest)
  let end = Math.max(minEnd, Math.min(until ?? latest, latest))
  let start = Math.max(earliest, end - span)
  // A newly started service may have only seconds of data, even on the 24h tab.
  const raw = recent.length > 0 && start >= recent[0].from - 2500
  if (!raw) {
    end = snapBoundary(minutes, end, minEnd)
    start = snapBoundary(minutes, Math.max(earliest, end - span), earliest)
  }
  const data = raw
    ? recent.filter((item) => item.to > start && item.to <= end)
    : minutes.filter((item) => item.from >= start && item.to <= end)
  const last = (raw ? recent : minutes).at(-1)
  const tail = data.at(-1)
  return {
    data,
    start,
    end,
    minEnd,
    latest,
    raw,
    current:
      until == null
        ? last && now - last.to <= 10000
          ? recent.at(-1)
          : undefined
        : tail && end - tail.to <= (raw ? 2500 : 0)
          ? tail
          : undefined
  }
}

// Both axes share the same four grid divisions. Choose one unit for the
// whole right axis so small and large readings are easy to compare.
export function speedScale(high: number) {
  const units = ['B/s', 'KiB/s', 'MiB/s', 'GiB/s', 'TiB/s']
  const index = Math.max(
    0,
    Math.min(units.length - 1, Math.floor(Math.log(Math.max(high, 1)) / Math.log(1024)))
  )
  const unit = 1024 ** index
  const desired = Math.max(high, 4) / unit / 4
  const base = 10 ** Math.floor(Math.log10(desired))
  const step =
    ([1, 1.25, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].find((v) => base * v >= desired) ?? 10) * base
  return {
    max: step * unit * 4,
    format: (x: number) => Number((x / unit).toFixed(2)) + ' ' + units[index]
  }
}
