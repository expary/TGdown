//! Pause only local preparation. Once the journal admits a send, wait for the
//! remote result and its checkpoint even if the task is paused in the meantime.
use super::{pipeline_error, transfer, DeliveryResult, Result};
use std::cell::Cell;
use std::future::Future;
use std::process::Output;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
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

pub(super) async fn output(command: &mut Command) -> std::io::Result<Output> {
    until_paused(async { command.kill_on_drop(true).output().await }).await
}

// File-producing encoders leave stdout available for FFmpeg's machine-readable
// clock. Image pipes and ffprobe must keep their original stdout untouched.
pub(super) async fn encode(
    command: &mut Command,
    scope: Option<&transfer::TransferScope>,
    duration: Option<Duration>,
) -> std::io::Result<Output> {
    let Some((scope, duration)) = scope.zip(duration.filter(|d| !d.is_zero())) else {
        return output(command).await;
    };
    until_paused(async {
        let mut child = command
            .args(["-nostats", "-progress", "pipe:1"])
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("FFmpeg 进度管道不可用"))?;
        let read_progress = async {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(line) = lines.next_line().await? {
                if let Some(time) = line
                    .strip_prefix("out_time_us=")
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    scope.media_time(time, duration);
                }
            }
            Ok(())
        };
        // Drain stderr while consuming progress. A pause drops both futures,
        // including the kill-on-drop child owned by wait_with_output.
        let (result, ()) = tokio::try_join!(child.wait_with_output(), read_progress)?;
        Ok(result)
    })
    .await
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
