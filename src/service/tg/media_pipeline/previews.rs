//! Preview deliveries have their own destination, receipts and rate limit.
//! A multi-video cover reply starts with a shared set of frames. Single clips
//! and already-started legacy previews keep their clip-first recovery order.
use super::{
    account_publish, captions, create_preview_video, extract_preview_frames, media_send_mode,
    needs_preview, pipeline_error, prepared_for, preview_frame_path, preview_video_path, receipts,
    remove_generated, Caption, DeliveryFailure, DeliveryResult, Destination, Journal, PendingCopy,
    PreparedMedia, Publication, SendFailure, TgDownloadRecord, TgTemplateRules,
};

pub(super) fn grouped(batch: &[TgDownloadRecord], rules: &TgTemplateRules) -> bool {
    if rules.publish_mode != "cover_reply" || rules.group_mode == "message" {
        return false;
    }
    let Some(group) = batch.first().and_then(|r| r.grouped_id) else {
        return false;
    };
    let mut videos = 0;
    for row in batch {
        if row.grouped_id != Some(group) {
            return false;
        }
        if row.media_type != "video" {
            continue;
        }
        if row.preview_root_message_id.is_some()
            && row.preview_reply_to_message_id.is_none()
            && row.preview_album_id.is_none()
        {
            // An old, individually sent preview cannot be moved into an album.
            return false;
        }
        videos += 1;
    }
    videos > 1
}

