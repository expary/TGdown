//! Pause only local preparation. Once the journal admits a send, wait for the
//! remote result and its checkpoint even if the task is paused in the meantime.
use super::{pipeline_error, DeliveryResult, Result};
use std::cell::Cell;
use std::future::Future;
use std::process::Output;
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
    // Spawn inside the polled future. A previously committed pause wins even
    // if both futures are immediately ready. Dropping output kills the child.
    let run = async { command.kill_on_drop(true).output().await };
    let Some(pause) = token() else {
        return run.await;
    };
    tokio::select! {
        biased;
        _ = pause.cancelled() => Err(paused()),
        result = run => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
