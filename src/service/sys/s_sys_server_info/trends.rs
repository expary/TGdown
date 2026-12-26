//! One machine sampler feeds all dashboards. Only timings and aggregate
//! measurements are retained, never paths, device names or network identifiers.
use super::SAMPLE_PERIOD;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    fs::{self, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use sysinfo::{DiskRefreshKind, Disks, MemoryRefreshKind, Networks, System};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const RETENTION: u64 = 24 * HOUR;
const RECENT: u64 = 30 * MINUTE;
const MAX_GAP: u64 = 10_000;
const DIRECTORY: &str = "data/server-trends";

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
struct Point {
    from: u64,
    to: u64,
    cpu: f32,
    received: Option<u64>,
    sent: Option<u64>,
    // Older on-disk samples predate disk counters and capacity readings.
    #[serde(default)]
    disk_read: Option<u64>,
    #[serde(default)]
    disk_write: Option<u64>,
    #[serde(default)]
    resources: Option<Resources>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
struct Capacity {
    used: u64,
    total: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
struct Resources {
    cores: Option<usize>,
    threads: usize,
    memory: Option<Capacity>,
    storage: Option<Capacity>,
}

type Counters = HashMap<String, (u64, u64)>;
struct Reading {
    at: u64,
    clock: Instant,
    networks: Counters,
    disks: Counters,
    resources: Option<Resources>,
}

// Match devices before adding deltas. Hot-plug and reset counters must never
// turn a device's entire lifetime traffic into a single spike.
fn byte_rates(previous: &Counters, current: &Counters, elapsed: f64) -> (Option<u64>, Option<u64>) {
    let mut delta = None;
    for (name, &(rx, tx)) in current {
        let Some(&(old_rx, old_tx)) = previous.get(name) else {
            continue;
        };
        if rx < old_rx || tx < old_tx {
            continue;
        }
        let (received, sent) = delta.get_or_insert((0u64, 0u64));
        *received = received.saturating_add(rx - old_rx);
        *sent = sent.saturating_add(tx - old_tx);
    }
    let per_second = |bytes: u64| (bytes as f64 / elapsed).round() as u64;
    (
        delta.map(|(rx, _)| per_second(rx)),
        delta.map(|(_, tx)| per_second(tx)),
    )
}

fn rates(previous: &Reading, current: &Reading, cpu: f32) -> Option<Point> {
    let elapsed = current
        .clock
        .checked_duration_since(previous.clock)?
        .as_secs_f64();
    let wall = current.at.checked_sub(previous.at)?;
    if !(500..=MAX_GAP).contains(&wall) || !(0.5..=10.0).contains(&elapsed) || !cpu.is_finite() {
        return None;
    }
    let (received, sent) = byte_rates(&previous.networks, &current.networks, elapsed);
    let (disk_read, disk_write) = byte_rates(&previous.disks, &current.disks, elapsed);
    Some(Point {
        from: previous.at,
        to: current.at,
        cpu: cpu.clamp(0., 100.),
        received,
        sent,
        disk_read,
        disk_write,
        resources: current.resources,
    })
}

#[derive(Default)]
struct Volumes {
    counters: Counters,
    storage: Option<Capacity>,
}

impl Volumes {
    fn add(&mut self, id: String, total: u64, available: u64, io: (u64, u64)) {
        if total == 0 || available > total || self.counters.contains_key(&id) {
            return;
        }
        let storage = self.storage.get_or_insert(Capacity { used: 0, total: 0 });
        storage.total = storage.total.saturating_add(total);
        storage.used = storage.used.saturating_add(total - available);
        self.counters.insert(id, io);
    }

    fn sample() -> Self {
        // Re-enumerate mounted volumes so that an unavailable device cannot
        // leave cached counters or storage sizes behind after an unmount.
        let disks = Disks::new_with_refreshed_list_specifics(
            DiskRefreshKind::nothing().with_storage().with_io_usage(),
        );
        let mut volumes = Self::default();
        for disk in disks.list() {
            #[cfg(target_os = "linux")]
            {
                let name = disk.name().to_string_lossy();
                if !(name.starts_with("/dev/") || disk.mount_point() == Path::new("/"))
                    || ["/dev/loop", "/dev/ram", "/dev/zram"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix))
                {
                    continue;
                }
            }
            // Count bind mounts only once. Windows volume labels may be empty
            // or shared across drives, so use the mount path there.
            #[cfg(unix)]
            let id = {
                use std::os::unix::fs::MetadataExt;
                fs::metadata(disk.mount_point())
                    .map(|m| m.dev().to_string())
                    .unwrap_or_else(|_| disk.name().to_string_lossy().into_owned())
            };
            #[cfg(not(unix))]
            let id = disk.mount_point().to_string_lossy().into_owned();
            let io = disk.usage();
            volumes.add(
                id,
                disk.total_space(),
                disk.available_space(),
                (io.total_read_bytes, io.total_written_bytes),
            );
        }
        // On unsupported filesystems sysinfo returns zero for both lifetime
        // counters. Report a gap, not a fabricated zero rate. Idle mounted
        // devices with nonzero lifetime counters still report 0 B/s.
        volumes.counters.retain(|_, pair| *pair != (0, 0));
        volumes
    }
}

fn external(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !name.starts_with("loopback")
        && !name
            .strip_prefix("lo")
            .is_some_and(|tail| tail.bytes().all(|c| c.is_ascii_digit()))
}

#[derive(Default)]
struct Meter {
    system: System,
    networks: Networks,
    previous: Option<Reading>,
}

impl Meter {
    fn measure(&mut self) -> Option<Point> {
        static CORES: LazyLock<Option<usize>> = LazyLock::new(System::physical_core_count);
        self.system.refresh_cpu_usage();
        self.system
            .refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        self.networks.refresh(true);
        let Volumes { counters, storage } = Volumes::sample();
        let total = self.system.total_memory();
        let next = Reading {
            at: now_ms(),
            clock: Instant::now(),
            networks: self
                .networks
                .iter()
                .filter(|(name, _)| external(name))
                .map(|(name, n)| (name.clone(), (n.total_received(), n.total_transmitted())))
                .collect(),
            disks: counters,
            resources: Some(Resources {
                cores: *CORES,
                threads: self.system.cpus().len(),
                memory: (total > 0).then(|| Capacity {
                    total,
                    used: self.system.used_memory().min(total),
                }),
                storage,
            }),
        };
        let point = self
            .previous
            .as_ref()
            .and_then(|prev| rates(prev, &next, self.system.global_cpu_usage()));
        self.previous = Some(next);
        point
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
struct Minute {
    #[serde(flatten)]
    mean: Point,
    peak_cpu: f32,
    peak_received: Option<u64>,
    peak_sent: Option<u64>,
    peak_disk_read: Option<u64>,
    peak_disk_write: Option<u64>,
    // Keep unrounded totals until the final division, even for very low rates.
    #[serde(skip)]
    byte_ms: [u128; 4],
}

impl Minute {
    fn totals(p: Point) -> [u128; 4] {
        let ms = (p.to - p.from) as u128;
        [p.received, p.sent, p.disk_read, p.disk_write]
            .map(|rate| rate.unwrap_or_default() as u128 * ms)
    }

    fn new(p: Point) -> Self {
        Self {
            mean: p,
            peak_cpu: p.cpu,
            peak_received: p.received,
            peak_sent: p.sent,
            peak_disk_read: p.disk_read,
            peak_disk_write: p.disk_write,
            byte_ms: Self::totals(p),
        }
    }
    fn extend(&mut self, p: Point) {
        let ms = (p.to - self.mean.from) as u128;
        let weight = (p.to - p.from) as f32 / ms as f32;
        self.mean.cpu += (p.cpu - self.mean.cpu) * weight;
        for (sum, part) in self.byte_ms.iter_mut().zip(Self::totals(p)) {
            *sum += part;
        }
        let [rx, tx, read, write] = self.byte_ms.map(|total| ((total + ms / 2) / ms) as u64);
        self.mean.received = p.received.map(|_| rx);
        self.mean.sent = p.sent.map(|_| tx);
        self.mean.disk_read = p.disk_read.map(|_| read);
        self.mean.disk_write = p.disk_write.map(|_| write);
        // Capacity is a snapshot at the end of the bucket, not a rate.
        self.mean.resources = p.resources;
        self.mean.to = p.to;
        self.peak_cpu = self.peak_cpu.max(p.cpu);
        self.peak_received = self.peak_received.max(p.received);
        self.peak_sent = self.peak_sent.max(p.sent);
        self.peak_disk_read = self.peak_disk_read.max(p.disk_read);
        self.peak_disk_write = self.peak_disk_write.max(p.disk_write);
    }
}

#[derive(Default)]
struct History {
    recent: VecDeque<Point>,
    minutes: VecDeque<Minute>,
    version: u64,
}

#[derive(Serialize)]
struct Frame {
    sampled_at_ms: u64,
    reset: bool,
    recent: Vec<Point>,
    minutes: Vec<Minute>,
}

impl History {
    fn add(&mut self, point: Point) {
        if self
            .minutes
            .back()
            .is_some_and(|last| last.mean.to > point.from)
        {
            return;
        }
        // Keep discontinuities (restarts, interface resets) as gaps even within a minute.
        if let Some(last) = self.minutes.back_mut().filter(|m| {
            m.mean.to == point.from
                && m.mean.from / MINUTE == point.from / MINUTE
                && m.mean.received.is_some() == point.received.is_some()
                && m.mean.disk_read.is_some() == point.disk_read.is_some()
        }) {
            last.extend(point);
        } else {
            self.minutes.push_back(Minute::new(point));
        }
        self.recent.push_back(point);
        self.version += 1;
        self.expire(point.to);
    }

    fn expire(&mut self, now: u64) {
        while self.recent.len() > 1000
            || self
                .recent
                .front()
                .is_some_and(|p| p.to <= now.saturating_sub(RECENT))
        {
            self.recent.pop_front();
        }
        while self.minutes.len() > 2880
            || self
                .minutes
                .front()
                .is_some_and(|p| p.mean.to <= now.saturating_sub(RETENTION))
        {
            self.minutes.pop_front();
        }
    }

    fn frame(&self, previous: Option<u64>) -> Frame {
        // On reconnect or after a slow consumer missed a tick, send one complete snapshot.
        let reset = previous.and_then(|v| v.checked_add(1)) != Some(self.version);
        let recent = if reset {
            self.recent.iter().copied().collect()
        } else {
            self.recent.back().copied().into_iter().collect()
        };
        let minutes = if reset {
            self.minutes.iter().copied().collect()
        } else {
            self.minutes.back().copied().into_iter().collect()
        };
        Frame {
            sampled_at_ms: now_ms(),
            reset,
            recent,
            minutes,
        }
    }
}

// Hourly files bound disk use. Short batched appends keep filesystem work off
// the HTTP worker. A torn final line does not invalidate earlier samples.
fn archive(dir: &Path, hour: u64) -> PathBuf {
    dir.join(format!("samples-{hour}.jsonl"))
}
fn prune(dir: &Path, now: u64) -> io::Result<()> {
    let oldest = now.saturating_sub(RETENTION) / HOUR;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(hour) = name
            .to_str()
            .and_then(|s| s.strip_prefix("samples-"))
            .and_then(|s| s.strip_suffix(".jsonl"))
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        if hour < oldest && entry.file_type()?.is_file() && entry.path() == archive(dir, hour) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn restore(dir: &Path, now: u64) -> History {
    let mut history = History::default();
    let cutoff = now.saturating_sub(RETENTION);
    for hour in cutoff / HOUR..=now / HOUR {
        let path = archive(dir, hour);
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() < 2_000_000) {
            continue;
        }
        let Ok(data) = fs::read(path) else { continue };
        for p in data
            .split(|&byte| byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<Point>(line).ok())
        {
            if p.to > cutoff
                && p.to <= now
                && p.to / HOUR == hour
                && (500..=MAX_GAP).contains(&p.to.saturating_sub(p.from))
                && (0.0..=100.).contains(&p.cpu)
                && p.received.is_some() == p.sent.is_some()
                && p.disk_read.is_some() == p.disk_write.is_some()
            {
                history.add(p);
            }
        }
    }
    history.expire(now);
    history
}

fn append(dir: &Path, samples: &[Point]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    for batch in samples.chunk_by(|a, b| a.to / HOUR == b.to / HOUR) {
        let path = archive(dir, batch[0].to / HOUR);
        if path.is_symlink() {
            return Err(io::Error::other("invalid metrics archive"));
        }
        let mut file = OpenOptions::new()
            .read(true)
            .create(true)
            .append(true)
            .open(path)?;
        let mut bytes = Vec::new();
        // Separate a truncated record left behind by a crash from the next batch.
        if file.metadata()?.len() > 0 {
            let mut last = [0];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                bytes.push(b'\n');
            }
        }
        for point in batch {
            serde_json::to_writer(&mut bytes, point)?;
            bytes.push(b'\n');
        }
        file.write_all(&bytes)?;
    }
    Ok(())
}

static HISTORY: LazyLock<Mutex<History>> = LazyLock::new(Default::default);
static TICKS: LazyLock<watch::Sender<()>> = LazyLock::new(|| watch::channel(()).0);

static SHUTDOWN: LazyLock<CancellationToken> = LazyLock::new(CancellationToken::new);

#[derive(Default)]
struct Recorder {
    meter: Meter,
    pending: Vec<Point>,
    current_hour: Option<u64>,
    write_failed: bool,
}

impl Recorder {
    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        if let Err(error) = append(Path::new(DIRECTORY), &self.pending) {
            if !self.write_failed {
                tracing::warn!("监控历史写入失败，仍可在内存中回看: {error}");
            }
            self.write_failed = true;
        } else {
            self.write_failed = false;
        }
        self.pending.clear();
    }

    fn tick(mut self) -> Self {
        let now = now_ms();
        if self.current_hour != Some(now / HOUR) {
            self.current_hour = Some(now / HOUR);
            let dir = Path::new(DIRECTORY);
            if let Err(error) = fs::create_dir_all(dir).and_then(|_| prune(dir, now)) {
                tracing::warn!("监控历史清理失败: {error}");
            }
        }
        if let Some(p) = self.meter.measure() {
            HISTORY.lock().unwrap().add(p);
            self.pending.push(p);
        }
        TICKS.send_replace(());
        if self.pending.len() >= 5 {
            self.flush();
        }
        self
    }
}

pub fn start_trends() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {
        let restored = tokio::task::spawn_blocking(|| restore(Path::new(DIRECTORY), now_ms()))
            .await
            .unwrap_or_default();
        *HISTORY.lock().unwrap() = restored;
        let mut recorder = Recorder::default();
        let mut interval = tokio::time::interval(SAMPLE_PERIOD);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = SHUTDOWN.cancelled() => break,
                _ = interval.tick() => {}
            }
            recorder = tokio::task::spawn_blocking(move || recorder.tick())
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!("服务器采样中断: {error}");
                    Recorder::default()
                });
        }
        let _ = tokio::task::spawn_blocking(move || recorder.flush()).await;
    })
}

