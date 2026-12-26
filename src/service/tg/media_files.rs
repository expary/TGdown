//! Paths are part of the restart contract. Downloads, publication, post-processing
//! and cleanup must agree on the same source identity and owner.
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask, TgMediaIdentity};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

// The local component limit is in bytes, including a message prefix and extension.
// Keep a stable suffix so long names with the same first characters stay distinct.
pub(super) fn bounded_file_name(name: String) -> String {
    const MAX_BYTES: usize = 255;
    if name.len() <= MAX_BYTES {
        return name;
    }
    let extension = name
        .rfind('.')
        .map(|dot| &name[dot..])
        .filter(|suffix| (2..=33).contains(&suffix.len()))
        .unwrap_or_default();
    let tag = hex::encode(&Sha256::digest(name.as_bytes())[..8]);
    let mut end = MAX_BYTES - 1 - tag.len() - extension.len();
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}-{tag}{extension}", &name[..end])
}

pub(super) fn video_cover_path(source: &Path, task: i64, message: i32) -> PathBuf {
    source.with_file_name(format!(".tgdown-video-cover-{task}-{message}.jpg"))
}

pub(super) fn download_temporary_path(
    path: &std::path::Path,
    message_id: i32,
    sequential: bool,
) -> PathBuf {
    // The public name can change for a manual download of this same message.
    // All such requests share one lock and a reserved, short temporary name.
    // Keep resumable files stable across restarts. A sequential retry truncates
    // its output, so it must never overwrite bytes covered by a checkpoint.
    let mode = if sequential { "sequential" } else { "chunks" };
    path.with_file_name(format!(".tgdown-download-{message_id}-{mode}.part"))
}

pub(super) fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    let value = cleaned.trim();
    if value.is_empty() {
        "media.bin".into()
    } else {
        value.into()
    }
}

pub(super) fn source_directory(account_id: i64, peer_id: i64, owner: Option<i64>) -> PathBuf {
    let dir = PathBuf::from("data/tg_downloads")
        .join(format!("{account_id}"))
        .join(format!("{peer_id}"));
    match owner {
        Some(id) => dir.join("tasks").join(format!("{id}")),
        None => dir,
    }
}

// Retain the original name and the paths of pre-identity snapshots. New files
// from an edited message must never overwrite the frozen version of another task.
pub(super) fn media_directory(
    base: &std::path::Path,
    identity: Option<TgMediaIdentity>,
) -> PathBuf {
    match identity {
        Some(TgMediaIdentity::Photo(id)) => base.join("media").join(format!("photo-{id}")),
        Some(TgMediaIdentity::Document(id)) => base.join("media").join(format!("document-{id}")),
        None => base.to_owned(),
    }
}

pub(super) fn cleanup_enabled(rules: &TgTemplateRules) -> bool {
    // A forwarding task owns only its temporary re-upload files. Never
    // remove another task's cached source, even if that file is identical.
    rules.publish_mode == "forward" || (rules.cleanup_local_files && rules.publish_mode != "none")
}

pub(super) fn file_complete(path: &std::path::Path, size: Option<u64>) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| complete_metadata(&m, size))
}

pub(super) fn complete_metadata(m: &std::fs::Metadata, size: Option<u64>) -> bool {
    m.is_file() && m.len() > 0 && size.is_none_or(|size| m.len() == size)
}

pub(super) fn source_file_name(message_id: i32, name: &str) -> String {
    bounded_file_name(format!("{message_id}-{}", safe_name(name)))
}

pub(super) fn record_path(base: &std::path::Path, record: &TgDownloadRecord) -> PathBuf {
    media_directory(base, record.source_media).join(source_file_name(
        record.message_id,
        &record.original_file_name,
    ))
}

// Check the attachment before preparing an upload as well as before advancing
// the cursor. Old snapshots may still reference their original shared paths.
pub(super) fn verified_source(task: &TgDownloadTask, record: &TgDownloadRecord) -> Result<PathBuf> {
    let path = record
        .local_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Error::Message(format!("消息 {} 尚未下载", record.message_id)))?;
    if record.source_media.is_some() {
        let owner = cleanup_enabled(&task.rules).then_some(task.task_id);
        let base = source_directory(task.account_id, task.peer_id, owner);
        if path != record_path(&base, record) {
            return Err(Error::Message(format!(
                "消息 {} 的原件路径与扫描记录不符，请核对附件",
                record.message_id
            )));
        }
    }
    if !file_complete(&path, record.size) {
        return Err(Error::Message(format!(
            "消息 {} 的本地原件缺失或长度不符，已保留进度，请恢复原件后继续",
            record.message_id
        )));
    }
    Ok(path)
}

pub(super) fn owned_paths(
    task: &TgDownloadTask,
    record: &TgDownloadRecord,
) -> impl Iterator<Item = PathBuf> {
    // Legacy downloads and manual downloads can be shared by several tasks.
    // Do not delete those paths even when a newer task asks for cleanup.
    let base = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let dir = media_directory(&base, record.source_media);
    let processed_dir = dir
        .join("processed")
        .join(format!("{}", task.task_id))
        .join(format!("{}", record.message_id));
    let source = record_path(&base, record);
    let original = record
        .local_path
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| *p == source);
    let processed = record
        .processed_path
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| p.parent() == Some(processed_dir.as_path()));
    let cover = original
        .as_ref()
        .filter(|_| record.media_type == "video" && record.source_media.is_some())
        .map(|path| video_cover_path(path, task.task_id, record.message_id));
    original.into_iter().chain(processed).chain(cover)
}
