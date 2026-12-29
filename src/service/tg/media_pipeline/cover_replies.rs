//! Select the cover and reply photos independently. All replies must refer
//! to the first confirmed message, even when a cover spans multiple requests.
use super::{
    account_publish, attachment_failure, captions, extract_video_covers, file_stem_or_default,
    layout_cover, media_send_mode, pipeline_error, receipts, record_upload, Caption,
    DeliveryFailure, DeliveryResult, Destination, Journal, PreparedMedia, SendFailure,
    TgDownloadRecord, TgTemplateRules,
};
use std::path::PathBuf;

fn record_cover(batch: &mut [TgDownloadRecord], root: i32, sent: usize, complete: bool) {
    for record in batch {
        record.publish_root_message_id = Some(root);
        record.cover_frames_sent = sent;
        record.cover_published = complete;
    }
}

// Freeze the selection with the first cover intent. A partial retry must
// neither promote the next photo nor turn an old association into a send.
pub(super) fn select_image_replies(batch: &mut [TgDownloadRecord], rules: &TgTemplateRules) {
    if !rules.reply_with_images()
        || batch.iter().any(|r| {
            r.cover_image_reply || r.cover_published || r.publish_root_message_id.is_some()
        })
    {
        return;
    }
    let limit = rules
        .cover_reply_image_limit
        .map_or(usize::MAX, usize::from);
    let mut photos: Vec<_> = batch
        .iter_mut()
        .filter(|r| r.media_type == "image")
        .collect();
    // Download order can be newest first. Apply the limit in album order.
    photos.sort_unstable_by_key(|r| r.message_id);
    for record in photos.into_iter().take(limit) {
        record.cover_image_reply = true;
    }
}

/// A generated cover is the parent, never a member of the reply album.
/// Keep retained photos interleaved with their videos, including captions.
pub(super) fn reply_ranges(
    pending: &mut [(usize, PreparedMedia)],
    batch: &[TgDownloadRecord],
    rules: &TgTemplateRules,
) -> Vec<std::ops::Range<usize>> {
    let is_video = |(i, _): &(usize, PreparedMedia)| batch[*i].media_type == "video";
    let mut ranges = Vec::new();
    let mut offset = 0;
    for album in pending.chunk_by_mut(|(a, _), (b, _)| {
        rules.group_mode != "message"
            && batch[*a].grouped_id.is_some()
            && batch[*a].grouped_id == batch[*b].grouped_id
    }) {
        let with_videos = rules.reply_with_images() && album.iter().any(is_video);
        let class = |row @ (i, item): &(usize, PreparedMedia)| {
            let photo =
                batch[*i].cover_image_reply && (with_videos || item.caption.text.trim().is_empty());
            if !is_video(row) && !photo {
                return account_publish::AlbumClass::Standalone;
            }
            account_publish::album_class(
                &item.media_type,
                media_send_mode(item, rules),
                &item.file_name,
            )
        };
        if rules.publish_mode == "cover_reply"
            && matches!(rules.cover_source.as_str(), "video" | "video_reply")
        {
            // A photo sent as a document must not split two playable videos.
            // Source IDs restore order even for newest-first history scans.
            album.sort_by_key(|item| {
                (
                    match class(item) {
                        account_publish::AlbumClass::Visual => 0,
                        account_publish::AlbumClass::Document => 1,
                        account_publish::AlbumClass::Standalone => 2,
                    },
                    item.1.message_id,
                )
            });
        } else if let Some(start) = album.iter().position(is_video) {
            // Text replies keep the first video's position and group its siblings.
            album[start..].sort_by_key(|item| !is_video(item));
        }
        let groups = account_publish::compatible_album_ranges(album, class);
        ranges.extend(groups.into_iter().map(|r| offset + r.start..offset + r.end));
        offset += album.len();
    }
    ranges
}

pub(super) async fn prepare_covers(
    media: &[PreparedMedia],
    rules: &TgTemplateRules,
) -> DeliveryResult<Vec<PreparedMedia>> {
    let mut cover_paths: Vec<PathBuf> = Vec::new();
    let mut image_sources = Vec::new();
    if rules.publish_mode == "cover_reply"
        && matches!(rules.cover_source.as_str(), "original" | "auto")
    {
        for item in media
            .iter()
            .filter(|item| item.media_type == "image")
            .take(rules.cover_count as usize)
        {
            cover_paths.push(
                layout_cover(
                    item.processed_path.clone(),
                    &rules.cover_layout,
                    image_sources.len() + 1,
                )
                .await
                .map_err(|err| DeliveryFailure::preparing(item.message_id, err))?,
            );
            image_sources.push(item.message_id);
        }
    }
    if rules.publish_mode == "cover_reply" && cover_paths.is_empty() && rules.can_sample_cover() {
        let videos: Vec<_> = media
            .iter()
            .filter(|item| item.media_type == "video")
            .collect();
        let total = rules.cover_count as usize;
        let video_count = videos.len();
        for (index, video) in videos.into_iter().take(total).enumerate() {
            let count = super::frame_share(total, video_count, index);
            let frames = extract_video_covers(
                &video.processed_path,
                video.message_id,
                count,
                &rules.cover_layout,
            )
            .await
            .map_err(|err| DeliveryFailure::preparing(video.message_id, err))?;
            image_sources.extend(std::iter::repeat_n(video.message_id, frames.len()));
            cover_paths.extend(frames);
        }
    }
    Ok(cover_paths
        .into_iter()
        .zip(image_sources)
        .map(|(path, message_id)| PreparedMedia {
            // The original video owns its frames; only image sources get photo receipts.
            message_id,
            file_name: file_stem_or_default(&path).to_owned(),
            processed_size: None,
            processed_path: path,
            source_cover: None,
            video: None,
            media_type: "image".into(),
            caption: Caption::default(),
            checksum: None,
            checksum_algorithm: None,
        })
        .collect())
}

