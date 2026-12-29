//! Import only confirmed primary-chat messages. Persist the exact manifest before
//! submitting it; an interrupted HTTP request must reuse its original requestId.
use super::{
    captions, needs_preview, needs_primary, needs_vaultdash_import, pipeline_error, receipts,
    Journal,
};
use crate::common::error::Result;
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask, TgVaultDashImport};
use crate::model::tg::args::atg_vaultdash_api::{TgVaultDashApi, TgVaultDashApiProfile};
use crate::model::tg::model::mtg_vaultdash_api::TgVaultDashApiModel;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};

#[cfg(test)]
mod tests;

fn bounded_text(value: &str, units: usize) -> String {
    let mut used = 0;
    value
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= units
        })
        .collect()
}

fn manifest(
    task: &TgDownloadTask,
    batch: &[TgDownloadRecord],
    profile: &TgVaultDashApiProfile,
) -> Result<TgVaultDashImport> {
    let api = &profile.config;
    let mut messages = BTreeMap::<i32, Option<String>>::new();
    for record in batch {
        if !receipts::associated(record, task.rules.publish_mode == "cover_reply") {
            for &id in &record.published_message_ids {
                messages.insert(id, record.published_album_id.clone());
            }
        }
        // A text-only reply root is represented by caption, never imported as media.
        if record.cover_frames_sent > 0 {
            for &id in &record.cover_message_ids {
                messages.insert(id, record.cover_media_groups.get(&id).cloned());
            }
        }
    }
    if messages.is_empty() || messages.len() > 1000 || messages.keys().any(|id| *id <= 0) {
        return Err(pipeline_error("入库 API 需要 1 至 1000 条已确认的媒体消息"));
    }
    let identity = serde_json::to_vec(&(
        task.task_id,
        &task.target_chat_id,
        messages.keys().collect::<Vec<_>>(),
    ))?;
    let request_id = format!(
        "tgdown-{}-{}",
        task.task_id,
        &hex::encode(Sha256::digest(identity))[..32]
    );
    let caption = batch
        .iter()
        .map(|record| captions::render_caption(task, record, batch).text)
        .find(|caption| !caption.trim().is_empty())
        .unwrap_or_default();
    let title = caption
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_else(|| {
            batch
                .first()
                .map_or("TGdown 媒体", |r| r.file_name.as_str())
        })
        .trim()
        .chars()
        .take(128)
        .collect::<String>();
    let messages = messages
        .into_iter()
        .map(|(id, group)| {
            let mut item = json!({"messageId": id});
            if let Some(group) = group.filter(|g| !g.is_empty()) {
                item["mediaGroupId"] = group.into();
            }
            item
        })
        .collect::<Vec<_>>();
    let mut body = json!({
        "warehouseId": api.warehouse_id, "requestId": request_id,
        "title": if title.is_empty() { "TGdown 媒体" } else { &title },
        "autoShare": api.auto_share, "autoPublish": api.auto_publish,
        "mainPhotoCount": api.main_photo_count,
        "caption": bounded_text(&caption, 1024), "messages": messages
    });
    if !api.categories.is_empty() {
        body["categories"] = json!(api.categories);
    }
    if !api.target_ids.is_empty() {
        let targets = api
            .target_ids
            .iter()
            .map(|id| id.parse::<u64>())
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| pipeline_error("入库发布目标编号无效"))?;
        body["targetIds"] = json!(targets);
    }
    Ok(TgVaultDashImport {
        api_id: profile.id,
        key_digest: hex::encode(Sha256::digest(api.upload_key.trim().as_bytes())),
        request_id,
        request: body,
        resource_id: None,
        share_url: None,
    })
}

fn safe_message(value: &str, key: &str) -> String {
    bounded_text(&value.replace(key, "[密钥已隐藏]"), 500)
}

pub(super) async fn import(
    task: &TgDownloadTask,
    batch: &mut [TgDownloadRecord],
    journal: &impl Journal,
) -> Result<()> {
    if !batch
        .iter()
        .any(|record| needs_vaultdash_import(record, &task.rules))
    {
        return Ok(());
    }
    let id = task
        .rules
        .vaultdash_api_id
        .ok_or_else(|| pipeline_error("请选择入库 API 配置"))?;
    let profile = TgVaultDashApiModel::load(id).await?;
    import_with_profile(task, batch, journal, &profile).await
}

