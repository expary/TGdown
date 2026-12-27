//! Projections for the download page, analysis page and paged workplace.
//! Keep transfer lookups and receipt counting out of the registry guard.
use super::archive;
use super::registry::{self, DownloadTaskState, ReceiptCounts};
use super::resources;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::*;
use crate::model::tg::download_persistence::TgDownloadPersistence;
use crate::model::tg::record_history::RecordHistory;
use crate::service::tg::transfer;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

mod detail_page;
mod download_page;
pub(super) use detail_page::detail_page;
pub(super) use download_page::download_page;

const PAGE_SIZE: usize = 5;

// Load names only after the registry guard is released. Account metadata is
// optional: a failed lookup must not turn a successful command into a retry.
async fn account_names(ids: Vec<i64>) -> HashMap<i64, String> {
    crate::model::tg::model::mtg_account::TgAccountModel::task_names(ids)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!("账号显示名读取失败: {error}");
            HashMap::new()
        })
}

pub(super) async fn with_name(result: Result<TgDownloadTask>) -> Result<TgDownloadTask> {
    let mut task = result?;
    task.account_name = account_names(vec![task.account_id])
        .await
        .remove(&task.account_id);
    Ok(task)
}

pub(super) async fn resource_overview(
    arg: resources::ResourceQuery,
) -> Result<resources::GroupOverview> {
    let (task, cache) = registry::read(arg.task_id, |s| (s.task.clone(), s.resources.clone()))
        .await
        .map_err(|_| Error::not_found("任务不存在"))?;
    Ok(resources::overview(&task, &cache, arg.refresh).await)
}

struct Receipts {
    current: TgDeliveryWindow,
    history: Vec<TgDeliveryWindow>,
    records: Arc<RecordHistory>,
    counts: Arc<OnceLock<ReceiptCounts>>,
}

impl Receipts {
    fn capture(state: &DownloadTaskState) -> Self {
        Self {
            records: state.records.clone(),
            current: TgDeliveryWindow::new(&state.task.rules, i32::MAX),
            history: state.task.template_history.clone(),
            counts: state.record_version.counts.clone(),
        }
    }

    fn read(&self) -> ReceiptCounts {
        *self
            .counts
            .get_or_init(|| ReceiptCounts::by_window(&self.records, &self.current, &self.history))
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
    #[serde(with = "crate::common::ser::i64_to_string")]
    account_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_name: Option<String>,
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
            account_id: task.account_id,
            account_name: None,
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
            let status = state.summary_status();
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
                    SummaryRow {
                        status: s.summary_status().to_owned(),
                        ..SummaryRow::new(&s.task)
                    },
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
    let (mut task, records, archived) =
        registry::read(task_id, |s| (s.task_view(), s.records.clone(), s.archived)).await?;
    let records = if let Some(expected) = archived {
        // Serialize reads of a cold task with deletion, without blocking the
        // registry or a hot task's downloads. Reject replacement after ID reuse.
        let _writer = registry::lock_task(task_id).await?;
        let current = registry::read(task_id, |s| {
            (s.record_version.token.to_string(), s.archived)
        })
        .await?;
        if task.record_version.as_ref() != Some(&current.0) || current.1 != Some(expected) {
            return Err(Error::not_found("下载任务已变更，请刷新列表"));
        }
        archive::verify(TgDownloadPersistence::load_one(task_id).await?, expected)
            .await?
            .records
    } else {
        records
    };
    task.transfer_progress = (task.status == "running")
        .then(|| transfer::progress(task_id))
        .flatten();
    Ok(TgDownloadTaskDetail {
        task: with_name(Ok(task)).await?,
        records,
    })
}

pub(super) async fn summary(query: TgTaskListQuery) -> Summary {
    let selection = registry::read_all(|tasks| Selection::capture(tasks, query)).await;
    let mut summary = selection.finish();
    let names = account_names(summary.list.iter().map(|r| r.account_id).collect()).await;
    for row in &mut summary.list {
        row.account_name = names.get(&row.account_id).cloned();
    }
    summary
}

pub(super) async fn list_tasks() -> TgDownloadTaskList {
    let snapshots = registry::read_all(|tasks| {
        let mut states = tasks.values().collect::<Vec<_>>();
        newest_first(&mut states);
        states
            .into_iter()
            .map(|s| (s.task_view(), Receipts::capture(s)))
            .collect::<Vec<_>>()
    })
    .await;
    let names = account_names(snapshots.iter().map(|(t, _)| t.account_id).collect()).await;
    let list = snapshots
        .into_iter()
        .map(|(mut task, receipts)| {
            task.account_name = names.get(&task.account_id).cloned();
            if task.status == "running" {
                task.transfer_progress = transfer::progress(task.task_id);
            }
            listed_task(task, || receipts.read())
        })
        .collect();
    TgDownloadTaskList { list }
}
#[cfg(test)]
mod tests;
