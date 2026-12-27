//! A control operation may have committed despite a lost reply. Reconcile
//! against the writer database before changing admission or dropping records.
use super::*;
use crate::service::tg::stg_download::registry::{PendingControl, TaskWrite};
use std::sync::Arc;

impl<S: SnapshotStore> Checkpoints<S> {
    // Only load_one's explicit not-found means absence. An unreadable task,
    // missing history part or failed query must never confirm a deletion.
    async fn read_back(&self, task: &TgDownloadTask) -> Result<Option<DownloadSnapshot>> {
        match self.0.load(task.task_id).await {
            Ok(saved)
                if saved.task.task_id == task.task_id
                    && saved.task.created_at == task.created_at
                    && saved.task.account_id == task.account_id
                    && saved.task.peer_id == task.peer_id =>
            {
                Ok(Some(saved))
            }
            Ok(_) => Err(Error::conflict("任务实例已变化，不能覆盖同编号任务")),
            Err(Error::WithStatus(axum::http::StatusCode::NOT_FOUND, _)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn matches_saved(
        saved: DownloadSnapshot,
        expected: &DownloadSnapshot,
    ) -> Result<bool> {
        let expected = expected.clone();
        tokio::task::spawn_blocking(move || -> Result<bool> {
            Ok(saved.fingerprint()? == expected.fingerprint()?)
        })
        .await
        .map_err(|e| Error::Message(format!("任务快照核对中断: {e}")))?
    }

    async fn check_change(saved: DownloadSnapshot, expected: &DownloadSnapshot) -> Result<bool> {
        let same_status = saved.task.status == expected.task.status
            && saved.pause_requested == expected.pause_requested;
        let matched = Self::matches_saved(saved, expected).await?;
        if same_status && !matched {
            return Err(Error::conflict("任务状态相同但记录不一致，已停止调度"));
        }
        Ok(matched)
    }

    pub(in crate::service::tg::stg_download) async fn create(
        &self,
        task: &TgDownloadTask,
    ) -> Result<()> {
        let id = task.task_id;
        if registry::read_all(|tasks| tasks.contains_key(&id)).await {
            return Err(Error::conflict("下载任务已注册"));
        }
        let mut state = DownloadTaskState::new(task.clone());
        let snapshot = state.writable_snapshot()?;
        if let Err(error) = self.0.save(Write::Create, &snapshot).await {
            let check = async {
                let Some(saved) = self.read_back(task).await? else {
                    return Ok(false);
                };
                if !Self::matches_saved(saved, &snapshot).await? {
                    return Err(Error::conflict("创建结果与原任务不一致，已停止调度"));
                }
                Ok(true)
            }
            .await;
            match check {
                Ok(true) => (),
                Ok(false) => return Err(error),
                Err(cause) => {
                    state.pending_control = Some(PendingControl::Create);
                    registry::register(state).await?;
                    return Err(uncertain(id, PendingControl::Create.message(), cause));
                }
            }
        }
        registry::register(state).await
    }

    // A repeated HTTP request receives a new generated ID and timestamp.
    // Only look for a matching creation while its first outcome is unresolved.
    pub(in crate::service::tg::stg_download) async fn retry_create(
        &self,
        task: &TgDownloadTask,
    ) -> Result<Option<TgDownloadTask>> {
        let candidates = registry::read_all(|tasks| {
            tasks
                .values()
                .filter(|s| {
                    matches!(s.pending_control, Some(PendingControl::Create))
                        && s.task.account_id == task.account_id
                        && s.task.peer_id == task.peer_id
                })
                .map(|s| s.task.clone())
                .collect::<Vec<_>>()
        })
        .await;
        for original in candidates {
            let id = original.task_id;
            let mut retry = task.clone();
            retry.task_id = id;
            retry.created_at.clone_from(&original.created_at);
            if serde_json::to_vec(&retry)? != serde_json::to_vec(&original)? {
                continue;
            }
            if let Some(writer) = self.reconcile(lock_task(id).await?).await? {
                return writer.update(|s| Ok(Some(s.task.clone()))).await;
            }
        }
        Ok(None)
    }

    pub(in crate::service::tg::stg_download) async fn delete(&self, id: i64) -> Result<()> {
        let Some(writer) = self.reconcile(lock_task(id).await?).await? else {
            return Ok(());
        };
        writer.update(|s| state::check_delete(s)).await?;
        if let Err(error) = self.0.delete(id).await {
            let task = writer.update(|s| Ok(s.task.clone())).await?;
            match self.read_back(&task).await {
                Ok(None) => (),
                Ok(Some(_)) => return Err(error),
                Err(cause) => return Self::hold(&writer, PendingControl::Delete, cause).await,
            }
        }
        writer.remove().await?;
        Ok(())
    }

    async fn hold(writer: &TaskWrite, operation: PendingControl, cause: Error) -> Result<()> {
        let message = operation.message();
        let id = writer
            .update(|s| {
                s.pending_control = Some(operation);
                Ok(s.task.task_id)
            })
            .await?;
        Err(uncertain(id, message, cause))
    }

    async fn save_control(&self, writer: &TaskWrite, snapshot: &DownloadSnapshot) -> Result<()> {
        let Err(error) = self.0.save(Write::Control, snapshot).await else {
            return Ok(());
        };
        let check = match self.read_back(&snapshot.task).await {
            Ok(Some(saved)) => Self::check_change(saved, snapshot).await,
            Ok(None) => Err(Error::conflict("任务快照缺失，不能确认状态变更")),
            Err(e) => Err(e),
        };
        match check {
            Ok(true) => Ok(()),
            Ok(false) => Err(error),
            Err(cause) => {
                Self::hold(
                    writer,
                    PendingControl::Change(Arc::new(snapshot.clone())),
                    cause,
                )
                .await
            }
        }
    }

    // Keep the original task writer throughout verification. A waiter for a
    // removed entry cannot accidentally acquire a replacement with that ID.
    pub(super) async fn reconcile(&self, writer: TaskWrite) -> Result<Option<TaskWrite>> {
        let Some((operation, task, archived)) = writer
            .update(|s| {
                Ok(s.pending_control
                    .clone()
                    .map(|op| (op, s.task.clone(), s.archived.is_some())))
            })
            .await?
        else {
            return Ok(Some(writer));
        };
        let Some(saved) = self
            .read_back(&task)
            .await
            .map_err(|e| uncertain(task.task_id, operation.message(), e))?
        else {
            if matches!(operation, PendingControl::Change(_)) {
                return Err(Error::conflict("原任务快照缺失，已停止调度，请核对数据库"));
            }
            // An uncommitted creation and a committed deletion both leave
            // no task behind. This also invalidates blocked writers.
            writer.remove().await?;
            return Ok(None);
        };
        match operation {
            PendingControl::Create => {
                let expected = DownloadTaskState::new(task).writable_snapshot()?;
                if !Self::matches_saved(saved, &expected).await? {
                    return Err(Error::conflict("创建结果与原任务不一致，已停止调度"));
                }
            }
            PendingControl::Change(candidate) => {
                if Self::check_change(saved, &candidate).await? {
                    // A cold resume must rebuild the indexes. For a hot pause
                    // retain downloads and receipts completed during the outage.
                    let restored = if archived {
                        let snapshot = (*candidate).clone();
                        Some(
                            tokio::task::spawn_blocking(move || {
                                DownloadTaskState::from_snapshot(snapshot)
                            })
                            .await
                            .map_err(|e| Error::Message(format!("下载任务索引恢复中断: {e}")))?,
                        )
                    } else {
                        None
                    };
                    Self::apply_saved(&writer, Arc::unwrap_or_clone(candidate), restored).await?;
                    return Ok(Some(writer));
                }
            }
            PendingControl::Delete => (), // Still present, so the delete failed.
        }
        let retired = writer.update(|s| Ok(s.pending_control.take())).await?;
        drop(retired);
        Ok(Some(writer))
    }

    pub(in crate::service::tg::stg_download) async fn reconcile_pending(&self) {
        let ids = registry::read_all(|tasks| {
            tasks
                .values()
                .filter(|s| s.pending_control.is_some())
                .map(|s| s.task.task_id)
                .collect::<Vec<_>>()
        })
        .await;
        for id in ids {
            if let Ok(writer) = lock_task(id).await {
                if let Err(error) = self.reconcile(writer).await {
                    tracing::warn!(task_id = id, "任务仍待核对: {error}");
                }
            }
        }
    }

    pub(in crate::service::tg::stg_download) async fn control(
        &self,
        id: i64,
        pause: bool,
    ) -> Result<TgDownloadTask> {
        let writer = lock_task(id).await?;
        let retry = writer
            .update(|s| {
                Ok(matches!(
                    &s.pending_control,
                    Some(PendingControl::Change(change)) if change.pause_requested == pause
                ))
            })
            .await?;
        let writer = self
            .reconcile(writer)
            .await?
            .ok_or_else(|| Error::not_found("下载任务不存在"))?;
        if retry {
            if let Some(applied) = writer
                .update(|s| {
                    Ok((s.pause_requested == pause
                        && matches!(
                            s.task.status.as_str(),
                            "paused" | "pausing" | "pending" | "completed"
                        ))
                    .then(|| s.task.clone()))
                })
                .await?
            {
                return Ok(applied);
            }
        }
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
            self.save_control(&writer, &next).await?;
            return Self::apply_saved(&writer, next, Some(restored)).await;
        }
        let snapshot = writer.update(|s| state::pause_transition(s, pause)).await?;
        // Do not expose pending or cancel reads on a failed write. In-flight
        // transfers can finish during the save, so merge control fields only.
        self.save_control(&writer, &snapshot).await?;
        Self::apply_saved(&writer, snapshot, None).await
    }

    // Direct acknowledgements and delayed read-backs retire the same history.
    // Publish the result and drop the admission guard in one registry update.
    async fn apply_saved(
        writer: &TaskWrite,
        snapshot: DownloadSnapshot,
        restored: Option<DownloadTaskState>,
    ) -> Result<TgDownloadTask> {
        let summary = archive::after_save(&snapshot).await;
        let (task, retired, pending) = writer
            .update(|s| {
                if let Some(loaded) = restored {
                    s.hydrate(loaded);
                }
                let task = state::apply_control(s, snapshot);
                Ok((
                    task,
                    summary.map(|summary| s.archive(summary)),
                    s.pending_control.take(),
                ))
            })
            .await?;
        drop((retired, pending));
        Ok(task)
    }
}

fn uncertain(id: i64, message: &str, cause: Error) -> Error {
    tracing::warn!(task_id = id, "任务控制操作等待回读核对: {cause}");
    Error::conflict(format!("任务 {id} 的{message}。系统将自动核对"))
}
