//! Serialize writes for one task without holding the registry lock across storage I/O.

use super::registry::{lock_task, task_snapshot};
use crate::common::error::Result;
use crate::model::tg::download_persistence::TgDownloadPersistence;

pub(super) async fn persist_task(task_id: i64) -> Result<()> {
    let _guard = lock_task(task_id).await?;
    let snapshot = task_snapshot(task_id).await?;
    TgDownloadPersistence::save_state(&snapshot).await
}
