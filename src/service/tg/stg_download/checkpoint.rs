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
                if !state.accepting_work() {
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
                if !admitted && super::daily::cursor(&state.task).is_some() {
                    // No file work. Persist the inbox and the waiting state
                    // together in finish(), never a spurious interrupted send.
                    return Ok(None);
                }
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
        let snapshot = writer
            .update(|s| {
                if !s.running {
                    return Err(Error::conflict("任务已停止，不能写入旧进度"));
                }
                s.writable_snapshot()
            })
            .await?;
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
                if !state.accepting_work() {
                    return Ok(None);
                }
                let active = super::daily::active(&state.task, state.records.len());
                if ids.iter().any(|id| {
                    !state
                        .record_positions
                        .get(id)
                        .is_some_and(|i| active.contains(i))
                }) {
                    return Err(Error::Message("消息未进入当前转发批次，已阻止发送".into()));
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
                if !s.running {
                    return Err(Error::conflict("任务已停止，不能写入旧回执"));
                }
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
        let snapshot = writer
            .update(|s| {
                if !s.running {
                    return Err(Error::conflict("任务已停止，不能重复收尾"));
                }
                if let Some(pending) = &s.pending_control {
                    // Let the reservation drain, but never overwrite a pause whose
                    // commit is still unknown. Keep even late receipts in memory.
                    let error = Error::conflict(pending.message());
                    state::stop_after_failed_save(
                        s,
                        &Error::conflict("控制操作未能及时确认，本轮进度没有提交。"),
                    );
                    return Err(error);
                }
                s.writable_snapshot()
            })
            .await?;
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

mod control;
mod template;

#[cfg(test)]
mod tests;
