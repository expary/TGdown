//! One template save publishes one effective revision. In-flight work keeps
//! its original snapshot until the whole frozen selection is committed.
use super::{checkpoint::CHECKPOINTS, commands, registry, runner, source};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDeliveryWindow, TgDownloadTask};
use crate::model::tg::args::atg_download_template::{TgDownloadTemplate, TgDownloadTemplateSave};
use crate::model::tg::args::atg_keyword_library::{TgKeywordLibrary, TgKeywordLibrarySave};
use crate::model::tg::download_persistence::DownloadSnapshot;
use crate::model::tg::model::mtg_download_template::TgDownloadTemplateModel;
use crate::model::tg::model::mtg_keyword_library::TgKeywordLibraryModel;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::RwLock;

pub(super) static BINDINGS: RwLock<()> = RwLock::const_new(());

pub(in crate::service::tg) async fn save_template(
    arg: TgDownloadTemplateSave,
) -> Result<TgDownloadTemplate> {
    // Keep the notification alive even if the HTTP client disconnects at commit.
    tokio::spawn(async move {
        let (editable, ids) = {
            let _guard = BINDINGS.write().await;
            let (editable, effective) = TgDownloadTemplateModel::save(arg).await?;
            let ids = registry::queue_template(Arc::new(effective)).await;
            (editable, ids)
        };
        notify(ids).await;
        Ok(editable)
    })
    .await
    .map_err(|e| Error::Message(format!("模板保存被中断: {e}")))?
}

pub(in crate::service::tg) async fn save_library(
    arg: TgKeywordLibrarySave,
) -> Result<TgKeywordLibrary> {
    tokio::spawn(async move {
        let (library, ids) = {
            let _guard = BINDINGS.write().await;
            let library = TgKeywordLibraryModel::save(arg).await?;
            let ids = queue_current(Some(library.id)).await;
            (library, ids)
        };
        notify(ids).await;
        Ok(library)
    })
    .await
    .map_err(|e| Error::Message(format!("词库保存被中断: {e}")))?
}

async fn notify(ids: Vec<i64>) {
    if ids.is_empty() {
        return;
    }
    runner::ensure_task_worker();
    // Read at most one archived history at once and never hold the
    // binding lock or the global registry across a task checkpoint.
    for id in ids {
        if refresh(id).await {
            runner::schedule_task(id);
        }
    }
}

/// Also covers templates saved before this release, and a shutdown between
/// committing the template and writing an individual subscriber's checkpoint.
pub(super) async fn restore() {
    queue_current(None).await;
}

async fn queue_current(library: Option<i64>) -> Vec<i64> {
    let links = registry::read_all(|tasks| {
        let mut links = BTreeMap::<i64, Vec<i64>>::new();
        for s in tasks.values() {
            let Some(id) = s.task.template_id else {
                continue;
            };
            let rules = s
                .pending_template
                .as_ref()
                .map_or(&s.task.rules, |t| &t.rules);
            if library.is_none() || library == rules.keyword_library_id {
                links.entry(id).or_default().push(s.task.task_id);
            }
        }
        links
    })
    .await;
    let mut queued = Vec::new();
    if links.is_empty() {
        return queued;
    }
    let tables = TgDownloadTemplateModel::ensure_bindings().await;
    for (template_id, subscribers) in links {
        let result = match &tables {
            Ok(db) => TgDownloadTemplateModel::current_on(db, template_id).await,
            Err(error) => Err(Error::Message(error.to_string())),
        };
        match result {
            Ok(Some(template)) => {
                let template = Arc::new(template);
                for id in subscribers {
                    if registry::update(id, |s| Ok(s.queue_template(&template)))
                        .await
                        .unwrap_or(false)
                    {
                        queued.push(id);
                    }
                }
            }
            Ok(None) => (), // Deleted templates leave their last applied rules intact.
            Err(error) => {
                tracing::error!(template_id, "无法读取关联模板: {error}");
                for id in subscribers {
                    let _ = registry::update(id, |s| {
                        s.pending_template = None;
                        s.template_error =
                            Some("关联模板不可用，已停止调度。请修复并保存模板".into());
                        Ok(())
                    })
                    .await;
                }
            }
        }
    }
    queued
}

pub(super) async fn refresh_ready() {
    let ids = registry::read_all(|tasks| {
        tasks
            .values()
            .filter(|s| s.pending_template.is_some() && !s.running && !s.batch_in_progress())
            .map(|s| s.task.task_id)
            .collect::<Vec<_>>()
    })
    .await;
    for id in ids {
        refresh(id).await;
    }
}

pub(super) async fn refresh(id: i64) -> bool {
    if !registry::read(id, |s| {
        s.pending_template.is_some() && !s.running && !s.batch_in_progress()
    })
    .await
    .unwrap_or(false)
    {
        return false;
    }
    match CHECKPOINTS.sync_template(id).await {
        Ok(ready) => ready,
        Err(error) => {
            tracing::warn!(id, "关联模板同步未完成: {error}");
            false
        }
    }
}