pub fn stop_trends() {
    SHUTDOWN.cancel();
}

pub(super) fn events() -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = stream::unfold((TICKS.subscribe(), None), |(mut rx, previous)| async move {
        if previous.is_some() {
            tokio::select! {
                _ = SHUTDOWN.cancelled() => return None,
                result = rx.changed() => result.ok()?,
            }
        }
        rx.borrow_and_update();
        let (frame, version) = {
            let history = HISTORY.lock().unwrap();
            (history.frame(previous), history.version)
        };
        let event = Event::default().json_data(frame).ok()?;
        Some((Ok(event), (rx, Some(version))))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(from: u64, cpu: f32, rate: Option<u64>) -> Point {
        Point {
            from,
            to: from + 2000,
            cpu,
            received: rate,
            sent: rate.map(|v| 2 * v),
            disk_read: None,
            disk_write: None,
            resources: None,
        }
    }

    #[test]
    fn rates_use_elapsed_time_and_only_continuous_interfaces() {
        for name in ["lo", "lo0", "Loopback Pseudo-Interface 1"] {
            assert!(!external(name));
        }
        assert!(external("localnet"));
        let clock = Instant::now();
        let a = Reading {
            at: 5000,
            clock,
            networks: HashMap::from([("eth0".into(), (100, 30)), ("wifi".into(), (10, 20))]),
            disks: HashMap::from([("a".into(), (100, 800)), ("b".into(), (20, 10))]),
            resources: None,
        };
        let mut b = Reading {
            at: 7010,
            clock: clock + Duration::from_secs(2),
            networks: HashMap::from([
                ("eth0".into(), (1100, 50)),
                ("wifi".into(), (0, 10000)),
                ("new".into(), (1000000, 1000000)),
            ]),
            disks: HashMap::from([
                ("a".into(), (200, 1300)),
                ("b".into(), (10, 2000)),
                ("c".into(), (4000, 8000)),
            ]),
            resources: None,
        };
        let p = rates(&a, &b, 108.).unwrap();
        assert_eq!((p.cpu, p.received, p.sent), (100., Some(500), Some(10)));
        assert_eq!((p.disk_read, p.disk_write), (Some(50), Some(250)));
        b.disks.remove("a");
        let missing = rates(&a, &b, 20.).unwrap();
        assert_eq!((missing.disk_read, missing.disk_write), (None, None));
        assert_eq!(missing.received, Some(500));
        b.networks.remove("eth0");
        assert_eq!(rates(&a, &b, 20.).unwrap().received, None);
        b.at = a.at + MAX_GAP + 1;
        assert!(rates(&a, &b, 20.).is_none());
        b.at = a.at - 1;
        assert!(rates(&a, &b, 20.).is_none());
    }

    #[test]
    fn mounted_volumes_deduplicate_and_report_idle_and_active_rates() {
        let mut volumes = Volumes::default();
        volumes.add("one".into(), 100, 22, (20, 32));
        volumes.add("one".into(), 100, 22, (1000, 2000));
        volumes.add("two".into(), 1000, 650, (70, 10));
        volumes.add("unavailable".into(), 0, 0, (30, 40));
        volumes.add("bad".into(), 2, 10, (1, 2));
        assert_eq!(
            volumes.storage,
            Some(Capacity {
                used: 428,
                total: 1100
            })
        );
        let before = volumes.counters;
        assert_eq!(before.len(), 2);
        assert_eq!(byte_rates(&before, &before, 2.), (Some(0), Some(0)));
        let after = HashMap::from([("one".into(), (100, 72)), ("two".into(), (90, 30))]);
        assert_eq!(byte_rates(&before, &after, 2.5), (Some(40), Some(24)));
    }

    #[test]
    fn new_and_legacy_samples_keep_io_peaks_and_last_capacity_separate() {
        let old: Point =
            serde_json::from_str(r#"{"from":0,"to":2000,"cpu":10,"received":4,"sent":5}"#).unwrap();
        assert_eq!(
            (old.disk_read, old.disk_write, old.resources),
            (None, None, None)
        );
        let mut h = History::default();
        h.add(old);
        let resources = Resources {
            cores: Some(2),
            threads: 4,
            memory: Some(Capacity {
                used: 510,
                total: 900,
            }),
            storage: Some(Capacity {
                used: 1500,
                total: 4000,
            }),
        };
        h.add(Point {
            disk_read: Some(10),
            disk_write: Some(0),
            ..point(2000, 10., Some(4))
        });
        h.add(Point {
            to: 8000,
            disk_read: Some(1),
            disk_write: Some(60),
            resources: Some(resources),
            ..point(4000, 10., Some(4))
        });
        h.add(point(8000, 10., Some(4)));
        assert_eq!(h.minutes.len(), 3);
        let bucket = h.minutes[1];
        assert_eq!(
            (bucket.mean.disk_read, bucket.mean.disk_write),
            (Some(4), Some(40))
        );
        assert_eq!(
            (bucket.peak_disk_read, bucket.peak_disk_write),
            (Some(10), Some(60))
        );
        assert_eq!(bucket.mean.resources, Some(resources));
        let frame = serde_json::to_value(h.frame(None)).unwrap();
        assert_eq!(frame["minutes"][1]["peak_disk_write"], 60);
        assert_eq!(frame["recent"][2]["resources"]["memory"]["used"], 510);
        assert!(frame["minutes"][2]["disk_write"].is_null());
    }

    #[test]
    fn minutes_preserve_weighted_means_peak_values_and_gaps() {
        let mut h = History::default();
        h.add(point(0, 80., Some(10)));
        h.add(Point {
            to: 6000,
            ..point(2000, 20., Some(1))
        });
        let m = h.minutes[0];
        assert_eq!(
            (m.mean.cpu, m.mean.received, m.mean.sent),
            (40., Some(4), Some(8))
        );
        assert_eq!(
            (m.peak_cpu, m.peak_received, m.peak_sent),
            (80., Some(10), Some(20))
        );
        h.add(point(6000, 12., None));
        h.add(point(8000, 11., Some(2)));
        h.add(point(12000, 10., Some(5)));
        h.add(point(12000, 10., Some(5)));
        assert_eq!((h.minutes.len(), h.recent.len()), (4, 5));
        let frame = h.frame(None);
        assert!(frame.reset);
        assert_eq!(frame.recent.len(), 5);
        let encoded = serde_json::to_value(frame).unwrap();
        assert_eq!(encoded["minutes"][0]["peak_received"], 10);
        assert!(encoded["minutes"][0].get("byte_ms").is_none());
        let delta = h.frame(Some(4));
        assert!(!delta.reset);
        assert_eq!((delta.recent.len(), delta.minutes.len()), (1, 1));
        assert!(h.frame(Some(3)).reset);
    }

    #[test]
    fn rolling_windows_keep_only_the_last_half_hour_and_day() {
        let mut history = History::default();
        for index in 0..=RETENTION / 2000 {
            history.add(point(index * 2000, 10., Some(index)));
        }
        assert_eq!(history.recent.len(), 900);
        assert_eq!(history.minutes.len(), 1441);
        assert_eq!(
            history.recent.front().unwrap().from,
            RETENTION + 2000 - RECENT
        );
        history.expire(2 * RETENTION + 2000);
        assert!(history.recent.is_empty() && history.minutes.is_empty());
    }

    #[test]
    fn archive_recovers_after_truncation_and_prunes_only_expired_samples() {
        let dir =
            std::env::temp_dir().join(format!("tgdown-trends-{}-{}", std::process::id(), now_ms()));
        fs::create_dir(&dir).unwrap();
        let now = 50 * HOUR + 5000;
        let a = point(50 * HOUR - 3000, 20., Some(4));
        let b = point(50 * HOUR - 1000, 40., None);
        let c = point(50 * HOUR + 1000, 30., Some(6));
        append(&dir, &[point(HOUR, 10., None), a, b]).unwrap();
        OpenOptions::new()
            .append(true)
            .open(archive(&dir, 50))
            .unwrap()
            .write_all(b"{\"from\":")
            .unwrap();
        append(&dir, &[c, point(now, 90., Some(10))]).unwrap();
        fs::write(dir.join("unrelated.jsonl"), b"ok").unwrap();
        let restored = restore(&dir, now);
        assert_eq!(restored.frame(None).recent, vec![a, b, c]);
        prune(&dir, now).unwrap();
        assert!(!archive(&dir, 1).exists());
        assert!(archive(&dir, 49).exists() && dir.join("unrelated.jsonl").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