pub(super) async fn publish(
    target: &Destination<'_>,
    scope: receipts::Scope,
    batch: &mut [TgDownloadRecord],
    media: &[PreparedMedia],
    journal: &impl Journal,
) -> DeliveryResult<bool> {
    let rules = target.rules;
    let mut pending: Vec<_> = (0..batch.len())
        .filter(|&i| needs_preview(&batch[i], rules))
        .collect();
    let shared = grouped(batch, rules);
    if let Some(parent) = batch.iter().find_map(|r| r.preview_reply_to_message_id) {
        if !shared
            || batch
                .iter()
                .any(|r| r.media_type == "video" && r.preview_reply_to_message_id != Some(parent))
        {
            return Err(pipeline_error("预览相册与已确认的截图不匹配，请核对预览目标群组").into());
        }
    }
    if shared {
        pending.sort_unstable_by_key(|&i| batch[i].message_id);
        let title = if rules.preview_caption_mode == "original" {
            captions::reply_title(batch, media, rules)
                .map(|(_, caption)| caption)
                .unwrap_or_default()
        } else {
            Caption::default()
        };
        // A clip receipt proves all frames were committed, including on a
        // later page of a large album. Never regenerate a confirmed prefix.
        let started = batch.iter().any(|r| r.preview_root_message_id.is_some());
        if !started
            && rules.preview_frame_count > 0
            && !send_frames(target, scope, batch, media, journal, &pending, Some(&title)).await?
        {
            return Ok(false);
        }
        for indices in pending.chunks(account_publish::ALBUM_LIMIT) {
            if !send_clips(target, scope, batch, media, journal, indices, Some(&title)).await? {
                return Ok(false);
            }
        }
    } else {
        for i in pending {
            let row = &batch[i];
            if row.preview_root_message_id.is_none() {
                if row.preview_frames_sent != 0 {
                    return Err(pipeline_error("预览回执异常，请核对预览目标群组").into());
                }
                if !send_clips(target, scope, batch, media, journal, &[i], None).await? {
                    return Ok(false);
                }
            }
            let item = prepared_for(media, &batch[i])?;
            remove_generated(vec![preview_video_path(
                &item.processed_path,
                item.message_id,
            )])
            .await;
            if !batch[i].preview_published
                && !send_frames(target, scope, batch, media, journal, &[i], None).await?
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

async fn send_clips(
    target: &Destination<'_>,
    scope: receipts::Scope,
    batch: &mut [TgDownloadRecord],
    media: &[PreparedMedia],
    journal: &impl Journal,
    indices: &[usize],
    title: Option<&Caption>,
) -> DeliveryResult<bool> {
    let rules = target.rules;
    let parent = batch[indices[0]].preview_reply_to_message_id;
    if title.is_some()
        && ((rules.preview_frame_count > 0) != parent.is_some()
            || indices
                .iter()
                .any(|&i| batch[i].preview_reply_to_message_id != parent))
    {
        return Err(pipeline_error("预览相册缺少一致的截图回执，请核对预览目标群组").into());
    }
    let mut clips = Vec::with_capacity(indices.len());
    let mut generated = Vec::with_capacity(indices.len());
    for &i in indices {
        let row = &batch[i];
        let preparing = |err| DeliveryFailure::preparing(row.message_id, err);
        let item = prepared_for(media, row).map_err(preparing)?;
        let path = preview_video_path(&item.processed_path, item.message_id);
        // Keep at most one Telegram request on disk. Encoding is sequential
        // and interruptible. Drop temporary clips even on errors and pauses.
        generated.push(PendingCopy(path.clone()));
        create_preview_video(
            item.message_id,
            &item.processed_path,
            &path,
            rules.preview_duration_secs,
        )
        .await
        .map_err(preparing)?;
        let mut caption = captions::preview_caption(rules, row, &item.caption, batch).into_owned();
        if let Some(title) = title {
            if caption.text == title.text {
                caption = Caption::default();
            }
            if parent.is_none() && clips.is_empty() && caption.text.trim().is_empty() {
                caption = title.clone();
            }
        }
        let mut clip = PreparedMedia {
            message_id: item.message_id,
            media_type: "video".into(),
            caption,
            processed_size: None,
            processed_path: path,
            source_cover: None,
            video: None,
            file_name: format!("preview-{}.mp4", item.message_id),
            checksum: None,
            checksum_algorithm: None,
        };
        target.preflight(&mut clip).await.map_err(preparing)?;
        clips.push(clip);
    }
    let sources: Vec<_> = clips.iter().map(|c| c.message_id).collect();
    if !journal
        .begin(batch, &sources, rules.preview_send_interval_secs)
        .await?
    {
        return Ok(false);
    }
    let Publication { ids, album_id } = target
        .send(&clips, None, parent)
        .await
        .map_err(|e| e.for_sources("预览视频发送", &sources))?;
    receipts::check_new(batch, &ids, true, scope)
        .map_err(|e| SendFailure::submitted(e).for_sources("预览视频发送", &sources))?;
    for (&i, id) in indices.iter().zip(ids) {
        batch[i].preview_root_message_id = Some(id);
        batch[i].preview_album_id.clone_from(&album_id);
        batch[i].preview_published = title.is_some() || rules.preview_frame_count == 0;
    }
    journal.confirm_delivery(batch, &sources).await?;
    Ok(true)
}

async fn send_frames(
    target: &Destination<'_>,
    scope: receipts::Scope,
    batch: &mut [TgDownloadRecord],
    media: &[PreparedMedia],
    journal: &impl Journal,
    indices: &[usize],
    title: Option<&Caption>,
) -> DeliveryResult<bool> {
    let rules = target.rules;
    let mut options = rules.clone();
    let mut parent = if title.is_some() {
        batch[indices[0]].preview_reply_to_message_id
    } else {
        batch[indices[0]].preview_root_message_id
    };
    // Each source keeps just its own frame receipts, even when one Telegram
    // request crosses from the end of one video into the start of another.
    let mut frames = Vec::new();
    let mut owners = Vec::new();
    for (position, &i) in indices.iter().enumerate() {
        let row = &batch[i];
        let preparing = |err| DeliveryFailure::preparing(row.message_id, err);
        let item = prepared_for(media, row).map_err(preparing)?;
        let sent = row.preview_frames_sent;
        let total = usize::from(rules.preview_frame_count);
        options.preview_frame_count = super::frame_share(total, indices.len(), position) as u8;
        let paths = extract_preview_frames(&item.processed_path, item.message_id, &options, sent)
            .await
            .map_err(preparing)?;
        remove_generated(
            (0..sent)
                .map(|n| preview_frame_path(&item.processed_path, item.message_id, n))
                .collect(),
        )
        .await;
        for (offset, path) in paths.into_iter().enumerate() {
            let mut frame = PreparedMedia {
                message_id: item.message_id,
                processed_size: None,
                processed_path: path,
                source_cover: None,
                video: None,
                file_name: format!(
                    "preview-{}-frame-{}.jpg",
                    item.message_id,
                    sent + offset + 1
                ),
                media_type: "image".into(),
                caption: Caption::default(),
                checksum: None,
                checksum_algorithm: None,
            };
            target.preflight(&mut frame).await.map_err(preparing)?;
            frames.push(frame);
            owners.push(i);
        }
    }
    let groups = account_publish::compatible_album_ranges(&frames, |m| {
        account_publish::album_class(&m.media_type, media_send_mode(m, rules), &m.file_name)
    });
    for range in groups {
        let chunk = &frames[range.clone()];
        let sources: Vec<_> = chunk.iter().map(|m| m.message_id).collect();
        if !journal
            .begin(batch, &sources, rules.preview_send_interval_secs)
            .await?
        {
            return Ok(false);
        }
        let caption = if parent.is_none() {
            title
        } else {
            Some(Caption::empty())
        };
        let ids = target
            .send(chunk, caption, parent)
            .await
            .map_err(|e| e.for_sources("预览帧发送", &sources))?
            .ids;
        receipts::check_new(batch, &ids, true, scope)
            .map_err(|e| SendFailure::submitted(e).for_sources("预览帧发送", &sources))?;
        if parent.is_none() {
            parent = Some(ids[0]);
            for &i in indices {
                batch[i].preview_reply_to_message_id = parent;
            }
        }
        for (&i, id) in owners[range.clone()].iter().zip(ids) {
            batch[i].preview_frame_message_ids.push(id);
            batch[i].preview_frames_sent += 1;
        }
        if title.is_none() && range.end == frames.len() {
            batch[indices[0]].preview_published = true;
        }
        journal.confirm_delivery(batch, &sources).await?;
        remove_generated(chunk.iter().map(|m| m.processed_path.clone()).collect()).await;
    }
    if title.is_none() && !batch[indices[0]].preview_published {
        batch[indices[0]].preview_published = true;
        journal.confirm(batch).await?;
    }
    Ok(true)
}
