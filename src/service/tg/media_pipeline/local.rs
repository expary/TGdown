//! Pause only local preparation. Once the journal admits a send, wait for the
//! remote result and its checkpoint even if the task is paused in the meantime.
use super::{pipeline_error, transfer, DeliveryResult, Result};
use std::cell::Cell;
use std::future::Future;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

struct Preparation {
    pause: CancellationToken,
    interrupted: Cell<bool>,
}

tokio::task_local! {
    static PREPARATION: Option<Preparation>;
}

pub(in crate::service::tg) async fn interruptible(
    pause: CancellationToken,
    work: impl Future<Output = DeliveryResult<bool>>,
) -> DeliveryResult<bool> {
    let state = Preparation {
        pause,
        interrupted: Cell::new(false),
    };
    PREPARATION
        .scope(Some(state), async {
            let result = work.await;
            // Do not mask an unrelated I/O or delivery failure racing with pause.
            if result.is_err() && PREPARATION.with(|p| p.as_ref().unwrap().interrupted.get()) {
                return Ok(false);
            }
            result
        })
        .await
}

pub(super) async fn admitted<T>(send: impl Future<Output = T>) -> T {
    PREPARATION.scope(None, send).await
}

fn paused() -> std::io::Error {
    PREPARATION.with(|state| state.as_ref().unwrap().interrupted.set(true));
    std::io::Error::new(std::io::ErrorKind::Interrupted, "本地媒体处理已暂停")
}

fn token() -> Option<CancellationToken> {
    PREPARATION
        .try_with(|state| state.as_ref().map(|s| s.pause.clone()))
        .ok()
        .flatten()
}

pub(super) fn check() -> Result<()> {
    if token().is_some_and(|pause| pause.is_cancelled()) {
        return Err(pipeline_error(paused().to_string()));
    }
    Ok(())
}

// Acquire only at the leaf operation. No job may hold a media permit across
// a network request, send delay, or another operation that needs this budget.
static MEDIA: std::sync::LazyLock<Option<Semaphore>> = std::sync::LazyLock::new(|| {
    crate::config::APPCOFIG
        .workers
        .tg_max_concurrent_media
        .map(|n| Semaphore::new(usize::from(n.get())))
});

async fn acquire(limit: Option<&Semaphore>) -> std::io::Result<Option<SemaphorePermit<'_>>> {
    until_paused(async {
        match limit {
            Some(slots) => slots
                .acquire()
                .await
                .map(Some)
                .map_err(|_| std::io::Error::other("本地媒体处理队列已关闭")),
            None => Ok(None),
        }
    })
    .await
}

pub(super) async fn permit() -> std::io::Result<Option<SemaphorePermit<'static>>> {
    acquire(MEDIA.as_ref()).await
}

// Never retain unbounded diagnostics or probe data in the server. The largest
// binary response is one RGB frame with a 1280-pixel maximum edge (< 5 MiB).
async fn bounded_read(pipe: impl AsyncRead + Unpin, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    pipe.take(limit + 1).read_to_end(&mut data).await?;
    if data.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "媒体工具输出超过限制，已停止处理并保留原件",
        ));
    }
    Ok(data)
}

async fn run(
    command: &mut Command,
    clock: Option<(&transfer::TransferScope, Duration)>,
) -> std::io::Result<Output> {
    if clock.is_some() {
        command.args(["-nostats", "-progress", "pipe:1"]);
    }
    let mut child = command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("媒体工具输出管道不可用"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("媒体工具诊断管道不可用"))?;
    let read_stdout = async {
        let Some((scope, duration)) = clock else {
            return bounded_read(stdout, 5 * 1024 * 1024).await;
        };
        // Only encoders request FFmpeg's machine-readable progress clock.
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await? {
            if let Some(time) = line
                .strip_prefix("out_time_us=")
                .and_then(|s| s.parse::<u64>().ok())
            {
                scope.media_time(time, duration);
            }
        }
        Ok(Vec::new())
    };
    let (status, stdout, stderr) =
        tokio::try_join!(child.wait(), read_stdout, bounded_read(stderr, 8192))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

pub(super) async fn output(command: &mut Command) -> std::io::Result<Output> {
    encode(command, None, None).await
}

// Start the timeout only after admission. A long transcode may precede a
// perfectly healthy short probe or thumbnail request on a small host.
pub(super) async fn timed_output(
    command: &mut Command,
    timeout_message: &str,
) -> std::io::Result<Output> {
    let _permit = permit().await?;
    until_paused(async {
        tokio::time::timeout(Duration::from_secs(30), run(command, None))
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, timeout_message.to_owned())
            })?
    })
    .await
}

