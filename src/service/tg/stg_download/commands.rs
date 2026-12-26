//! Resolve and freeze the task settings at creation. Resuming keeps those settings.
use super::{
    registry::{lock_task, DownloadTaskState, DOWNLOAD_TASKS},
    runner::{ensure_task_worker, schedule_task},
    scanning::task_order,
    source::peer_ref,
    state::{check_monitor_destinations, pause_transition},
};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadTask, TgDownloadTaskCreate};
use crate::model::tg::download_persistence::{DownloadSnapshot, TgDownloadPersistence};
use crate::model::tg::model::mtg_account::TgAccountModel;
use crate::model::tg::model::mtg_download_template::TgDownloadTemplateModel;
use crate::model::tg::model::mtg_keyword_library::TgKeywordLibraryModel;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use validator::Validate;

pub(super) async fn create(arg: TgDownloadTaskCreate) -> Result<TgDownloadTask> {
    arg.validate()
        .map_err(|e| Error::bad_request(format!("参数校验失败: {e}")))?;
    let template = match arg.template_id {
        Some(id) => Some(
            TgDownloadTemplateModel::get(id)
                .await?
                .ok_or_else(|| Error::not_found("任务模板不存在"))?,
        ),
        None => None,
    };
    if let Some(template) = &template {
        template
            .rules
            .validate_rules()
            .map_err(Error::bad_request)?;
    }
    TgAccountModel::get_login_config(arg.account_id).await?;
    let media_types = template
        .as_ref()
        .map(|item| item.media_types.clone())
        .unwrap_or_default();
    let caption_keywords = template
        .as_ref()
        .map(|item| item.caption_keywords.clone())
        .unwrap_or_default();
    let mut rules = template
        .as_ref()
        .map(|item| item.rules.clone())
        .unwrap_or_default();
    if let Some(library_id) = template
        .as_ref()
        .and_then(|item| item.rules.keyword_library_id)
    {
        let library_keywords = TgKeywordLibraryModel::get_keywords(library_id).await?;
        for keyword in library_keywords {
            if !rules.exclude_keywords.iter().any(|item| item == &keyword) {
                rules.exclude_keywords.push(keyword);
            }
        }
    }
    let initial_limit = arg
        .limit
        .or_else(|| template.as_ref().map(|item| item.initial_limit))
        .unwrap_or(50);
    let order = task_order(
        arg.order.as_deref(),
        arg.reverse,
        template.as_ref().map(|item| item.order.as_str()),
    )?;
    peer_ref(arg.peer_id, &arg.chat_type)?;
    let upload_mode = template
        .as_ref()
        .map(|item| item.rules.upload_mode.as_str())
        .or(arg.upload_mode.as_deref())
        .unwrap_or("account");
    if !matches!(upload_mode, "account" | "bot") {
        return Err(Error::bad_request(
            "上传方式无效，请选择已登录账号或 Bot API",
        ));
    }
    if rules.publish_mode == "forward" && upload_mode != "account" {
        return Err(Error::bad_request(
            "原样转发必须使用已登录 TG 账号，Bot API 不支持保留原消息转发",
        ));
    }
    if rules.publish_mode != "none" {
        if arg
            .target_chat_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty()
            || arg
                .target_chat_type
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
        {
            return Err(Error::bad_request("启用发布时必须选择发布目标群组或频道"));
        }
        let target_chat_type = arg.target_chat_type.as_deref().unwrap_or_default();
        peer_ref(
            arg.target_chat_id
                .as_deref()
                .unwrap_or_default()
                .parse::<i64>()
                .map_err(|_| Error::bad_request("发布目标群组编号无效"))?,
            target_chat_type,
        )?;
        if upload_mode == "bot" && arg.bot_id.is_none() {
            return Err(Error::bad_request("Bot API 上传模式下必须选择上传机器人"));
        }
    }
    if rules.preview_enabled && upload_mode == "bot" && arg.bot_id.is_none() {
        return Err(Error::bad_request("预览使用 Bot API 时必须选择上传机器人"));
    }
    if upload_mode == "bot" && (rules.publish_mode != "none" || rules.preview_enabled) {
        TgAccountModel::get_bot_token(
            arg.bot_id
                .ok_or_else(|| Error::bad_request("请选择机器人"))?,
        )
        .await?;
    }
    if rules.preview_enabled {
        if let Some(preview_account_id) = rules.preview_account_id {
            if upload_mode == "account" {
                TgAccountModel::ensure_logged_in_personal(preview_account_id).await?;
            }
        }
        let preview_id = rules
            .preview_target_chat_id
            .as_deref()
            .unwrap_or_default()
            .trim();
        let preview_type = rules
            .preview_target_chat_type
            .as_deref()
            .unwrap_or_default();
        if preview_id.is_empty() || !matches!(preview_type, "group" | "supergroup" | "channel") {
            return Err(Error::bad_request(
                "启用预览发布时必须选择有效的预览目标群组或频道",
            ));
        }
        peer_ref(
            preview_id
                .parse::<i64>()
                .map_err(|_| Error::bad_request("预览目标群组编号无效"))?,
            preview_type,
        )?;
    }
    if upload_mode == "account" && arg.bot_id.is_some() {
        tracing::debug!("忽略账号上传任务传入的 bot_id");
    }
    let upload_account_id =
        if (rules.publish_mode != "none" || rules.preview_enabled) && upload_mode == "account" {
            Some(arg.upload_account_id.unwrap_or(arg.account_id))
        } else {
            None
        };
    if let Some(upload_account_id) = upload_account_id {
        TgAccountModel::ensure_logged_in_personal(upload_account_id).await?;
    }
    rules.upload_mode = upload_mode.to_string();
    let task = TgDownloadTask {
        task_id: crate::db::GID().await,
        account_id: arg.account_id,
        upload_account_id,
        peer_id: arg.peer_id,
        chat_type: arg.chat_type,
        limit: initial_limit,
        order,
        monitor: template
            .as_ref()
            .map(|item| item.rules.download_mode != "history")
            .unwrap_or_else(|| arg.monitor),
        template_id: template.as_ref().map(|item| item.id),
        template_name: template.as_ref().map(|item| item.name.clone()),
        rules,
        bot_id: if upload_mode == "bot" {
            arg.bot_id
        } else {
            None
        },
        target_chat_id: arg.target_chat_id,
        target_chat_type: arg.target_chat_type,
        upload_mode: upload_mode.to_string(),
        media_types,
        caption_keywords,
        target_count: 0,
        downloaded_count: 0,
        deduplicated_count: 0,
        status: "pending".into(),
        error: None,
        current_message_id: None,
        current_file_name: None,
        transfer_progress: None,
        record_version: None,
        created_at: chrono::Local::now().to_rfc3339(),
    };
    check_monitor_destinations(&task)?;
    let task_id = task.task_id;
    TgDownloadPersistence::save_state(&DownloadSnapshot {
        task: task.clone(),
        records: Arc::default(),
        last_scanned_message_id: None,
        pending_scan_through: None,
        history_scan: None,
        pause_requested: false,
    })
    .await?;
    DOWNLOAD_TASKS.lock().await.insert(
        task_id,
        DownloadTaskState {
            resources: Arc::default(),
            write_lock: Arc::default(),
            download_cancel: Default::default(),
            task: task.clone(),
            created_instant: chrono::DateTime::parse_from_rfc3339(&task.created_at).ok(),
            record_version: Default::default(),
            active_downloads: Default::default(),
            record_positions: HashMap::new(),
            records: Arc::default(),
            next_record_id: 1,
            running: false,
            pause_requested: false,
            last_scanned_message_id: None,
            pending_scan_through: None,
            history_scan: None,
        },
    );
    ensure_task_worker();
    schedule_task(task_id);
    Ok(task)
}

