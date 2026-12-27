//! Shared restart fixtures and cross-module download scenarios.
use super::{recovery, registry};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask};
use crate::service::tg::test_fixtures::filter_task;
use std::sync::Arc;

mod cleanup;
mod cycles;
mod daily;
mod fetches;
mod forwarding;
mod receipts;
mod restarts;
mod scans;

pub(crate) use receipts::check_repair_recovery;

pub(crate) async fn cleanup_batch(
    task: &TgDownloadTask,
    records: &mut [TgDownloadRecord],
    journal: &impl crate::service::tg::media_pipeline::Journal,
) -> crate::common::error::Result<()> {
    super::delivery::cleanup_batch(task, records, journal).await
}

pub(crate) fn restored_album(
    task: &TgDownloadTask,
    records: &[TgDownloadRecord],
) -> Vec<TgDownloadRecord> {
    let mut state = running_state();
    state.task = task.clone();
    state.records = Arc::new(records.to_vec().into());
    let snapshot = serde_json::from_slice(&serde_json::to_vec(&state.snapshot()).unwrap()).unwrap();
    recovery::restore_snapshot(snapshot)
        .records
        .iter()
        .cloned()
        .collect()
}

pub(super) fn running_state() -> registry::DownloadTaskState {
    let mut task = filter_task();
    task.status = "running".into();
    let mut state = registry::DownloadTaskState::new(task);
    state.running = true;
    state.last_scanned_message_id = Some(15);
    state
}
