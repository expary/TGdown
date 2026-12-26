//! Projections for the download page, analysis page and paged workplace.
//! Keep transfer lookups and receipt counting out of the registry guard.
use super::{transfer, DownloadTaskState, DOWNLOAD_TASKS};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::*;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

const PAGE_SIZE: usize = 5;

#[derive(Default, Clone, Copy)]
pub(super) struct ReceiptCounts {
    confirmed: usize,
    excluded: usize,
    videos: usize,
    previews: usize,
}

impl ReceiptCounts {
    pub(super) fn read(records: &[TgDownloadRecord]) -> Self {
        let mut counts = Self::default();
        for record in records {
            let video = record.media_type == "video";
            if video {
                counts.videos += 1;
                counts.previews += usize::from(record.preview_published);
            }
            if !video && record.cover_published && !record.cover_image_confirmed {
                // A historical association with the album root is not a photo receipt.
                counts.excluded += 1;
            } else if record.published_message_ids.iter().any(|&id| id > 0) {
                counts.confirmed += 1;
            }
        }
        counts
    }
}

struct Receipts {
    records: Arc<Vec<TgDownloadRecord>>,
    counts: Arc<OnceLock<ReceiptCounts>>,
}

impl Receipts {
    fn capture(state: &DownloadTaskState) -> Self {
        Self {
            records: state.records.clone(),
            counts: state.record_version.counts.clone(),
        }
    }

    fn read(&self) -> ReceiptCounts {
        *self
            .counts
            .get_or_init(|| ReceiptCounts::read(&self.records))
    }
}

pub(super) fn listed_task(
    task: TgDownloadTask,
    counts: impl FnOnce() -> ReceiptCounts,
) -> ListedDownloadTask {
    let forwarded_count = (task.rules.publish_mode == "forward").then(|| counts().confirmed);
    ListedDownloadTask {
        task,
        forwarded_count,
    }
}

#[derive(Serialize)]
struct SummaryRow {
    task_id: String,
    account_id: String,
    peer_id: String,
    status: String,
    created_at: String,
    template_name: Option<String>,
    current_file_name: Option<String>,
    target_count: u32,
    downloaded_count: u32,
    deduplicated_count: u32,
    publish_mode: String,
    preview_enabled: bool,
    destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transfer_progress: Option<TgTransferProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    forwarded_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    published_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    publish_total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_total: Option<usize>,
}

impl SummaryRow {
    fn new(task: &TgDownloadTask) -> Self {
        let rules = &task.rules;
        Self {
            task_id: task.task_id.to_string(),
            account_id: task.account_id.to_string(),
            peer_id: task.peer_id.to_string(),
            status: task.status.clone(),
            created_at: task.created_at.clone(),
            template_name: task.template_name.clone(),
            current_file_name: (rules.publish_mode != "forward")
                .then(|| task.current_file_name.clone())
                .flatten(),
            target_count: task.target_count,
            downloaded_count: task.downloaded_count,
            deduplicated_count: task.deduplicated_count,
            publish_mode: rules.publish_mode.clone(),
            preview_enabled: rules.preview_enabled,
            destination: if rules.publish_mode != "none" {
                task.target_chat_id.clone()
            } else if rules.preview_enabled {
                rules.preview_target_chat_id.clone()
            } else {
                None
            },
            transfer_progress: None,
            forwarded_count: None,
            published_count: None,
            publish_total: None,
            preview_count: None,
            preview_total: None,
        }
    }

    fn finish(mut self, task_id: i64, receipts: Receipts) -> Self {
        if self.status == "running" {
            self.transfer_progress = transfer::progress(task_id);
        }
        if self.publish_mode != "none" || self.preview_enabled {
            let counts = receipts.read();
            if self.publish_mode == "forward" {
                self.forwarded_count = Some(counts.confirmed);
            } else if self.publish_mode != "none" {
                self.published_count = Some(counts.confirmed);
                self.publish_total =
                    Some((self.target_count as usize).saturating_sub(counts.excluded));
            }
            if self.preview_enabled {
                self.preview_count = Some(counts.previews);
                self.preview_total = Some(counts.videos);
            }
        }
        self
    }
}

#[derive(Serialize)]
pub(super) struct Summary {
    total: usize,
    counts: HashMap<String, usize>,
    page: usize,
    list: Vec<SummaryRow>,
}

