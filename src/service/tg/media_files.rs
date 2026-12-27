//! Paths are part of the restart contract. Downloads, publication, post-processing
//! and cleanup must agree on the same source identity and owner.
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask, TgMediaIdentity};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub(super) mod covers;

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

const STICKERS: [(&str, &str); 3] = [
    ("webp", "image/webp"),
    ("webm", "video/webm"),
    ("tgs", "application/x-tgsticker"),
];

fn sticker_suffix(name: &str) -> Option<&'static str> {
    let suffix = Path::new(name).extension()?.to_str()?;
    STICKERS
        .iter()
        .find(|(ext, _)| suffix.eq_ignore_ascii_case(ext))
        .map(|(ext, _)| *ext)
}

fn sticker_suffix_name(name: String, ext: &str) -> String {
    if Path::new(&name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
    {
        return bounded_file_name(name);
    }
    let base = if sticker_suffix(&name).is_some() || name.ends_with(".bin") {
        name.rsplit_once('.').map(|(base, _)| base).unwrap_or(&name)
    } else {
        &name
    };
    bounded_file_name(format!("{base}.{ext}"))
}

pub(super) fn sticker_name(name: Option<&str>, mime: Option<&str>) -> String {
    let name = name
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.chars().all(|c| c == '.'))
        .map(safe_name);
    let mime = mime
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim();
    match STICKERS
        .iter()
        .find(|(_, ty)| mime.eq_ignore_ascii_case(ty))
    {
        Some((ext, _)) => sticker_suffix_name(name.unwrap_or_else(|| "sticker".into()), ext),
        None => name.unwrap_or_else(|| "sticker.bin".into()),
    }
}

// Historical snapshots used sticker.webp for every sticker. Keep the frozen
// source path as-is but repair the copy/upload name using a bounded header read.
pub(super) fn output_file_name(
    record: &TgDownloadRecord,
    source: &Path,
    name: String,
) -> Result<String> {
    if record.media_type != "sticker" {
        return Ok(name);
    }
    use std::io::Read;
    let mut header = [0; 12];
    let mut file = std::fs::File::open(source)?;
    let mut read = 0;
    while read < header.len() {
        let n = file.read(&mut header[read..])?;
        if n == 0 {
            break;
        }
        read += n;
    }
    let ext = if header.starts_with(b"RIFF") && &header[8..] == b"WEBP" {
        Some("webp")
    } else if header.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        Some("webm")
    } else if header.starts_with(&[0x1f, 0x8b, 8]) {
        Some("tgs")
    } else if record.original_file_name == "sticker.webp" {
        Some("bin")
    } else {
        sticker_suffix(&record.original_file_name)
    };
    Ok(match ext {
        Some(ext) => sticker_suffix_name(name, ext),
        None => name,
    })
}

pub(super) fn document_mime(name: &str) -> &'static str {
    if let Some(ext) = sticker_suffix(name) {
        if let Some((_, mime)) = STICKERS.iter().find(|(e, _)| *e == ext) {
            return mime;
        }
    }
    match Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "heic" => "image/heic",
        "avif" => "image/avif",
        "opus" => "audio/opus",
        "m4a" => "audio/mp4",
        "ts" => "video/mp2t",
        _ => mime_guess::from_path(name)
            .first_raw()
            .unwrap_or("application/octet-stream"),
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

fn owned_processed(task: &TgDownloadTask, record: &TgDownloadRecord) -> Option<PathBuf> {
    let base = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let dir = media_directory(&base, record.source_media)
        .join("processed")
        .join(task.task_id.to_string())
        .join(record.message_id.to_string());
    record
        .processed_path
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| p.parent() == Some(dir.as_path()))
}

pub(super) fn owned_paths(
    task: &TgDownloadTask,
    record: &TgDownloadRecord,
) -> impl Iterator<Item = PathBuf> {
    // Legacy downloads and manual downloads can be shared by several tasks.
    // Do not delete those paths even when a newer task asks for cleanup.
    let base = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let source = record_path(&base, record);
    let original = record
        .local_path
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| *p == source);
    let processed = owned_processed(task, record);
    let cover = original
        .as_ref()
        .filter(|_| record.media_type == "video" && record.source_media.is_some())
        .map(|path| video_cover_path(path, task.task_id, record.message_id));
    original.into_iter().chain(processed).chain(cover)
}
