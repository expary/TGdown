//! The single write boundary for download tasks. A failed write means the
//! caller did not receive confirmation. Storage may already contain the value.

use super::records::{merge_batch, stage_page_at};
use super::registry::{self, lock_task, DownloadTaskState};
use super::{archive, state};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask, TgMediaItem};
use crate::model::tg::download_persistence::{DownloadSnapshot, TgDownloadPersistence};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Write {
    Create,
    Template,
    Control,
    Freeze,
    Progress,
    BeforeSend,
    Confirm,
    Finish,
}

// The application and failure-injection tests exercise exactly the same ordering.
pub(super) trait SnapshotStore: Sync {
    async fn load(&self, id: i64) -> Result<DownloadSnapshot>;
    async fn save(&self, reason: Write, snapshot: &DownloadSnapshot) -> Result<()>;
    async fn delete(&self, id: i64) -> Result<()>;
}

impl SnapshotStore for TgDownloadPersistence {
    async fn load(&self, id: i64) -> Result<DownloadSnapshot> {
        TgDownloadPersistence::load_one(id).await
    }
    async fn save(&self, reason: Write, snapshot: &DownloadSnapshot) -> Result<()> {
        tracing::trace!(
            task_id = snapshot.task.task_id,
            ?reason,
            "saving download checkpoint"
        );
        TgDownloadPersistence::save_state(snapshot).await
    }

    async fn delete(&self, id: i64) -> Result<()> {
        TgDownloadPersistence::delete_state(id).await
    }
}

pub(super) struct Checkpoints<S>(S);
pub(super) static CHECKPOINTS: Checkpoints<TgDownloadPersistence> =
    Checkpoints(TgDownloadPersistence);

impl<S: SnapshotStore> Checkpoints<S> {
    pub(super) async fn create(&self, task: &TgDownloadTask) -> Result<()> {
        let state = DownloadTaskState::new(task.clone());
        self.0
            .save(Write::Create, &state.writable_snapshot()?)
            .await?;
        registry::register(state).await
    }

    pub(super) async fn delete(&self, id: i64) -> Result<()> {
        let writer = lock_task(id).await?;
        writer.update(|state| state::check_delete(state)).await?;
        self.0.delete(id).await?;
        writer.remove().await?;
        Ok(())
    }

    pub(super) async fn control(&self, id: i64, pause: bool) -> Result<TgDownloadTask> {
        let writer = lock_task(id).await?;
        let archived = writer
            .update(|s| {
                if !pause {
                    if let Some(reason) = &s.template_error {
                        return Err(Error::bad_request(reason.clone()));
                    }
                }
                Ok(s.archived.map(|a| (a, s.task_view())))
            })
            .await?;
        if let Some((summary, task)) = archived {
            if pause && task.status == "paused" {
                return Ok(task);
            }
            if pause || !matches!(task.status.as_str(), "paused" | "error") {
                return Err(Error::bad_request("任务当前不能执行该操作"));
            }
            let saved = archive::verify(self.0.load(id).await?, summary).await?;
            let restored =
                tokio::task::spawn_blocking(move || DownloadTaskState::from_snapshot(saved))
                    .await
                    .map_err(|e| Error::Message(format!("下载任务索引恢复中断: {e}")))?;
            let next = state::pause_transition(&restored, false)?;
            // Do not expose the records or admit a worker until resume itself is durable.
            self.0.save(Write::Control, &next).await?;
            return writer
                .update(|s| {
                    s.hydrate(restored);
                    Ok(state::apply_control(s, next))
                })
                .await;
        }
        let snapshot = writer.update(|s| state::pause_transition(s, pause)).await?;
        // Do not expose pending or cancel reads on a failed write. In-flight
        // transfers can finish during the save, so merge control fields only.
        self.0.save(Write::Control, &snapshot).await?;
        let summary = archive::after_save(&snapshot).await;
        let (task, retired) = writer
            .update(|s| {
                let task = state::apply_control(s, snapshot);
                Ok((task, summary.map(|summary| s.archive(summary))))
            })
            .await?;
        drop(retired);
        Ok(task)
    }