pub(super) fn matches(task: &TgDownloadTask, template: &TgDownloadTemplate) -> bool {
    // Legacy snapshots did not store a revision. Compare their effective rules
    // rather than waking every completed task on the first upgrade.
    if let Some(revision) = &task.template_revision {
        return revision == &template.revision;
    }
    task.limit == template.initial_limit
        && task.order == template.order
        && task.monitor == (template.rules.download_mode != "history")
        && task.template_name.as_ref() == Some(&template.name)
        && task.media_types == template.media_types
        && task.caption_keywords == template.caption_keywords
        && task.rules == template.rules
        && task.upload_mode == template.rules.upload_mode
}

fn remember_delivery(task: &mut TgDownloadTask, through: i32) {
    let window = TgDeliveryWindow::new(&task.rules, through);
    if let Some(last) = task.template_history.last_mut() {
        if last.through >= through {
            return;
        }
        if last.publish_mode == window.publish_mode
            && last.preview_enabled == window.preview_enabled
            && last.preview_target_chat_id == window.preview_target_chat_id
        {
            last.through = through;
            return;
        }
    }
    task.template_history.push(window);
}

/// Never replay the initial backfill. A history task promoted to monitoring
/// must consume the gap after its own cursor, including the monitor-only mode.
pub(super) fn apply(
    snapshot: &mut DownloadSnapshot,
    template: &TgDownloadTemplate,
) -> Result<bool> {
    let task = &mut snapshot.task;
    if task.template_id != Some(template.id)
        || snapshot.pending_scan_through.is_some()
        || snapshot.history_scan.is_some()
    {
        return Err(Error::bad_request("任务仍有未完成的批次或模板关联已改变"));
    }
    let was_complete = task.status == "completed";
    if snapshot.last_scanned_message_id.is_none() && was_complete {
        snapshot.last_scanned_message_id = Some(
            snapshot
                .records
                .iter()
                .map(|r| r.message_id)
                .max()
                .unwrap_or(0),
        );
    }
    if let Some(through) = snapshot.last_scanned_message_id {
        if !snapshot.records.is_empty() || through > 0 {
            remember_delivery(task, through);
        }
    }
    let new = &template.rules;
    let changed_route = new.upload_mode != task.upload_mode
        || new.publish_mode != task.rules.publish_mode
        || new.preview_enabled != task.rules.preview_enabled
        || new.preview_account_id != task.rules.preview_account_id
        || new.preview_target_chat_id != task.rules.preview_target_chat_id
        || new.preview_target_chat_type != task.rules.preview_target_chat_type;
    let changed_route = changed_route
        || new.vaultdash_enabled != task.rules.vaultdash_enabled
        || new.vaultdash_api_id != task.rules.vaultdash_api_id;
    if changed_route && super::daily::cursor(task).is_some() {
        return Err(Error::bad_request(
            "仍有排队消息，请保留原发布方式、发送身份和预览目标，或另建任务",
        ));
    }
    if (new.publish_mode != "none" || new.preview_enabled)
        && new.upload_mode == "bot"
        && task.bot_id.is_none()
    {
        return Err(Error::bad_request(
            "原任务未绑定机器人，请恢复模板的账号上传方式，或另建任务并选择机器人",
        ));
    }
    if new.publish_mode != "none"
        && (task.target_chat_id.is_none() || task.target_chat_type.is_none())
    {
        return Err(Error::bad_request(
            "原任务未选择发布目标，请恢复原发布方式，或另建任务并选择目标群",
        ));
    }
    if new.publish_mode != "none"
        && new.upload_mode == "account"
        && task.upload_account_id.is_none()
        && task.upload_mode == "bot"
    {
        return Err(Error::bad_request(
            "原任务未绑定发送账号，请恢复机器人上传方式，或另建任务并选择发送账号",
        ));
    }
    task.template_name = Some(template.name.clone());
    task.template_revision = Some(template.revision.clone());
    task.limit = template.initial_limit;
    task.order = template.order.clone();
    task.monitor = new.download_mode != "history";
    task.media_types = template.media_types.clone();
    task.caption_keywords = template.caption_keywords.clone();
    task.rules = new.clone();
    super::daily::regroup(task, &snapshot.records)?;
    task.upload_mode = new.upload_mode.clone();
    source::check_monitor_destinations(task)?;
    if !snapshot.pause_requested
        && !matches!(task.status.as_str(), "paused" | "error")
        && (snapshot.last_scanned_message_id.is_some() || super::daily::cursor(task).is_some())
    {
        task.status = if task.monitor {
            "monitoring"
        } else if super::daily::cursor(task).is_some() {
            "pending"
        } else {
            "completed"
        }
        .into();
    }
    Ok(changed_route)
}

pub(super) async fn prepare(
    snapshot: &mut DownloadSnapshot,
    template: &TgDownloadTemplate,
) -> Result<()> {
    if apply(snapshot, template)? {
        commands::validate_delivery(&snapshot.task).await?;
    }
    Ok(())
}
