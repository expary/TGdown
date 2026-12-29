//! Offline stress probe. Only the Telegram chunk response is simulated.
use super::*;
use crate::service::tg::download_scheduler::DownloadScheduler;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::io::AsyncReadExt;

#[derive(Default)]
struct Counter {
    live: AtomicUsize,
    peak: AtomicUsize,
}

impl Counter {
    fn enter(&self) {
        self.peak
            .fetch_max(self.live.fetch_add(1, SeqCst) + 1, SeqCst);
    }

    fn leave(&self) {
        self.live.fetch_sub(1, SeqCst);
    }

    fn max(&self) -> usize {
        assert_eq!(self.live.load(SeqCst), 0);
        self.peak.load(SeqCst)
    }
}

// Include task and offset in every chunk so that swaps or stale writes fail.
fn pattern(id: i64, index: usize) -> u8 {
    ((id as usize * 73 + index) % 251) as u8
}

#[tokio::test]
#[ignore = "run alone with environment=lowmem-multi and a writable temp directory"]
async fn profile_multi_download() {
    let workers = &crate::config::APPCOFIG.workers;
    assert_eq!(download_concurrency(), 1);
    assert_eq!(upload_chunk_concurrency(), 2);
    let scheduler = DownloadScheduler::new(workers.tg_max_concurrent_tasks);
    const JOBS: i64 = 12;
    const THREADS: u8 = 4;
    let mib = std::env::var("TGDOWN_PROBE_MIB")
        .ok()
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(24);
    assert!((3..=4096).contains(&mib));
    let size = mib * 1024 * 1024 + 37;
    let total = size as u64;
    assert_eq!(
        chunk_concurrency(total, Some(THREADS)),
        usize::from(THREADS)
    );
    let counters = Arc::new([Counter::default(), Counter::default(), Counter::default()]);
    let mut jobs = vec![];
    let start = Instant::now();
    for id in 1..=JOBS {
        let counts = counters.clone();
        jobs.push(
            scheduler
                .schedule(id, move |id, slot| {
                    in_task(id, async move {
                        drop(slot);
                        let [tasks, files, chunks] = counts.as_ref();
                        tasks.enter();
                        let dir = tempfile::tempdir().unwrap();
                        let path = dir.path().join("partial");
                        let local = Counter::default();
                        {
                            let scope = current_scope(7, Phase::Downloading, Some(total)).unwrap();
                            let _file = acquire(1 + id % 2).await.unwrap();
                            files.enter();
                            scope.start();
                            let file_chunks = &local;
                            download_chunks(
                                &path,
                                total,
                                format!("item-{id}"),
                                Some(scope.handle()),
                                &CancellationToken::new(),
                                Some(THREADS),
                                |index| async move {
                                    chunks.enter();
                                    file_chunks.enter();
                                    // Delay even indices to exercise out-of-order writes and a short tail.
                                    tokio::time::sleep(Duration::from_millis(if index % 2 == 0 {
                                        5
                                    } else {
                                        2
                                    }))
                                    .await;
                                    let len = CHUNK_SIZE.min(size - index * CHUNK_SIZE);
                                    let data = vec![pattern(id, index); len];
                                    file_chunks.leave();
                                    chunks.leave();
                                    Ok(data)
                                },
                            )
                            .await
                            .unwrap();
                            assert_eq!(local.max(), usize::from(THREADS));
                            assert_eq!(progress(id).unwrap().transferred_bytes, total);
                            files.leave();
                        }
                        assert!(progress(id).is_none());
                        let mut file = tokio::fs::File::open(&path).await.unwrap();
                        assert_eq!(file.metadata().await.unwrap().len(), total);
                        let mut buf = vec![0; CHUNK_SIZE];
                        for index in 0..size.div_ceil(CHUNK_SIZE) {
                            let len = CHUNK_SIZE.min(size - index * CHUNK_SIZE);
                            file.read_exact(&mut buf[..len]).await.unwrap();
                            assert!(
                                buf[..len].iter().all(|&b| b == pattern(id, index)),
                                "job={id}, chunk={index}"
                            );
                        }
                        tasks.leave();
                    })
                })
                .unwrap(),
        );
    }
    for job in jobs {
        job.await.unwrap();
    }
    let [tasks, files, chunks] = counters.as_ref();
    let peaks = (tasks.max(), files.max(), chunks.max());
    assert_eq!(peaks, (3, 2, 2 * usize::from(THREADS)));
    println!(
        "verified {} bytes in {JOBS} jobs in {:?}, peak (workers, files, chunks) = {peaks:?}",
        total * JOBS as u64,
        start.elapsed()
    );
}