/// Send or resume the root before the caller submits any replies. The journal
/// carries the resulting root ID on every member of the frozen batch.
pub(super) async fn publish_root(
    target: &Destination<'_>,
    batch: &mut [TgDownloadRecord],
    media: &[PreparedMedia],
    journal: &impl Journal,
    title_item: Option<&(i32, Caption)>,
) -> DeliveryResult<bool> {
    let rules = target.rules;
    let mode = rules.publish_mode.as_str();
    let scope = receipts::Scope::new(rules, Some(target.chat_id));
    let mut root = batch.iter().find_map(|r| r.publish_root_message_id);
    if batch.iter().any(|r| r.cover_published) {
        if root.is_none() {
            return Err(
                pipeline_error("历史封面已发但回复目标未知，请先在目标群组手动核对").into(),
            );
        }
        return Ok(true);
    }
    let sent = batch.iter().map(|r| r.cover_frames_sent).max().unwrap_or(0);
    if root.is_some() && sent == 0 {
        return Ok(true);
    }
    let title = title_item
        .map(|(_, caption)| caption)
        .unwrap_or(Caption::empty());
    let mut covers = prepare_covers(media, rules).await?;
    if let Some((id, _)) = title_item {
        if sent == 0 {
            captions::check_length(*id, &title.text, covers.is_empty())?;
        }
    }
    if sent > covers.len() || (sent > 0 && root.is_none()) {
        return Err(pipeline_error("封面进度与当前文件不符，请核对发布记录").into());
    }
    if let Some((title_source, _)) = title_item.filter(|_| covers.is_empty()) {
        let sources = [*title_source];
        if !journal
            .begin(batch, &sources, rules.send_interval_secs)
            .await?
        {
            return Ok(false);
        }
        let id = target
            .send(&[], Some(title), None)
            .await
            .map_err(|e| e.for_sources("标题发送", &sources))?
            .ids[0];
        receipts::check_new(batch, &[id], false, scope)
            .map_err(|e| SendFailure::submitted(e).for_sources("标题发送", &sources))?;
        if let Some(owner) = batch.iter_mut().find(|r| r.message_id == sources[0]) {
            owner.cover_message_ids.push(id);
        }
        record_cover(batch, id, 0, true);
        journal.confirm_delivery(batch, &sources).await?;
        return Ok(true);
    } else if covers.is_empty()
        && mode == "cover_reply"
        && media.iter().any(|m| m.media_type != "video")
    {
        return Err(pipeline_error("没有可用的封面或标题，未发布非视频媒体，已保留原件").into());
    }
    if mode == "cover_reply" && covers.is_empty() && title.text.is_empty() {
        for record in &mut *batch {
            record.without_cover = true;
        }
    }
    let mut done = sent;
    for cover in &mut covers[sent..] {
        target
            .preflight(cover)
            .await
            .map_err(|e| attachment_failure(cover.message_id, &cover.file_name, "封面预检", e))?;
    }
    let remaining = &covers[sent..];
    let groups = account_publish::compatible_album_ranges(remaining, |m| {
        account_publish::album_class(&m.media_type, media_send_mode(m, rules), &m.file_name)
    });
    for range in groups {
        let chunk = &remaining[range];
        let sources: Vec<_> = chunk.iter().map(|m| m.message_id).collect();
        if !journal
            .begin(batch, &sources, rules.send_interval_secs)
            .await?
        {
            return Ok(false);
        }
        let super::Publication { ids, album_id } = target
            .send(
                chunk,
                Some(if done == 0 { title } else { Caption::empty() }),
                root,
            )
            .await
            .map_err(|e| e.for_sources("封面发送", &sources))?;
        receipts::check_new(batch, &ids, false, scope)
            .map_err(|e| SendFailure::submitted(e).for_sources("封面发送", &sources))?;
        let id = *root.get_or_insert(ids[0]);
        done += ids.len();
        for (cover, receipt) in chunk.iter().zip(ids) {
            if let Some(record) = batch
                .iter_mut()
                .find(|r| r.media_type == "image" && r.message_id == cover.message_id)
            {
                record_upload(record, cover, rules, receipt);
                record.published_album_id.clone_from(&album_id);
                record.cover_image_confirmed = true;
            } else if let Some(owner) = batch.iter_mut().find(|r| r.message_id == cover.message_id)
            {
                owner.cover_message_ids.push(receipt);
                if let Some(album_id) = &album_id {
                    owner.cover_media_groups.insert(receipt, album_id.clone());
                }
            }
        }
        record_cover(batch, id, done, done == covers.len());
        journal.confirm_delivery(batch, &sources).await?;
    }
    Ok(true)
}
