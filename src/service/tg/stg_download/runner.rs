//! Admit one worker per task. Run a single scan, transfer and delivery cycle.

use super::delivery::{publish_pending, verify_batch_files};
use super::fetch::download_positions;
use super::forward;
use super::records::{stage_downloads, stage_page};
use super::registry::{lock_task, task_snapshot, DOWNLOAD_TASKS};
use super::scanning::{monitor_batch_size, scan_batch, ScanPage};
use super::state::{
    apply_completion, can_start, end_snapshot, finish_idle_monitor, needs_monitor_seed,
    should_schedule_task,
};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::TgMediaScan;
use crate::model::tg::download_persistence::TgDownloadPersistence;
use crate::service::tg::download_scheduler::{DownloadScheduler, Reservation};
use crate::service::tg::transfer;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

static TASK_WORKER_STARTED: AtomicBool = AtomicBool::new(false);
static TASK_SCHEDULER: Lazy<Arc<DownloadScheduler>> =
    Lazy::new(|| DownloadScheduler::new(crate::config::APPCOFIG.workers.tg_max_concurrent_tasks));

pub(super) fn schedule_task(task_id: i64) {
    TASK_SCHEDULER.schedule(task_id, |id, reservation| {
        transfer::in_task(id, run_task_once(id, reservation))
    });
}

pub(super) fn ensure_task_worker() {
    if TASK_WORKER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.tick().await; // Creation and restore already schedule the initial run.
        loop {
            interval.tick().await;
            let task_ids = DOWNLOAD_TASKS
                .lock()
                .await
                .values()
                .filter(|state| should_schedule_task(&state.task.status, state.task.monitor))
                .map(|state| state.task.task_id)
                .collect::<Vec<_>>();
            for task_id in task_ids {
                schedule_task(task_id);
            }
        }
    });
}

pub(super) async fn run_task_once(task_id: i64, reservation: Reservation) {
    let (
        task,
        pending_scan_through,
        history_scan,
        after_message_id,
        seed_monitor_cursor,
        was_monitoring,
    ) = {
        let Ok(_guard) = lock_task(task_id).await else {
            return;
        };
        let mut tasks = DOWNLOAD_TASKS.lock().await;
        // From here the registry lock and running flag protect the start. A resume
        // after completion must be able to schedule even before this future drops.
        drop(reservation);
        let Some(state) = tasks.get_mut(&task_id) else {
            return;
        };
        if !can_start(state) {
            return;
        }
        let seed_monitor_cursor = state.pending_scan_through.is_none()
            && needs_monitor_seed(&state.task, state.last_scanned_message_id);
        let monitoring_cycle = state.task.monitor && state.last_scanned_message_id.is_some();
        let was_monitoring = monitoring_cycle && state.task.status == "monitoring";
        let after_message_id = if monitoring_cycle {
            state.last_scanned_message_id
        } else {
            None
        };
        state.running = true;
        state.task.status = "running".into();
        state.task.error = None;
        (
            state.task.clone(),
            state.pending_scan_through,
            state.history_scan,
            after_message_id,
            seed_monitor_cursor,
            was_monitoring,
        )
    };

    let mut idle = false;
    let result = async {
        let ScanPage {
            items,
            through: scanned_through_message_id,
            before,
        } = if let Some(through) = pending_scan_through {
            ScanPage::empty(Some(through))
        } else {
            let scan = TgMediaScan {
                account_id: task.account_id,
                peer_id: task.peer_id,
                chat_type: task.chat_type.clone(),
                limit: Some(if after_message_id.is_some() {
                    monitor_batch_size(crate::config::APPCOFIG.workers.tg_monitor_batch_size)
                } else {
                    task.limit
                }),
                order: Some(task.order.clone()),
                reverse: None,
            };
            scan_batch(scan, after_message_id, Some(&task), history_scan).await?
        };
        if seed_monitor_cursor {
            return Ok(scanned_through_message_id);
        }
        if was_monitoring && items.is_empty() && scanned_through_message_id.is_none() {
            // A pause can arrive during network I/O. Serialize the decision with
            // control changes just like a normal completion, without a snapshot.
            let _guard = lock_task(task_id).await?;
            let mut tasks = DOWNLOAD_TASKS.lock().await;
            if let Some(state) = tasks.get_mut(&task_id) {
                if finish_idle_monitor(state) {
                    idle = true;
                    return Ok(None);
                }
            }
        }
        // Resolve permissions outside all registry and persistence locks. A
        // resumed batch keeps its recorded transport, even after a settings change.
        let via_upload = forward::plan(&task, &items).await?;
        let positions = {
            let _guard = lock_task(task_id).await?;
            let (positions, checkpoint) = {
                let mut tasks = DOWNLOAD_TASKS.lock().await;
                let state = tasks
                    .get_mut(&task_id)
                    .ok_or_else(|| Error::not_found("下载任务不存在"))?;
                if state.pause_requested {
                    return Ok(None);
                }
                let new_selection = !items.is_empty() || state.history_scan.is_some();
                if before.is_some() {
                    stage_page(state, items, scanned_through_message_id, via_upload, before)?;
                    // finish_cycle durably checkpoints this selection as pending and
                    // releases the scheduler slot until the next worker tick.
                    return Ok(None);
                }
                let positions =
                    stage_downloads(state, items, scanned_through_message_id, via_upload)?;
                let checkpoint = (new_selection || !positions.is_empty()).then(|| state.snapshot());
                (positions, checkpoint)
            };
            if let Some(checkpoint) = checkpoint {
                TgDownloadPersistence::save_state(&checkpoint).await?;
            }
            positions
        };
        if task.rules.publish_mode != "forward" {
            download_positions(&task, positions).await?;
        }
        publish_pending(&task).await?;
        Ok::<Option<i32>, Error>(scanned_through_message_id)
    }
    .await;
    if !idle {
        finish_cycle(task_id, result, seed_monitor_cursor).await;
    }
}

async fn finish_cycle(task_id: i64, result: Result<Option<i32>>, seeding: bool) {
    let Ok(_guard) = lock_task(task_id).await else {
        return;
    };
    let Ok(snapshot) = task_snapshot(task_id).await else {
        return;
    };
    let result = match (result, snapshot.pending_scan_through) {
        (Ok(cursor), Some(through)) if !snapshot.pause_requested => {
            let check = snapshot.clone();
            tokio::task::spawn_blocking(move || verify_batch_files(&check, through))
                .await
                .unwrap_or_else(|_| Err(Error::Message("本批下载文件校验中断，已保留进度".into())))
                .map(|()| cursor)
        }
        (result, _) => result,
    };
    let snapshot = end_snapshot(snapshot, result, seeding);
    let saved = TgDownloadPersistence::save_state(&snapshot).await;
    if let Err(error) = &saved {
        tracing::error!(task_id, "无法保存 TG 任务进度: {error}");
    }
    if let Some(state) = DOWNLOAD_TASKS.lock().await.get_mut(&task_id) {
        apply_completion(state, snapshot, saved);
    }
}