pub(super) async fn encode(
    command: &mut Command,
    scope: Option<&transfer::TransferScope>,
    duration: Option<Duration>,
) -> std::io::Result<Output> {
    let _permit = permit().await?;
    until_paused(run(command, scope.zip(duration.filter(|d| !d.is_zero())))).await
}

pub(super) async fn until_paused<T, E: From<std::io::Error>>(
    run: impl Future<Output = std::result::Result<T, E>>,
) -> std::result::Result<T, E> {
    // Spawn inside the polled future. A previously committed pause wins even
    // if both futures are immediately ready. Dropping output kills the child.
    let Some(pause) = token() else {
        return run.await;
    };
    tokio::select! {
        biased;
        _ = pause.cancelled() => Err(paused().into()),
        result = run => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn paused_waiter_never_spawns_or_leaks_a_media_permit() {
        let slots = Semaphore::new(1);
        let first = acquire(Some(&slots)).await.unwrap();
        let pause = CancellationToken::new();
        let mut queued = Box::pin(interruptible(pause.clone(), async {
            let _permit = acquire(Some(&slots))
                .await
                .map_err(crate::common::error::Error::from)?;
            panic!("a cancelled operation must never reach its work");
        }));
        assert!(futures::poll!(&mut queued).is_pending());
        pause.cancel();
        assert!(!queued.await.unwrap());
        assert_eq!(slots.available_permits(), 0);
        drop(first);
        assert_eq!(slots.available_permits(), 1);
        assert!(acquire(None).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn oversized_media_pipes_fail_instead_of_returning_truncated_frames() {
        assert_eq!(bounded_read(&b"123"[..], 3).await.unwrap(), b"123");
        assert_eq!(
            bounded_read(&b"1234"[..], 3).await.unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    #[tokio::test]
    #[ignore = "requires local ffmpeg; no Telegram account needed"]
    async fn ffmpeg_machine_clock_drives_only_the_matching_message() {
        let id = -16988;
        transfer::in_task(id, async {
            let scope = transfer::processing(567, transfer::Phase::Preview).unwrap();
            let mut command = Command::new("ffmpeg");
            command.args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=16x16:rate=10:duration=1",
                "-f",
                "null",
                "-",
            ]);
            let output = encode(&mut command, Some(&scope), Some(Duration::from_secs(2)))
                .await
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let snapshot = transfer::progress(id).unwrap();
            assert_eq!(snapshot.files[0].message_id, 567);
            // FFmpeg versions report either the start of the last 10 fps
            // frame (0.9 s) or its end (1.0 s) for the null muxer.
            assert!(matches!(snapshot.files[0].percent, Some(45 | 50)));
            assert_eq!(snapshot.transferred_bytes, 0);
            assert_eq!(
                serde_json::to_value(snapshot).unwrap()["files"][0]["phase"],
                "preview"
            );
        })
        .await;
        assert!(transfer::progress(id).is_none());
    }

    #[tokio::test]
    async fn committed_pause_blocks_new_local_work_but_awaits_an_admitted_send() {
        let pause = CancellationToken::new();
        let mut confirmed = false;
        let completed = interruptible(pause.clone(), async {
            check()?;
            admitted(async {
                pause.cancel();
                tokio::task::yield_now().await;
                check()
            })
            .await?;
            confirmed = true;
            check()?;
            unreachable!()
        })
        .await
        .unwrap();
        assert!(confirmed && !completed);
        assert!(check().is_ok());
        let error = interruptible(pause, async {
            Err(pipeline_error("回执保存失败").into())
        })
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "回执保存失败");
    }
}