struct Selection {
    total: usize,
    counts: HashMap<String, usize>,
    page: usize,
    rows: Vec<(i64, SummaryRow, Receipts)>,
}

fn newest_first(states: &mut [&DownloadTaskState]) {
    // Invalid legacy timestamps sort last. Numeric task ID is a stable tie breaker.
    states.sort_unstable_by_key(|s| std::cmp::Reverse((s.created_instant, s.task.task_id)));
}

impl Selection {
    fn capture(tasks: &HashMap<i64, DownloadTaskState>, query: TgTaskListQuery) -> Self {
        let total = tasks.len();
        let mut counts = HashMap::<&str, usize>::new();
        let mut selected = Vec::new();
        for state in tasks.values() {
            let status = state.task.status.as_str();
            *counts.entry(status).or_default() += 1;
            if query.view == TaskView::Workplace || status != "completed" {
                selected.push(state);
            }
        }
        let page = if query.view == TaskView::Workplace {
            query
                .page
                .unwrap_or(1)
                .clamp(1, total.div_ceil(PAGE_SIZE).max(1))
        } else {
            1
        };
        newest_first(&mut selected);
        let limit = if query.view == TaskView::Workplace {
            PAGE_SIZE
        } else {
            selected.len()
        };
        let rows = selected
            .into_iter()
            .skip((page - 1) * PAGE_SIZE)
            .take(limit)
            .map(|s| {
                (
                    s.task.task_id,
                    SummaryRow::new(&s.task),
                    Receipts::capture(s),
                )
            })
            .collect();
        Self {
            total,
            counts: counts
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
            page,
            rows,
        }
    }

    fn finish(self) -> Summary {
        Summary {
            total: self.total,
            counts: self.counts,
            page: self.page,
            list: self
                .rows
                .into_iter()
                .map(|(id, row, receipts)| row.finish(id, receipts))
                .collect(),
        }
    }
}

pub(super) async fn detail(task_id: i64) -> Result<TgDownloadTaskDetail> {
    let (mut task, records) = DOWNLOAD_TASKS
        .lock()
        .await
        .get(&task_id)
        .map(|state| (state.task_view(), state.records.clone()))
        .ok_or_else(|| Error::not_found("下载任务不存在"))?;
    task.transfer_progress = transfer::progress(task_id);
    Ok(TgDownloadTaskDetail { task, records })
}

pub(super) async fn summary(query: TgTaskListQuery) -> Summary {
    let selection = Selection::capture(&*DOWNLOAD_TASKS.lock().await, query);
    selection.finish()
}

