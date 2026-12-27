//! Generated images live next to an owned processed file. Reconstruct only the
//! exact names selected for this album, including after a pause or restart.
use super::{owned_processed, TgDownloadRecord, TgDownloadTask};
use crate::service::tg::receipts;
use std::path::{Path, PathBuf};

pub(in crate::service::tg) fn normalized(source: &Path, layout: &str, n: usize) -> PathBuf {
    source
        .with_file_name(".tgdown-normalized")
        .join(format!("cover-{layout}-{n}.jpg"))
}

pub(in crate::service::tg) fn frame(video: &Path, id: i32, n: usize, suffix: &str) -> PathBuf {
    video
        .with_file_name(".tgdown-covers")
        .join(format!("cover-{id}-frame-{n}{suffix}.jpg"))
}

pub(in crate::service::tg) fn collage(video: &Path, id: i32, n: usize) -> PathBuf {
    video
        .with_file_name(".tgdown-covers")
        .join(format!("cover-{id}-collage-{n}.jpg"))
}

pub(in crate::service::tg) fn confirmed(
    task: &TgDownloadTask,
    records: &[TgDownloadRecord],
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let rules = &task.rules;
    let layout = rules.cover_layout.as_str();
    if !rules.cleanup_local_files
        || rules.publish_mode != "cover_reply"
        || !matches!(layout, "original" | "square" | "landscape" | "portrait")
        || !(1..=12).contains(&rules.cover_count)
    {
        return paths;
    }
    let owned = |r: &TgDownloadRecord| {
        if !r.cover_published
            || r.without_cover
            || r.publish_in_progress
            || !receipts::confirmed(&r.published_message_ids)
        {
            return None;
        }
        owned_processed(task, r)
    };
    let total = rules.cover_count as usize;
    if matches!(rules.cover_source.as_str(), "original" | "auto")
        && records.iter().any(|r| r.media_type == "image")
    {
        if layout != "original" {
            for (index, r) in records
                .iter()
                .filter(|r| r.media_type == "image")
                .take(total)
                .enumerate()
            {
                if r.cover_image_confirmed {
                    if let Some(path) = owned(r) {
                        paths.push(normalized(&path, layout, index + 1));
                    }
                }
            }
        }
        return paths;
    }
    if !matches!(rules.cover_source.as_str(), "video" | "auto") {
        return paths;
    }
    let videos = records.iter().filter(|r| r.media_type == "video");
    let count = videos.clone().count();
    for (index, r) in videos.take(total).enumerate() {
        let Some(video) = owned(r) else { continue };
        let allocated = total / count + usize::from(index < total % count);
        // Old journals carry only the total; newer ones identify each source.
        let sent = if r.cover_message_ids.is_empty() {
            r.cover_frames_sent
        } else {
            r.cover_message_ids.len()
        };
        for n in 1..=allocated.min(sent) {
            let center = frame(&video, r.message_id, n, "");
            if layout != "original" {
                paths.push(normalized(&center, layout, n));
            }
            paths.push(center);
            if layout == "landscape" {
                paths.push(frame(&video, r.message_id, n, "-left"));
                paths.push(frame(&video, r.message_id, n, "-right"));
                paths.push(collage(&video, r.message_id, n));
            }
        }
    }
    paths
}
