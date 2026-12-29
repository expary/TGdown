//! Admit one worker per task. Run a single scan, transfer and delivery cycle.

use super::{
    checkpoint::CHECKPOINTS,
    delivery::{publish_pending, verify_batch_files},
    fetch::download_positions,
    forward,
    registry::{self, lock_task},
    scanning::{monitor_batch_size, scan_batch, ScanPage},
    state::{self, Cycle, NextTurn},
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
    schedule_on(&TASK_SCHEDULER, task_id);
}

fn schedule_on(scheduler: &Arc<DownloadScheduler>, task_id: i64) {
    scheduler.schedule(task_id, |id, reservation| {
        transfer::in_task(id, run_task_once(id, reservation))
    });
}

pub(super) fn ensure_task_worker() {
    if TASK_WORKER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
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
    let scheduler = reservation.scheduler();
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
    let rotate = run_admitted(task_id, cycle, &scheduler).await;
    if rotate || super::template_sync::refresh(task_id).await {
        schedule_on(&scheduler, task_id);
    }
}

async fn run_admitted(task_id: i64, cycle: Cycle, scheduler: &DownloadScheduler) -> bool {
    let seeding = cycle.seed_monitor_cursor;
    let result = match run_cycle(cycle, scheduler).await {
        Ok(Outcome::Idle) => return false,
        Ok(Outcome::Rotate) => return true,
        Ok(Outcome::Finish(cursor)) => Ok(cursor),
        Err(error) => Err(error),
    };
    if let Err(error) = CHECKPOINTS
        .finish(task_id, result, seeding, verify_batch_files)
        .await
    {
        tracing::error!(task_id, "无法保存 TG 任务进度: {error}");
    }
    false
}

enum Outcome {
    Idle,
    Rotate,
    Finish(Option<i32>),
}

async fn run_cycle(cycle: Cycle, scheduler: &DownloadScheduler) -> Result<Outcome> {
    let Cycle {
        next_turn,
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
        // No send or file commit is in flight during this read-only phase.
        // A paused scan must not retain a worker while a remote read stalls.
        let Some(page) = cancel
            .run_until_cancelled(scan_batch(
                scan,
                after_message_id,
                Some((&task, &cancel)),
                history_scan,
            ))
            .await
        else {
            return Ok(Outcome::Finish(None));
        };
        page?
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
    // On rotation the selection, daily admission and route have already been
    // saved. A normal restart or resume always goes through freeze again.
    let (positions, first_group) = match next_turn {
        Some(NextTurn::Files(from)) => (
            registry::read(task_id, |s| super::records::pending_positions(s, from)).await?,
            0,
        ),
        Some(NextTurn::Groups(from)) => (Vec::new(), from),
        None => {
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
            (positions, 0)
        }
    };
    // A frozen selection can resume from its existing positions, without a
    // rescan or a second daily reservation. Never rotate legacy unbound work.
    let workers = &crate::config::APPCOFIG.workers;
    let frozen = (workers.tg_files_per_turn.is_some() || workers.tg_mib_per_turn.is_some())
        && registry::read(task_id, |s| s.pending_scan_through.is_some()).await?;
    let limit = workers
        .tg_files_per_turn
        .filter(|_| frozen)
        .map_or(usize::MAX, |n| usize::from(n.get()));
    let byte_limit = workers
        .tg_mib_per_turn
        .filter(|_| frozen)
        .map(|n| u64::from(n.get()) << 20);
    let rotate = |count: usize, bytes: u64| {
        (count >= limit || byte_limit.is_some_and(|cap| bytes >= cap)) && scheduler.contended()
    };
    let (mut completed, mut bytes) = (0, 0u64);
    if task.rules.publish_mode != "forward" {
        let mut remaining = positions.as_slice();
        while let Some(&first) = remaining.first() {
            if rotate(completed, bytes) {
                return rotate_frozen(task_id, NextTurn::Files(first)).await;
            }
            if cancel.is_cancelled() {
                return Ok(Outcome::Finish(None));
            }
            let window = &remaining[..limit.min(remaining.len())];
            let (count, size) = match byte_limit {
                Some(cap) => {
                    registry::read(task_id, |s| {
                        file_window(window.iter().map(|&i| s.records[i].size), cap)
                    })
                    .await?
                }
                None => (window.len(), 0),
            };
            download_positions(&task, &window[..count]).await?;
            completed += count;
            bytes = bytes.saturating_add(size);
            remaining = &remaining[count..];
        }
    }
    if let Some(from) = publish_pending(&task, first_group, |groups, group_bytes| {
        rotate(completed + groups, bytes.saturating_add(group_bytes))
    })
    .await?
    {
        return rotate_frozen(task_id, NextTurn::Groups(from)).await;
    }
    Ok(Outcome::Finish(scanned_through_message_id))
}

// Recheck under the writer: an accepted pause or uncertain control takes
// precedence over requeueing and must follow normal durable completion.
async fn rotate_frozen(task_id: i64, next: NextTurn) -> Result<Outcome> {
    let writer = lock_task(task_id).await?;
    writer
        .update(|s| {
            Ok(if state::yield_frozen(s, next) {
                Outcome::Rotate
            } else {
                Outcome::Finish(None)
            })
        })
        .await
}

// Always admit a complete first file. Treat an unknown size as one full turn
// so it cannot hold the queue behind several more potentially large files.
fn file_window(sizes: impl Iterator<Item = Option<u64>>, cap: u64) -> (usize, u64) {
    let (mut count, mut bytes) = (0, 0u64);
    for size in sizes {
        count += 1;
        bytes = bytes.saturating_add(size.unwrap_or(cap));
        if bytes >= cap {
            break;
        }
    }
    (count, bytes)
}

#[cfg(test)]
mod tests {
    use super::file_window;

    #[test]
    fn rotate_at_a_whole_file_on_byte_limit_or_unknown_size() {
        let window = |sizes: &[Option<u64>]| file_window(sizes.iter().copied(), 128);
        assert_eq!(window(&[Some(512), Some(5)]), (1, 512));
        assert_eq!(window(&[Some(60), Some(68), Some(4)]), (2, 128));
        assert_eq!(window(&[Some(1), None, Some(3)]), (2, 129));
        assert_eq!(window(&[Some(0), Some(4)]), (2, 4));
        assert_eq!(window(&[Some(4), Some(u64::MAX)]), (2, u64::MAX));
    }
}
