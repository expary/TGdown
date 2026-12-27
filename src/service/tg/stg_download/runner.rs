//! Admit one worker per task. Run a single scan, transfer and delivery cycle.

use super::{
    checkpoint::CHECKPOINTS,
    delivery::{publish_pending, verify_batch_files},
    fetch::download_positions,
    forward,
    registry::{self, lock_task},
    scanning::{monitor_batch_size, scan_batch, ScanPage},
    state::{self, Cycle},
};
use crate::common::error::Result;
use crate::model::tg::args::atg_download::TgMediaScan;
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
            schedule_ready().await;
        }
    });
}

pub(super) async fn ready_ids() -> Vec<i64> {
    registry::read_all(|tasks| {
        tasks
            .values()
            .filter(|s| state::can_start(s))
            .map(|s| s.task.task_id)
            .collect()
    })
    .await
}

pub(super) async fn schedule_ready() {
    CHECKPOINTS.reconcile_pending().await;
    super::template_sync::refresh_ready().await;
    for id in ready_ids().await {
        schedule_task(id);
    }
}

pub(super) async fn run_task_once(task_id: i64, reservation: Reservation) {
    let cycle = {
        let Ok(writer) = lock_task(task_id).await else {
            return;
        };
        // Transfer the reservation to the running flag under the same guard.
        let Ok(Some(cycle)) = writer
            .update(|s| {
                drop(reservation);
                Ok(state::admit(s))
            })
            .await
        else {
            return;
        };
        cycle
    };
    run_admitted(task_id, cycle).await;
    if super::template_sync::refresh(task_id).await {
        schedule_task(task_id);
    }
}

async fn run_admitted(task_id: i64, cycle: Cycle) {
    let seeding = cycle.seed_monitor_cursor;
    let result = match run_cycle(cycle).await {
        Ok(Outcome::Idle) => return,
        Ok(Outcome::Finish(cursor)) => Ok(cursor),
        Err(error) => Err(error),
    };
    if let Err(error) = CHECKPOINTS
        .finish(task_id, result, seeding, verify_batch_files)
        .await
    {
        tracing::error!(task_id, "无法保存 TG 任务进度: {error}");
    }
}

enum Outcome {
    Idle,
    Finish(Option<i32>),
}

async fn run_cycle(cycle: Cycle) -> Result<Outcome> {
    let Cycle {
        cancel,
        task,
        pending_scan_through,
        history_scan,
        after_message_id,
        seed_monitor_cursor,
        was_monitoring,
    } = cycle;
    let task_id = task.task_id;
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
        scan_batch(scan, after_message_id, Some((&task, &cancel)), history_scan).await?
    };
    if seed_monitor_cursor {
        return Ok(Outcome::Finish(scanned_through_message_id));
    }
    if was_monitoring && items.is_empty() && scanned_through_message_id.is_none() {
        // Recheck pause under the task lock after the network request.
        let writer = lock_task(task_id).await?;
        if writer.update(|s| Ok(state::finish_idle_monitor(s))).await? {
            return Ok(Outcome::Idle);
        }
    }
    // Resolve permissions before taking a writer. A resumed batch retains its route.
    let via_upload = forward::plan(&task, &items).await?;
    let Some(positions) = CHECKPOINTS
        .freeze(
            task_id,
            items,
            scanned_through_message_id,
            via_upload,
            before,
        )
        .await?
    else {
        return Ok(Outcome::Finish(None));
    };
    if task.rules.publish_mode != "forward" {
        download_positions(&task, positions).await?;
    }
    publish_pending(&task).await?;
    Ok(Outcome::Finish(scanned_through_message_id))
}