pub(super) async fn delete(task_id: i64) -> Result<()> {
    let _guard = lock_task(task_id).await?;
    {
        let tasks = DOWNLOAD_TASKS.lock().await;
        let state = tasks
            .get(&task_id)
            .ok_or_else(|| Error::not_found("下载任务不存在"))?;
        if state.running {
            return Err(Error::bad_request(
                "任务正在运行，请先暂停并等待任务停止后再删除",
            ));
        }
    }
    // Admission takes this same lock, so the worker cannot start while the
    // delete is pending. A failed delete leaves the in-memory task intact.
    TgDownloadPersistence::delete_state(task_id).await?;
    DOWNLOAD_TASKS.lock().await.remove(&task_id);
    Ok(())
}

pub(super) async fn change_pause(task_id: i64, pause: bool) -> Result<TgDownloadTask> {
    let _guard = lock_task(task_id).await?;
    let snapshot = {
        let tasks = DOWNLOAD_TASKS.lock().await;
        let state = tasks
            .get(&task_id)
            .ok_or_else(|| Error::not_found("下载任务不存在"))?;
        pause_transition(state, pause)?
    };
    // A failed resume must never expose pending to the periodic worker. Only
    // merge the control fields, since an in-flight download may have finished.
    TgDownloadPersistence::save_state(&snapshot).await?;
    let mut tasks = DOWNLOAD_TASKS.lock().await;
    let state = tasks
        .get_mut(&task_id)
        .ok_or_else(|| Error::not_found("下载任务不存在"))?;
    state.pause_requested = pause;
    if pause {
        state.download_cancel.cancel();
    } else {
        state.download_cancel = CancellationToken::new();
    }
    state.task.status = snapshot.task.status;
    state.task.error = None;
    Ok(state.task.clone())
}

pub(super) async fn resume(task_id: i64) -> Result<TgDownloadTask> {
    let task = change_pause(task_id, false).await?;
    schedule_task(task_id);
    Ok(task)
}