pub(super) async fn list_tasks() -> TgDownloadTaskList {
    let snapshots = {
        let tasks = DOWNLOAD_TASKS.lock().await;
        let mut states = tasks.values().collect::<Vec<_>>();
        newest_first(&mut states);
        states
            .into_iter()
            .map(|s| (s.task_view(), Receipts::capture(s)))
            .collect::<Vec<_>>()
    };
    let list = snapshots
        .into_iter()
        .map(|(mut task, receipts)| {
            if task.status == "running" {
                task.transfer_progress = transfer::progress(task.task_id);
            }
            listed_task(task, || receipts.read())
        })
        .collect();
    TgDownloadTaskList { list }
}
#[cfg(test)]
mod tests {
    use super::super::{task_list, tests::running_state};
    use super::*;
    use crate::service::prelude::{IntoResponse, VQuery};
    use crate::service::tg::test_fixtures::download_record;
    fn sample(id: i64, time: &str, status: &str) -> DownloadTaskState {
        let mut s = running_state();
        s.task.task_id = id;
        s.task.status = status.into();
        s.task.created_at = time.into();
        s.created_instant = chrono::DateTime::parse_from_rfc3339(time).ok();
        s
    }
    #[test]
    fn chronological_order_precedes_workplace_page_boundaries() {
        let rows = [
            "2026-01-10T10:00:00+08:00",
            "2026-01-10T04:00:00Z",
            "legacy",
            "2026-01-10T05:00:00Z",
            "2026-01-10T06:00:00Z",
            "2026-01-10T06:00:00Z",
            "2026-01-10T07:00:00Z",
        ];
        let tasks = rows
            .into_iter()
            .enumerate()
            .map(|(n, time)| {
                let id = n as i64 + 1;
                (
                    id,
                    sample(id, time, if id == 2 { "running" } else { "completed" }),
                )
            })
            .collect();
        let query = |view, page| {
            Selection::capture(
                &tasks,
                TgTaskListQuery {
                    view,
                    page: Some(page),
                },
            )
            .finish()
        };
        let first = query(TaskView::Workplace, 1);
        let ids = |page: &Summary| {
            page.list
                .iter()
                .map(|r| r.task_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&first), ["7", "6", "5", "4", "2"]);
        assert_eq!(first.total, 7);
        let last = query(TaskView::Workplace, usize::MAX);
        assert_eq!(last.page, 2);
        assert_eq!(ids(&last), ["1", "3"]);
        let active = query(TaskView::Analysis, 1);
        assert_eq!(active.counts["completed"], 6);
        assert_eq!(ids(&active), ["2"]);
        assert!(serde_json::to_value(active).unwrap()["list"][0]
            .get("rules")
            .is_none());
    }
    #[test]
    fn confirmation_counts_are_versioned_and_independent_of_download_counts() {
        let mut state = sample(1, "now", "error");
        state.task.target_count = 3;
        state.task.downloaded_count = 3;
        state.task.rules.publish_mode = "single".into();
        state.task.rules.preview_enabled = true;
        state.records = Arc::new(vec![
            download_record(1, None, "video", vec![91, 92]),
            download_record(2, None, "video", vec![]),
            download_record(3, None, "image", vec![]),
        ]);
        let row = |s: &DownloadTaskState| SummaryRow::new(&s.task).finish(1, Receipts::capture(s));
        let first = row(&state);
        assert_eq!(
            (first.published_count, first.publish_total),
            (Some(1), Some(3))
        );
        assert_eq!(
            (first.preview_count, first.preview_total),
            (Some(0), Some(2))
        );
        let old = Receipts::capture(&state);
        let records = state.record_version.edit(&mut state.records);
        records[1].preview_published = true;
        records[1].published_message_ids.push(93);
        let second = row(&state);
        assert_eq!(old.read().confirmed, 1);
        assert_eq!(
            (second.published_count, second.preview_count),
            (Some(2), Some(1))
        );
        state.task.rules.publish_mode = "forward".into();
        state.task.rules.preview_enabled = false;
        assert_eq!(row(&state).forwarded_count, Some(2));
        state.record_version.edit(&mut state.records)[2]
            .published_message_ids
            .push(94);
        assert_eq!(row(&state).forwarded_count, Some(3));
        let restored = super::super::restore_snapshot(state.snapshot());
        assert_eq!(row(&restored).forwarded_count, Some(3));
    }
    #[tokio::test]
    #[ignore = "run alone: local 300-task response size and handler timing comparison"]
    async fn profile_dashboard_queries() {
        let mut tasks = DOWNLOAD_TASKS.lock().await;
        assert!(tasks.is_empty());
        for id in 1..=300 {
            tasks.insert(id, sample(id, "2026-01-01T00:00:00Z", "completed"));
        }
        drop(tasks);
        for view in [TaskView::Full, TaskView::Analysis, TaskView::Workplace] {
            let mut micros = Vec::new();
            let mut bytes = 0;
            for _ in 0..7 {
                let now = std::time::Instant::now();
                let response = task_list(VQuery(TgTaskListQuery {
                    view,
                    page: Some(1),
                }))
                .await
                .into_response();
                let body = axum::body::to_bytes(response.into_body(), 1_000_000)
                    .await
                    .unwrap();
                micros.push(now.elapsed().as_micros());
                bytes = body.len();
                let data = serde_json::from_slice::<serde_json::Value>(&body).unwrap();
                let rows = data["data"]["list"].as_array().unwrap();
                match view {
                    TaskView::Full => assert_eq!(rows.len(), 300),
                    TaskView::Analysis => assert!(rows.is_empty()),
                    TaskView::Workplace => assert_eq!(rows.len(), 5),
                }
            }
            micros.sort_unstable();
            println!("{view:?} bytes={bytes} median_us={}", micros[3]);
        }
        DOWNLOAD_TASKS.lock().await.clear();
    }
}