    /// None stops this cycle before any transfer. A partial history page is
    /// persisted by finish() as pending before the scheduler slot is released.
    pub(super) async fn freeze(
        &self,
        id: i64,
        items: Vec<TgMediaItem>,
        through: Option<i32>,
        via_upload: bool,
        before: Option<i32>,
    ) -> Result<Option<Vec<usize>>> {
        let writer = lock_task(id).await?;
        let now = chrono::Local::now().fixed_offset();
        let Some((positions, snapshot)) = writer
            .update(|state| {
                if state.pause_requested || !state.running {
                    return Ok(None);
                }
                let new_selection = !items.is_empty() || state.history_scan.is_some();
                let positions = stage_page_at(state, items, through, via_upload, before, &now)?;
                if before.is_some() {
                    return Ok(None);
                }
                // A direct forward has no download positions. Even when all
                // records came from yesterday's inbox, persist its reservation.
                let admitted = state.task.daily.is_some_and(|q| q.admitted > 0);
                let snapshot = (new_selection || !positions.is_empty() || admitted)
                    .then(|| state.writable_snapshot())
                    .transpose()?;
                Ok(Some((positions, snapshot)))
            })
            .await?
        else {
            return Ok(None);
        };
        if let Some(snapshot) = snapshot {
            self.0.save(Write::Freeze, &snapshot).await?;
        }
        Ok(Some(positions))
    }

    pub(super) async fn progress(&self, id: i64) -> Result<()> {
        let writer = lock_task(id).await?;
        let snapshot = writer.snapshot().await?;
        self.0.save(Write::Progress, &snapshot).await
    }

    pub(super) async fn before_send(
        &self,
        id: i64,
        batch: &[TgDownloadRecord],
        ids: &[i32],
    ) -> Result<bool> {
        let writer = lock_task(id).await?;
        let Some(snapshot) = writer
            .update(|state| {
                if state.pause_requested || !state.running {
                    return Ok(None);
                }
                super::daily::before_send(state, super::daily::today())?;
                merge_batch(state, batch, ids)?;
                Ok(Some(state.writable_snapshot()?))
            })
            .await?
        else {
            return Ok(false);
        };
        if let Err(error) = self.0.save(Write::BeforeSend, &snapshot).await {
            // The caller cannot have sent yet. Restore the original batch,
            // including any older unresolved intents. Avoid a full Arc copy.
            drop(snapshot);
            writer.update(|s| merge_batch(s, batch, &[])).await?;
            return Err(Error::Message(format!(
                "无法保存发送前状态，已阻止发送: {error}"
            )));
        }
        Ok(true)
    }

    pub(super) async fn confirm(&self, id: i64, batch: &[TgDownloadRecord]) -> Result<()> {
        let writer = lock_task(id).await?;
        let snapshot = writer
            .update(|s| {
                merge_batch(s, batch, &[])?;
                s.writable_snapshot()
            })
            .await?;
        // Telegram may have committed. Never discard an in-memory receipt,
        // allow another send or delete files on a failed confirmation.
        self.0.save(Write::Confirm, &snapshot).await.map_err(|e| {
            Error::Message(format!(
                "保存媒体处理或发送回执失败，已停止，请先核对目标群组: {e}"
            ))
        })
    }

    pub(super) async fn finish(
        &self,
        id: i64,
        result: Result<Option<i32>>,
        seeding: bool,
        verify: impl FnOnce(&DownloadSnapshot, i32) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let writer = lock_task(id).await?;
        let snapshot = writer.snapshot().await?;
        let result = match (result, snapshot.pending_scan_through) {
            (Ok(cursor), Some(through)) if !snapshot.pause_requested => {
                let check = snapshot.clone();
                tokio::task::spawn_blocking(move || verify(&check, through))
                    .await
                    .unwrap_or_else(|_| {
                        Err(Error::Message("本批下载文件校验中断，已保留进度".into()))
                    })
                    .map(|()| cursor)
            }
            (result, _) => result,
        };
        let candidate = state::end_snapshot(snapshot, result, seeding);
        let saved = self.0.save(Write::Finish, &candidate).await;
        // Count receipts outside the registry, after the final save is confirmed.
        let archive = if saved.is_ok() {
            archive::after_save(&candidate).await
        } else {
            None
        };
        // Only a successful commit may publish a cursor and clear the frozen range.
        let retired = writer
            .update(|s| {
                state::apply_completion(s, candidate, &saved);
                Ok(archive.map(|summary| s.archive(summary)))
            })
            .await?;
        drop(retired);
        saved
    }
}

mod template;

#[cfg(test)]
mod tests;