async fn import_with_profile(
    task: &TgDownloadTask,
    batch: &mut [TgDownloadRecord],
    journal: &impl Journal,
    profile: &TgVaultDashApiProfile,
) -> Result<()> {
    if !batch
        .iter()
        .any(|record| needs_vaultdash_import(record, &task.rules))
    {
        return Ok(());
    }
    let api = &profile.config;
    api.validate().map_err(pipeline_error)?;
    if api.upload_key == TgVaultDashApi::MASKED_KEY {
        return Err(pipeline_error("入库接口密钥不可用，请重新填写密钥"));
    }
    if batch.iter().any(|r| {
        r.publish_in_progress || needs_primary(r, &task.rules) || needs_preview(r, &task.rules)
    }) {
        return Err(pipeline_error("媒体发布尚未全部确认，未调用入库 API"));
    }
    let mut state = match batch
        .iter()
        .find_map(|record| record.vaultdash_import.clone())
    {
        Some(state) => state,
        None => manifest(task, batch, profile)?,
    };
    if batch
        .iter()
        .filter_map(|record| record.vaultdash_import.as_ref())
        .any(|saved| saved != &state)
    {
        return Err(pipeline_error("本批入库记录不一致，请核对 VaultDash 仓库"));
    }
    let key_digest = hex::encode(Sha256::digest(api.upload_key.trim().as_bytes()));
    if state.api_id != profile.id || state.request["warehouseId"].as_u64() != Some(api.warehouse_id)
    {
        return Err(pipeline_error(
            "未完成批次的入库 API 或仓库已更改，请恢复原配置后继续",
        ));
    }
    if !state.key_digest.is_empty() && state.key_digest != key_digest {
        return Err(pipeline_error(
            "入库密钥已更改。为避免在其他密钥下重复入库，请恢复本批原密钥后继续",
        ));
    }
    state.key_digest = key_digest;
    for record in &mut *batch {
        record.vaultdash_import = Some(state.clone());
    }
    journal.confirm(batch).await?;
    if state.resource_id.is_some() {
        return Ok(());
    }
    let mut key = HeaderValue::from_str(api.upload_key.trim())
        .map_err(|_| pipeline_error("入库接口密钥格式无效"))?;
    key.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert("X-Upload-Key", key);
    // This server-to-server API uses its own direct, authenticated connection.
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .default_headers(headers)
        .build()
        .map_err(|_| pipeline_error("无法建立入库 API 客户端"))?;
    let response = client
        .post(api.url.trim())
        .json(&state.request)
        .send()
        .await
        .map_err(|_| {
            pipeline_error(
                "入库 API 连接失败或超时。媒体回执已保存，可继续任务并使用原请求编号重试入库",
            )
        })?;
    if !response.status().is_success() {
        if matches!(response.status().as_u16(), 401 | 403) {
            clear_rejected_key(batch, &mut state, journal).await?;
        }
        return Err(pipeline_error(format!(
            "入库 API 返回 HTTP {}。请检查接口地址、密钥和来源 IP；媒体回执已保存",
            response.status().as_u16()
        )));
    }
    // Do not let a misconfigured endpoint allocate an unbounded response.
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| pipeline_error("读取入库 API 响应失败，请使用原请求编号继续任务"))?
    {
        if bytes.len() + chunk.len() > 256 * 1024 {
            return Err(pipeline_error("入库 API 响应过大，请核对接口地址"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&bytes)
        .map_err(|_| pipeline_error("入库 API 返回了无效 JSON，媒体回执已保存"))?;
    if body.get("code").and_then(Value::as_i64) != Some(0) {
        let message = safe_message(
            body.get("msg")
                .and_then(Value::as_str)
                .unwrap_or("缺少成功状态码"),
            api.upload_key.trim(),
        );
        if message.contains("接口密钥或来源 IP 未获授权") {
            clear_rejected_key(batch, &mut state, journal).await?;
        }
        return Err(pipeline_error(format!(
            "VaultDash 入库失败：{message}。媒体已发送，请处理后继续任务，仅重试原入库请求"
        )));
    }
    let data = &body["data"];
    let resource = data["resourceId"]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or_else(|| pipeline_error("入库 API 未返回有效资源编号，请使用原请求编号继续任务"))?;
    state.resource_id = Some(resource);
    state.share_url = data["shareUrl"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    for record in &mut *batch {
        record.vaultdash_import = Some(state.clone());
        record.error = None;
    }
    journal.confirm(batch).await
}

async fn clear_rejected_key(
    batch: &mut [TgDownloadRecord],
    state: &mut TgVaultDashImport,
    journal: &impl Journal,
) -> Result<()> {
    // A definite authentication rejection cannot have created an import. Allow
    // the administrator to correct a mistyped key without changing the manifest.
    state.key_digest.clear();
    for record in &mut *batch {
        record.vaultdash_import = Some(state.clone());
    }
    journal.confirm(batch).await
}
