//! Create tasks from a confirmed template and validate the selected delivery bindings.
use super::{
    checkpoint::CHECKPOINTS,
    runner::{ensure_task_worker, schedule_task},
    scanning::task_order,
    source::{check_monitor_destinations, peer_ref},
};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadTask, TgDownloadTaskCreate};
use crate::model::tg::model::mtg_account::TgAccountModel;
use crate::model::tg::model::mtg_bot_chat::TgBotChatModel;
use crate::model::tg::model::mtg_download_template::TgDownloadTemplateModel;
use validator::Validate;

fn sender(
    mode: &str,
    rules: &crate::model::tg::args::atg_download_template::TgTemplateRules,
    chosen: Option<i64>,
    source: i64,
) -> Option<i64> {
    if mode != "account" {
        return None;
    }
    if rules.publish_mode != "none" {
        return Some(chosen.unwrap_or(source));
    }
    rules
        .preview_enabled
        .then(|| rules.preview_account_id.or(chosen).unwrap_or(source))
}

pub(super) async fn validate_delivery(task: &TgDownloadTask) -> Result<()> {
    let upload_mode = task.upload_mode.as_str();
    let rules = &task.rules;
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
        if task
            .target_chat_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty()
            || task
                .target_chat_type
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
        {
            return Err(Error::bad_request("启用发布时必须选择发布目标群组或频道"));
        }
        let target_chat_type = task.target_chat_type.as_deref().unwrap_or_default();
        peer_ref(
            task.target_chat_id
                .as_deref()
                .unwrap_or_default()
                .parse::<i64>()
                .map_err(|_| Error::bad_request("发布目标群组编号无效"))?,
            target_chat_type,
        )?;
        if upload_mode == "bot" && task.bot_id.is_none() {
            return Err(Error::bad_request("Bot API 上传模式下必须选择上传机器人"));
        }
    }
    if rules.preview_enabled && upload_mode == "bot" && task.bot_id.is_none() {
        return Err(Error::bad_request("预览使用 Bot API 时必须选择上传机器人"));
    }
    if upload_mode == "bot" && (rules.publish_mode != "none" || rules.preview_enabled) {
        let bot_id = task
            .bot_id
            .ok_or_else(|| Error::bad_request("请选择机器人"))?;
        TgAccountModel::get_bot_token(bot_id).await?;
        for id in [
            (rules.publish_mode != "none")
                .then_some(task.target_chat_id.as_deref())
                .flatten(),
            rules
                .preview_enabled
                .then_some(rules.preview_target_chat_id.as_deref())
                .flatten(),
        ]
        .into_iter()
        .flatten()
        {
            let target = id
                .trim()
                .parse::<i64>()
                .map_err(|_| Error::bad_request("目标群组编号无效"))?;
            TgBotChatModel::ensure_target(crate::db::DB_WRITE().await, bot_id, target).await?;
        }
    }
    if rules.preview_enabled {
        if let Some(preview_account_id) = rules.preview_account_id {
            if upload_mode == "account" && rules.publish_mode != "none" {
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
    if upload_mode == "account" && (rules.publish_mode != "none" || rules.preview_enabled) {
        let account = sender(upload_mode, rules, task.upload_account_id, task.account_id);
        if let Some(account) = account {
            TgAccountModel::ensure_logged_in_personal(account).await?;
        }
    }
    check_monitor_destinations(task)
}

pub(super) async fn create(arg: TgDownloadTaskCreate) -> Result<TgDownloadTask> {
    arg.validate()
        .map_err(|e| Error::bad_request(format!("参数校验失败: {e}")))?;
    // A save may only publish its subscriber list after a concurrent create
    // has either registered its verified snapshot or failed.
    let _binding = if arg.template_id.is_some() {
        Some(super::template_sync::BINDINGS.read().await)
    } else {
        None
    };
    let template = match arg.template_id {
        Some(id) => {
            Some(TgDownloadTemplateModel::confirmed(id, arg.template_revision.as_deref()).await?)
        }
        None => None,
    };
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
    // Older clients sent a form default even when a template was selected.
    // Keep explicit limits for non-template API clients only.
    let initial_limit = template
        .as_ref()
        .map(|item| item.initial_limit)
        .or(arg.limit)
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
    if upload_mode == "account" && arg.bot_id.is_some() {
        tracing::debug!("忽略账号上传任务传入的 bot_id");
    }
    let upload_account_id = sender(upload_mode, &rules, arg.upload_account_id, arg.account_id);
    rules.upload_mode = upload_mode.to_string();
    let task = TgDownloadTask {
        task_id: crate::db::GID().await,
        account_id: arg.account_id,
        upload_account_id,
        peer_id: arg.peer_id,
        chat_type: arg.chat_type,
        limit: initial_limit,
        download_threads: arg.download_threads,
        order,
        monitor: template
            .as_ref()
            .map(|item| item.rules.download_mode != "history")
            .unwrap_or_else(|| arg.monitor),
        template_id: template.as_ref().map(|item| item.id),
        account_name: None,
        template_revision: template.as_ref().map(|item| item.revision.clone()),
        template_history: Vec::new(),
        daily: None,
        template_update: None,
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
    validate_delivery(&task).await?;
    ensure_task_worker();
    let task = match CHECKPOINTS.retry_create(&task).await? {
        Some(existing) => existing,
        None => {
            CHECKPOINTS.create(&task).await?;
            task
        }
    };
    schedule_task(task.task_id);
    Ok(task)
}

pub(super) async fn delete(task_id: i64) -> Result<()> {
    CHECKPOINTS.delete(task_id).await
}

pub(super) async fn pause(task_id: i64) -> Result<TgDownloadTask> {
    CHECKPOINTS.control(task_id, true).await
}

pub(super) async fn resume(task_id: i64) -> Result<TgDownloadTask> {
    let task = CHECKPOINTS.control(task_id, false).await?;
    schedule_task(task_id);
    Ok(task)
}

#[test]
fn preview_only_freezes_effective_sender_without_validating_unused_accounts() {
    let mut rules = crate::model::tg::args::atg_download_template::TgTemplateRules::default();
    assert_eq!(sender("account", &rules, Some(40), 10), None);
    rules.preview_enabled = true;
    assert_eq!(sender("account", &rules, None, 10), Some(10));
    assert_eq!(sender("account", &rules, Some(40), 10), Some(40));
    rules.preview_account_id = Some(30);
    assert_eq!(sender("account", &rules, Some(40), 10), Some(30));
    assert_eq!(sender("bot", &rules, Some(40), 10), None);
    rules.publish_mode = "album".into();
    assert_eq!(sender("account", &rules, Some(40), 10), Some(40));
}
