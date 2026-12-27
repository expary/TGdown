//! Applies the media rules for one Telegram album/message batch and optionally publishes it.
//!
//! The caller owns grouping, durable task updates, and retries. In particular, this module
//! deliberately does not retry publish requests because a timeout can occur after Telegram has
//! accepted a message, and blindly retrying would create duplicates.

use super::delivery_error::{DeliveryFailure, DeliveryResult, SendFailure, SendResult};
use super::media_files::{self, bounded_file_name, covers};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::model::tg::model::mtg_account::TgAccountModel;
use crate::model::tg::model::mtg_proxy::TgProxyModel;
use crate::service::tg::account_publish::{self as account_publish, AccountUploadItem};
use crate::service::tg::receipts;
use crate::service::tg::transfer::{self, Phase};
use image::{imageops::FilterType, ImageDecoder, ImageFormat, ImageReader};
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use sha2::{Digest as ShaDigest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::process::Command;

mod bot_upload;
use bot_upload::BotUpload;
mod captions;
#[cfg(test)]
use captions::process_hashtags;
use captions::{render_caption, rendered_file_name};
mod local;
pub(super) use local::interruptible;
mod integrity;
use media_files::document_mime as attachment_mime;
mod photo;
pub(super) mod video;
use video::Video;

const CLOUD_UPLOAD_LIMIT: u64 = 50 * 1024 * 1024;
const LOCAL_UPLOAD_LIMIT: u64 = 2_000 * 1024 * 1024;
const ALBUM_ITEM_LIMIT: usize = 10;
static PROCESSED_COPY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A send must be admitted durably after its rate-limit delay. After each
/// response, commit the batch before doing any more work, including previews.
pub(super) trait Journal: Sync {
    async fn begin(&self, batch: &[TgDownloadRecord], ids: &[i32], interval: u16) -> Result<bool>;
    async fn confirm(&self, batch: &[TgDownloadRecord]) -> Result<()>;

    // Confirmation is scoped to the submitted request. Other members may
    // still have unresolved errors from previous attempts.
    async fn confirm_delivery(&self, batch: &mut [TgDownloadRecord], ids: &[i32]) -> Result<()> {
        for record in batch.iter_mut().filter(|r| ids.contains(&r.message_id)) {
            record.publish_in_progress = false;
            record.error = None;
        }
        self.confirm(batch).await
    }
}

pub(super) fn needs_primary(record: &TgDownloadRecord, rules: &TgTemplateRules) -> bool {
    rules.publish_mode != "none"
        && record.published_message_ids.is_empty()
        && !(rules.publish_mode == "cover_reply"
            && record.media_type != "video"
            && record.cover_published)
}

pub(super) fn needs_preview(record: &TgDownloadRecord, rules: &TgTemplateRules) -> bool {
    rules.preview_enabled && record.media_type == "video" && !record.preview_published
}

pub(super) fn needs_processing(record: &TgDownloadRecord, rules: &TgTemplateRules) -> bool {
    record.processed_path.is_none()
        && record.local_path.is_some()
        && requires_local_copy(record, rules)
}

pub(super) fn requires_local_copy(record: &TgDownloadRecord, rules: &TgTemplateRules) -> bool {
    rules.publish_mode == "none"
        && (rules.filename_mode == "template"
            || rules.checksum_mode != "none"
            || (record.media_type == "image" && rules.image_format != "original")
            || (record.media_type == "video"
                && matches!(rules.video_mode.as_str(), "remux" | "transcode")))
}

#[derive(Debug, Clone)]
struct PreparedMedia {
    message_id: i32,
    processed_path: PathBuf,
    processed_size: Option<u64>,
    source_cover: Option<PathBuf>,
    video: Option<Video>,
    file_name: String,
    media_type: String,
    caption: String,
    checksum: Option<String>,
    checksum_algorithm: Option<String>,
}

fn pipeline_error(message: impl Into<String>) -> Error {
    Error::Message(message.into())
}

fn file_stem_or_default(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("media.bin")
}

fn sanitized_name(name: &str) -> String {
    let name = name
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            value if value.is_control() => '_',
            value => value,
        })
        .collect::<String>();
    let name = name.trim().trim_matches('.');
    if name.is_empty() {
        "media.bin".into()
    } else {
        name.to_string()
    }
}

// Treat episode numbers, dates and dotted titles as part of the base name.
// Recognize explicit video containers even if the input uses a different one.
fn needs_remux_suffix(name: &str) -> bool {
    let suffix = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    ![
        "mp4", "m4v", "mov", "3gp", "3g2", "mkv", "webm", "avi", "ts", "m2ts", "mts", "mpg",
        "mpeg", "vob", "flv", "wmv", "asf", "ogv", "ogg", "mxf", "nut", "f4v",
    ]
    .iter()
    .any(|valid| suffix.eq_ignore_ascii_case(valid))
}

// Use the same bounded name for the atomic write and for restart validation.
// A template can omit the original suffix or end in an episode number.
fn media_output_name(
    name: String,
    extension: Option<&str>,
    remux: bool,
    rules: &TgTemplateRules,
) -> String {
    match extension {
        Some(ext) if remux => bounded_file_name(format!("{name}.{ext}")),
        Some(ext) => photo::with_extension(&name, ext, rules.filename_mode == "template"),
        // A recognized suffix selects the requested container on remux.
        None if remux && rules.filename_mode == "template" => match name.rsplit_once('.') {
            Some((_, ext)) => photo::with_extension(&name, ext, true),
            None => bounded_file_name(name),
        },
        None => bounded_file_name(name),
    }
}

fn processed_file_path(task_id: i64, record: &TgDownloadRecord, file_name: &str) -> PathBuf {
    let source = PathBuf::from(record.local_path.as_deref().unwrap_or_default());
    source
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("processed")
        .join(format!("{task_id}"))
        .join(format!("{}", record.message_id))
        .join(file_name)
}

fn checksum_algorithm(rules: &TgTemplateRules) -> &str {
    match rules.checksum_mode.as_str() {
        "md5" | "sha256" => &rules.checksum_mode,
        "record" => &rules.checksum,
        _ => "none",
    }
}

// The album position and count are part of the filename template. Recompute
// from the original group, never follow a destination supplied by the snapshot.
pub(super) fn valid_local_copy(
    task: &TgDownloadTask,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
    source: &Path,
    check_digest: bool,
) -> Result<bool> {
    let name =
        media_files::output_file_name(record, source, rendered_file_name(task, record, batch))?;
    let mut converts_image = false;
    let extension = match record.media_type.as_str() {
        "video" if task.rules.video_mode == "transcode" => Some("mp4"),
        "video" if task.rules.video_mode == "remux" && needs_remux_suffix(&name) => {
            // Retain a probed container suffix on restart without re-running ffprobe.
            // Do not use any directory or base name from the persisted path.
            let extension = record
                .processed_path
                .as_deref()
                .and_then(|p| Path::new(p).extension())
                .and_then(|e| e.to_str());
            match extension {
                Some(
                    ext @ ("mp4" | "mov" | "3gp" | "3g2" | "mkv" | "webm" | "avi" | "ts" | "mpg"
                    | "flv" | "wmv" | "ogv"),
                ) => Some(ext),
                _ => return Ok(false),
            }
        }
        "image" if task.rules.image_format != "original" => {
            let animation = photo::animation_type(source)?;
            converts_image = animation.is_none();
            Some(animation.unwrap_or(&task.rules.image_format))
        }
        "video" if task.rules.video_mode == "remux" => None,
        "sticker" => None,
        _ => integrity::original_extension(source, &record.original_file_name, &record.media_type)?,
    };
    let name = media_output_name(
        name,
        extension,
        record.media_type == "video" && task.rules.video_mode == "remux",
        &task.rules,
    );
    let expected = processed_file_path(task.task_id, record, &name);
    if record.processed_path.as_deref().map(Path::new) != Some(&expected) {
        return Ok(false);
    }
    let rules = &task.rules;
    let algorithm = checksum_algorithm(rules);
    let transformed = (record.media_type == "video"
        && matches!(rules.video_mode.as_str(), "remux" | "transcode"))
        || converts_image;
    let size = if transformed {
        // Pre-size snapshots cannot establish that a nonempty transform is
        // complete. Only uncommitted outputs reach this recovery path.
        let Some(size) = record.processed_size else {
            return Ok(false);
        };
        Some(size)
    } else {
        Some(std::fs::metadata(source)?.len())
    };
    if !media_files::file_complete(&expected, size) {
        return Ok(false);
    }
    // Only re-read a saved digest on recovery. New output was just hashed
    // before renaming, and the final cursor check should stay metadata-only.
    Ok(algorithm == "none"
        || (record.checksum_algorithm.as_deref() == Some(algorithm)
            && record.checksum.is_some()
            && (!check_digest || calculate_checksum(&expected, algorithm)? == record.checksum)))
}

// Every transform, including FFmpeg, finishes in a sibling file. A failed
// retry must leave the last completed output and the original unchanged.
struct PendingCopy(PathBuf);

impl PendingCopy {
    fn new(destination: &Path, video: bool) -> Result<Self> {
        let sequence = PROCESSED_COPY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut path = destination.with_file_name(format!(
            ".tgdown-copy-{}-{sequence}.part",
            std::process::id()
        ));
        if let Some(extension) = destination.extension().filter(|_| video) {
            path.add_extension(extension);
        }
        std::fs::File::create_new(&path)?;
        Ok(Self(path))
    }
}

impl Drop for PendingCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// Await each job in sequence: decoded images and copy buffers must not accumulate
// across an album, and the next journal entry must see a completed file.
async fn media_io<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    local::check()?;
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| pipeline_error(format!("媒体处理线程异常: {error}")))?
}

fn image_budget() -> Option<u64> {
    crate::config::APPCOFIG
        .workers
        .tg_image_memory_mib
        .map(|mib| u64::from(mib.get()) << 20)
}

fn decode_image(source: &Path, label: &str, budget: Option<u64>) -> Result<image::DynamicImage> {
    let mut reader = ImageReader::open(source)
        .map_err(|error| pipeline_error(format!("读取{label}失败 {}: {error}", source.display())))?
        .with_guessed_format()
        .map_err(|error| {
            pipeline_error(format!("识别{label}格式失败 {}: {error}", source.display()))
        })?;
    if let Some(bytes) = budget {
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(bytes);
        reader.limits(limits);
    }
    // Apply EXIF before sizing or rendering a canvas. JPEG output will not
    // carry the input EXIF tag. Preserve ImageReader's allocation guard.
    (|| -> image::ImageResult<_> {
        let mut limits = image::Limits::default();
        if let Some(bytes) = budget {
            limits.max_alloc = Some(bytes);
        }
        let mut decoder = reader.into_decoder()?;
        limits.reserve(decoder.total_bytes())?;
        decoder.set_limits(limits.clone())?;
        let orientation = decoder.orientation()?;
        if matches!(orientation.to_exif(), 5..=8) {
            limits.reserve(decoder.total_bytes())?;
        }
        let mut decoded = image::DynamicImage::from_decoder(decoder)?;
        decoded.apply_orientation(orientation);
        Ok(decoded)
    })()
    .map_err(|error| match (&error, budget) {
        (image::ImageError::Limits(_), Some(bytes)) => pipeline_error(format!(
            "{label}解码超过 {} MiB 预算: {}",
            bytes >> 20,
            source.display()
        )),
        _ => pipeline_error(format!("解码{label}失败 {}: {error}", source.display())),
    })
}

fn resize_image(
    image: image::DynamicImage,
    width: u32,
    height: u32,
    budget: Option<u64>,
) -> Result<image::DynamicImage> {
    if (image.width(), image.height()) == (width, height) {
        return Ok(image);
    }
    if let Some(bytes) = budget {
        // image 0.25 resamples vertically into a source-width RGBA32F buffer
        // before allocating the final output. Extreme aspect ratios matter here.
        let temp = u64::from(image.width()) * u64::from(height);
        let output = u64::from(width) * u64::from(height);
        let needed = (image.as_bytes().len() as u64)
            .saturating_add(temp.saturating_mul(16))
            .saturating_add(output.saturating_mul(u64::from(image.color().bytes_per_pixel())));
        if needed > bytes {
            return Err(pipeline_error(format!(
                "图片缩放至 {width}×{height} 超过 {} MiB 预算",
                bytes >> 20
            )));
        }
    }
    Ok(image.resize_exact(width, height, FilterType::Lanczos3))
}

fn convert_image(
    source: &Path,
    destination: &Path,
    max_width: u32,
    format: &str,
    quality: u8,
) -> Result<()> {
    if format == "original" {
        std::fs::copy(source, destination)?;
        return Ok(());
    }
    let budget = image_budget();
    let image = decode_image(source, "图片", budget)?;
    let image = if max_width > 0 && image.width() > max_width {
        let height =
            ((image.height() as u64 * max_width as u64) / image.width() as u64).max(1) as u32;
        resize_image(image, max_width, height, budget)?
    } else {
        image
    };
    let format = match format {
        "jpg" => ImageFormat::Jpeg,
        "png" => ImageFormat::Png,
        "webp" => ImageFormat::WebP,
        _ => return Err(pipeline_error("图片格式不受支持")),
    };
    if format == ImageFormat::Jpeg {
        let rgb = photo::opaque_rgb(image);
        let mut output = std::fs::File::create(destination)?;
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, quality.clamp(1, 100))
            .encode_image(&image::DynamicImage::ImageRgb8(rgb))
            .map_err(|error| pipeline_error(format!("写入 JPEG 失败: {error}")))?;
    } else {
        image
            .save_with_format(destination, format)
            .map_err(|error| pipeline_error(format!("转换图片格式失败: {error}")))?;
    }
    Ok(())
}

fn cover_canvas_size(layout: &str) -> Option<(u32, u32)> {
    match layout {
        "landscape" => Some((1280, 720)),
        "square" => Some((1080, 1080)),
        "portrait" => Some((720, 1280)),
        _ => None,
    }
}

/// Normalize a cover onto a fixed canvas with dark letterboxing. The source is
/// always scaled proportionally and never cropped, so portrait and landscape
/// frames can be sent together without changing their composition.
fn normalize_cover(source: &Path, destination: &Path, layout: &str) -> Result<()> {
    let Some((canvas_width, canvas_height)) = cover_canvas_size(layout) else {
        std::fs::copy(source, destination)?;
        return Ok(());
    };
    let budget = image_budget();
    let image = decode_image(source, "封面", budget)?;
    let scale = (canvas_width as f64 / image.width() as f64)
        .min(canvas_height as f64 / image.height() as f64);
    let width = ((image.width() as f64 * scale).round() as u32).max(1);
    let height = ((image.height() as f64 * scale).round() as u32).max(1);
    let resized = photo::opaque_rgb(resize_image(image, width, height, budget)?);
    let mut canvas =
        image::RgbImage::from_pixel(canvas_width, canvas_height, image::Rgb([24, 24, 24]));
    image::imageops::overlay(
        &mut canvas,
        &resized,
        ((canvas_width - width) / 2) as i64,
        ((canvas_height - height) / 2) as i64,
    );
    canvas
        .save_with_format(destination, ImageFormat::Jpeg)
        .map_err(|error| pipeline_error(format!("写入统一封面失败: {error}")))?;
    Ok(())
}

fn cover_is_portrait(source: &Path) -> Result<bool> {
    let (width, height) = ImageReader::open(source)
        .map_err(|error| pipeline_error(format!("读取封面失败 {}: {error}", source.display())))?
        .with_guessed_format()
        .map_err(|error| pipeline_error(format!("识别封面格式失败 {}: {error}", source.display())))?
        .into_dimensions()
        .map_err(|error| pipeline_error(format!("解码封面失败 {}: {error}", source.display())))?;
    Ok(height as f64 > width as f64 * 1.08)
}

/// Build one 16:9 cover from up to three portrait frames. Each frame fills its
/// column (small top/bottom crops are intentional) so the result has no black
/// side bars. The frames should come from different timestamps of the same video.
fn normalize_portrait_collage(sources: &[PathBuf], destination: &Path, layout: &str) -> Result<()> {
    let Some((canvas_width, canvas_height)) = cover_canvas_size(layout) else {
        return Err(pipeline_error("竖屏拼图仅支持固定画布比例"));
    };
    if sources.is_empty() {
        return Err(pipeline_error("竖屏拼图没有输入封面"));
    }
    let count = sources.len().min(3) as u32;
    let budget = image_budget();
    let mut canvas =
        image::RgbImage::from_pixel(canvas_width, canvas_height, image::Rgb([24, 24, 24]));
    let mut offset = 0u32;
    for (index, source) in sources.iter().take(count as usize).enumerate() {
        let image = decode_image(source, "封面", budget)?;
        let cell_width = if index + 1 == count as usize {
            canvas_width - offset
        } else {
            canvas_width / count
        };
        let scale = (cell_width as f64 / image.width() as f64)
            .max(canvas_height as f64 / image.height() as f64);
        let width = ((image.width() as f64 * scale).ceil() as u32).max(cell_width);
        let height = ((image.height() as f64 * scale).ceil() as u32).max(canvas_height);
        let resized = photo::opaque_rgb(resize_image(image, width, height, budget)?);
        let x = ((width - cell_width) / 2) as i64;
        let y = ((height - canvas_height) / 2) as i64;
        let cropped =
            image::imageops::crop_imm(&resized, x as u32, y as u32, cell_width, canvas_height)
                .to_image();
        image::imageops::overlay(&mut canvas, &cropped, offset as i64, 0);
        offset += cell_width;
    }
    canvas
        .save_with_format(destination, ImageFormat::Jpeg)
        .map_err(|error| pipeline_error(format!("写入竖屏拼图封面失败: {error}")))?;
    Ok(())
}

fn ffmpeg_input(
    source: &Path,
    seek: f64,
    threads: Option<std::num::NonZeroU8>,
    nice: Option<&Path>,
) -> Command {
    // Keep the server's own priority. Minimal images may ship FFmpeg without nice.
    let mut command = if let Some(path) = nice.filter(|path| path.is_file()) {
        let mut command = Command::new(path);
        command.args(["-n", "10", "ffmpeg"]);
        command
    } else {
        Command::new("ffmpeg")
    };
    command.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    // FFmpeg scopes codec options to the next input or output, not both.
    if let Some(n) = threads {
        let count = format!("{n}");
        command.args(["-filter_threads", &count, "-threads", &count]);
    }
    if seek > 0.0 {
        command.args(["-ss", &format!("{seek:.6}")]);
    }
    command
        .args(["-protocol_whitelist", "file,pipe", "-i"])
        .arg(source);
    if let Some(n) = threads {
        command.arg("-threads").arg(format!("{n}"));
    }
    command
}

fn ffprobe() -> Command {
    Command::new("ffprobe")
}

fn ffmpeg(source: &Path) -> Command {
    ffmpeg_seek(source, 0.0)
}

fn ffmpeg_seek(source: &Path, seek: f64) -> Command {
    let workers = &crate::config::APPCOFIG.workers;
    let nice = (cfg!(target_os = "linux") && workers.tg_ffmpeg_low_priority)
        .then(|| Path::new("/usr/bin/nice"));
    ffmpeg_input(source, seek, workers.tg_ffmpeg_threads, nice)
}

fn main_video_rate_control(command: &mut Command, crf: u8, lookahead: Option<u8>) {
    command.arg("-crf:v:0").arg(crf.min(51).to_string());
    if let Some(frames) = lookahead {
        command.arg("-rc-lookahead:v:0").arg(frames.to_string());
    }
}

async fn process_video(
    message_id: i32,
    source: &Path,
    destination: &Path,
    task: &TgDownloadTask,
    mode: &str,
    lookahead: Option<u8>,
) -> Result<()> {
    if mode == "original" {
        tokio::fs::copy(source, destination).await?;
        return Ok(());
    }
    if !matches!(mode, "remux" | "transcode") {
        return Err(pipeline_error("视频处理方式不受支持"));
    }
    let scope = transfer::processing(
        message_id,
        if mode == "remux" {
            Phase::Remuxing
        } else {
            Phase::Transcoding
        },
    );
    let info = Video::probe(source).await?;
    let mut command = ffmpeg(source);
    command.args(["-xerror", "-abort_on", "empty_output_stream"]);
    if mode == "remux" {
        // A packet copy does not decode frames, so check the input separately.
        integrity::decode_streams(source, true).await?;
        command.args(["-map", "0", "-c", "copy"]);
        if destination
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mpg"))
        {
            // The MPEG-PS muxer reports non-fatal buffer size diagnostics at
            // error level. Check the decoded input and the actual remux instead.
            command.args(["-loglevel", "fatal"]);
        }
    } else {
        command.args([
            "-map",
            &info.mapping(),
            "-map",
            "0:a?",
            "-map",
            "0:s?",
            "-c:s",
            "mov_text",
            "-fps_mode:v:0",
            "passthrough",
            "-c:v:0",
            "libx264",
            "-preset:v:0",
            "medium",
        ]);
        main_video_rate_control(&mut command, task.rules.video_crf, lookahead);
        command.args([
            "-filter:v:0",
            &info.encode_filter(task.rules.video_width),
            "-c:a",
            "aac",
        ]);
        // Keep a compatible attached JPEG/PNG as artwork, never as the
        // playback track or as a second album item.
        if let Some(mapping) = info.artwork_mapping() {
            command.args([
                "-map",
                &mapping,
                "-c:v:1",
                "copy",
                "-disposition:v:1",
                "attached_pic",
            ]);
        }
    }
    if destination
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
    {
        command.args(["-movflags", "+faststart"]);
    }
    let output = local::encode(
        command.arg(destination),
        scope.as_ref(),
        Some(info.duration),
    )
    .await
    .map_err(|error| pipeline_error(format!("无法启动 ffmpeg，视频原件已保留: {error}")))?;
    if !output.status.success() || !output.stderr.is_empty() {
        // The owner of the temporary output handles cleanup on every exit.
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(pipeline_error(format!(
            "ffmpeg 视频处理失败，视频原件已保留: {}",
            if detail.is_empty() {
                "请查看处理日志"
            } else {
                detail.as_str()
            }
        )));
    }
    let _stage = transfer::processing(message_id, Phase::Probing);
    info.check_output(&Video::probe(destination).await?, mode == "transcode")?;
    if mode == "remux"
        && destination
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mpg"))
    {
        integrity::decode_streams(destination, true).await?;
    }
    Ok(())
}

fn calculate_checksum(path: &Path, algorithm: &str) -> Result<Option<String>> {
    if algorithm == "none" {
        return Ok(None);
    }
    let mut file = std::fs::File::open(path)?;
    let mut buffer = vec![0u8; 64 * 1024];
    match algorithm {
        "sha256" => {
            let mut digest = Sha256::new();
            loop {
                let count = std::io::Read::read(&mut file, &mut buffer)?;
                if count == 0 {
                    break;
                }
                digest.update(&buffer[..count]);
            }
            Ok(Some(hex::encode(digest.finalize())))
        }
        "md5" => {
            use md5::Digest;
            use md5::Md5;
            let mut digest = Md5::new();
            loop {
                let count = std::io::Read::read(&mut file, &mut buffer)?;
                if count == 0 {
                    break;
                }
                digest.update(&buffer[..count]);
            }
            Ok(Some(hex::encode(digest.finalize())))
        }
        _ => Err(pipeline_error("文件校验方式不受支持")),
    }
}

fn source_cover(task_id: i64, record: &TgDownloadRecord) -> Option<PathBuf> {
    let path = Path::new(record.local_path.as_deref()?);
    (record.source_cover_cached && record.media_type == "video" && record.source_media.is_some())
        .then(|| media_files::video_cover_path(path, task_id, record.message_id))
        .filter(|path| {
            path.symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() > 0)
        })
}

fn attachment_failure(id: i32, name: &str, stage: &str, error: Error) -> DeliveryFailure {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = bounded_file_name(sanitized_name(leaf));
    DeliveryFailure::preparing(
        id,
        pipeline_error(format!(
            "来源消息 {id} 的文件「{name}」{stage}失败，已停止发送。{error}"
        )),
    )
}

async fn prepare_media(
    task: &TgDownloadTask,
    records: &[TgDownloadRecord],
) -> DeliveryResult<Vec<PreparedMedia>> {
    let mut prepared = Vec::with_capacity(records.len());
    // An unfinished cover sequence still needs its original source ordering.
    // For all other sends, retain the whole album for template expansion only.
    let rules = &task.rules;
    let rebuilding_covers = rules.publish_mode == "cover_reply"
        && !records.iter().any(|r| r.cover_published)
        && records.iter().any(|r| needs_primary(r, rules));
    for record in records {
        if !needs_primary(record, rules)
            && !needs_preview(record, rules)
            && !needs_processing(record, rules)
            && !(rebuilding_covers && record.cover_image_confirmed)
        {
            continue;
        }
        local::check()?;
        let item = prepare_item(task, records, record).await.map_err(|err| {
            attachment_failure(record.message_id, &record.original_file_name, "准备", err)
        })?;
        prepared.push(item);
    }
    Ok(prepared)
}

async fn prepare_item(
    task: &TgDownloadTask,
    records: &[TgDownloadRecord],
    record: &TgDownloadRecord,
) -> Result<PreparedMedia> {
    let rules = &task.rules;
    let source = media_files::verified_source(task, record)?;
    let name =
        media_files::output_file_name(record, &source, rendered_file_name(task, record, records))?;
    let original = record.original_file_name.clone();
    let kind = record.media_type.clone();
    let input = source.clone();
    let original_ext = if kind == "sticker" {
        None
    } else {
        media_io(move || {
            Ok(integrity::original_extension(&input, &original, &kind)?.map(str::to_owned))
        })
        .await?
    };
    let mut extension = original_ext.as_deref();
    let mut image = None;
    let mut video_mode = "original";
    let publishing = !matches!(rules.publish_mode.as_str(), "none" | "forward");
    if record.media_type == "image" {
        let as_photo = publishing && rules.image_send_mode == "photo";
        if rules.image_format != "original" || (as_photo && extension == Some("webp")) {
            let info = photo::inspect_image(&source).await?;
            let target = if publishing && matches!(extension, Some("heic" | "heif" | "avif")) {
                tracing::info!(extension, "该图片容器不支持可靠的静态转换，按原文件发送");
                "original"
            } else if info.animated || (publishing && info.transparent) {
                "original"
            } else if as_photo
                && info.fits
                && info.extension == Some("webp")
                && rules.image_format == "original"
            {
                "jpg"
            } else {
                rules.image_format.as_str()
            };
            if target != "original" {
                extension = Some(target);
                image = Some((
                    rules.image_max_width,
                    target.to_owned(),
                    rules.image_quality,
                ));
            }
        }
    } else if record.media_type == "video" {
        video_mode = match rules.video_mode.as_str() {
            "compatible" if publishing && rules.video_send_mode == "video" => {
                let _stage = transfer::processing(record.message_id, Phase::Probing);
                let info = Video::probe(&source).await?;
                if info.preserve_as_file {
                    "original"
                } else if !info.compatible {
                    "transcode"
                } else if !info.streaming {
                    "remux"
                } else {
                    "original"
                }
            }
            "compatible" => "original",
            mode => mode,
        };
        if video_mode == "transcode" {
            extension = Some("mp4");
        } else if video_mode == "remux" {
            extension = if needs_remux_suffix(&name) {
                Some(Video::probe(&source).await?.extension)
            } else {
                None
            };
        }
    }
    let video = video_mode != "original";
    let file_name = media_output_name(name, extension, video_mode == "remux", rules);
    let convert = image.is_some();
    let destination = processed_file_path(task.task_id, record, &file_name);
    let checksum_algorithm = checksum_algorithm(rules);
    let algorithm = checksum_algorithm.to_owned();
    let message_id = record.message_id;
    let (destination, checksum, processed_size) = async {
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let temporary = PendingCopy::new(&destination, video)?;
        if video {
            process_video(
                message_id,
                &source,
                &temporary.0,
                task,
                video_mode,
                crate::config::APPCOFIG.workers.tg_x264_lookahead,
            )
            .await?;
        }
        let _stage = transfer::processing(
            message_id,
            if convert {
                Phase::Converting
            } else {
                Phase::Preparing
            },
        );
        media_io(move || {
            let path = &temporary.0;
            let copied = image.is_none() && !video;
            if let Some((width, format, quality)) = image {
                convert_image(&source, path, width, &format, quality)?;
            } else if !video {
                std::fs::copy(&source, path)?;
            }
            if !media_files::file_complete(path, None) {
                return Err(pipeline_error("处理副本为空"));
            }
            let checksum = calculate_checksum(path, &algorithm)?;
            if copied && checksum.is_some() && calculate_checksum(&source, &algorithm)? != checksum
            {
                return Err(pipeline_error("原件与处理副本的校验和不符"));
            }
            let processed_size = std::fs::metadata(path)?.len();
            std::fs::rename(path, &destination)?;
            Ok((destination, checksum, processed_size))
        })
        .await
    }
    .await
    .map_err(|error: Error| pipeline_error(format!("处理副本生成失败，已保留进度。{error}")))?;
    Ok(PreparedMedia {
        message_id: record.message_id,
        processed_path: destination,
        processed_size: Some(processed_size),
        source_cover: source_cover(task.task_id, record),
        video: None,
        file_name,
        media_type: record.media_type.clone(),
        caption: render_caption(task, record, records),
        checksum,
        checksum_algorithm: (checksum_algorithm != "none").then(|| checksum_algorithm.to_string()),
    })
}

fn telegram_endpoint(api_url: &str, token: &str, method: &str) -> String {
    format!(
        "{}/bot{}/{method}",
        api_url.trim_end_matches('/'),
        token.trim_matches('/')
    )
}

fn valid_bot_api_url(api_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(api_url.trim()) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

async fn telegram_client() -> Result<reqwest::Client> {
    let proxy_url = TgProxyModel::active_proxy_url().await?;
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(3600));
    if let Some(proxy_url) = proxy_url {
        let proxy_url = proxy_url
            .replace("socks5h://", "socks5://")
            .replace("socks://", "socks5://");
        let proxy = reqwest::Proxy::all(proxy_url)
            .map_err(|error| pipeline_error(format!("代理地址无效: {error}")))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|error| pipeline_error(format!("创建 Bot API 客户端失败: {error}")))
}

async fn send_form(
    client: &reqwest::Client,
    api_url: &str,
    token: &str,
    method: &str,
    form: Form,
) -> Result<Value> {
    let response = client
        .post(telegram_endpoint(api_url, token, method))
        .multipart(form)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() || error.is_connect() {
                pipeline_error(format!(
                    "Bot API {method} 请求结果未知，可能已发送，请核对目标群组后再手动重试"
                ))
            } else {
                pipeline_error(format!(
                    "Bot API {method} 请求失败: {}",
                    error.without_url()
                ))
            }
        })?;
    let status = response.status();
    let value: Value = response.json().await.map_err(|error| {
        pipeline_error(format!(
            "Bot API {method} 响应解析失败，请核对目标群组: {}",
            error.without_url()
        ))
    })?;
    if !status.is_success() || value.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(pipeline_error(format!(
            "Bot API {method} 失败 (HTTP {status}): {}",
            value
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("未知错误")
                .replace(token, "[已隐藏]")
        )));
    }
    Ok(value)
}

fn bot_message_id(message: &Value, chat_id: &str) -> Result<i32> {
    let expected = chat_id.trim().parse::<i64>().ok().filter(|id| *id != 0);
    if expected.is_none() || message["chat"]["id"].as_i64() != expected {
        return Err(pipeline_error(
            "Bot API 回执的群组编号缺失或与目标不符，请人工核对目标群组和消息号",
        ));
    }
    message["message_id"]
        .as_i64()
        .and_then(|id| i32::try_from(id).ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            pipeline_error("Bot API 响应缺少有效 message_id，请人工核对目标群组和消息号")
        })
}

fn reply_fields(reply_to: Option<i32>) -> Value {
    reply_to
        .map(|id| json!({ "reply_parameters": { "message_id": id } }))
        .unwrap_or_else(|| json!({}))
}

async fn send_text(
    client: &reqwest::Client,
    api_url: &str,
    token: &str,
    chat_id: &str,
    text: &str,
    reply_to: Option<i32>,
) -> Result<i32> {
    let mut body = json!({ "chat_id": chat_id, "text": text });
    if let Some(fields) = reply_fields(reply_to).as_object() {
        for (key, value) in fields {
            body[key] = value.clone();
        }
    }
    let response = client
        .post(telegram_endpoint(api_url, token, "sendMessage"))
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            pipeline_error(format!(
                "Bot API sendMessage 请求失败，结果可能未知，请先检查目标群组: {}",
                error.without_url()
            ))
        })?;
    let status = response.status();
    let value: Value = response.json().await.map_err(|error| {
        pipeline_error(format!(
            "Bot API sendMessage 响应解析失败，请核对目标群组: {}",
            error.without_url()
        ))
    })?;
    if !status.is_success() || value["ok"].as_bool() != Some(true) {
        return Err(pipeline_error(format!(
            "Bot API sendMessage 失败 (HTTP {status}): {}",
            value["description"]
                .as_str()
                .unwrap_or("未知错误")
                .replace(token, "[已隐藏]")
        )));
    }
    bot_message_id(&value["result"], chat_id)
}

// Both account and bot paths must agree on the final group type. Classify
// before journal.begin and before splitting visual albums from documents.
async fn preflight(item: &mut PreparedMedia, rules: &TgTemplateRules, bot: bool) -> Result<()> {
    let phase = if item.media_type == "video" {
        Phase::Probing
    } else {
        Phase::Preparing
    };
    let _stage = transfer::processing(item.message_id, phase);
    if rules.publish_mode == "forward" {
        let ext =
            integrity::original_extension(&item.processed_path, &item.file_name, &item.media_type)?;
        item.file_name = match ext {
            Some(ext) => photo::with_extension(&item.file_name, ext, false),
            None => bounded_file_name(item.file_name.clone()),
        };
    }
    integrity::before_send(item).await?;
    let mime = attachment_mime(&item.file_name);
    if item.media_type == "image"
        || matches!(
            mime,
            "image/webp" | "image/png" | "image/gif" | "image/jpeg"
        )
    {
        photo::classify(item).await?;
    } else if item.media_type == "video" && rules.video_send_mode == "video" {
        let info = Video::probe(&item.processed_path).await?;
        integrity::decode_streams(&item.processed_path, true).await?;
        item.file_name = photo::with_extension(&item.file_name, info.extension, false);
        if info.mime == "video/webm"
            || (bot && info.mime != "video/mp4")
            || (rules.video_mode == "compatible" && info.preserve_as_file)
        {
            tracing::info!(
                mime = info.mime,
                "视频容器不适合直接发布，保留原件并按文件发送"
            );
            item.media_type = "file".into();
        } else {
            item.video = Some(info);
        }
    } else if mime.starts_with("video/") {
        integrity::decode_streams(&item.processed_path, true).await?;
    }
    Ok(())
}

async fn video_fields(
    mut form: Form,
    item: &PreparedMedia,
    entry: Option<(&mut Value, usize)>,
) -> Result<Form> {
    let info = item
        .video
        .as_ref()
        .ok_or_else(|| pipeline_error("上传视频缺少显示尺寸"))?;
    let posters = {
        let _stage = transfer::processing(item.message_id, Phase::Cover);
        info.posters(&item.processed_path, item.source_cover.as_deref())
            .await?
    };
    let mut metadata = json!({"width":info.width,"height":info.height,
        "duration":info.duration.as_secs_f64().round().max(1.) as i32,
        "supports_streaming":info.streaming});
    let suffix = entry
        .as_ref()
        .map(|(_, n)| n.to_string())
        .unwrap_or_default();
    for (field, jpeg) in [("thumbnail", posters.thumbnail), ("cover", posters.cover)] {
        let key = format!("{field}{suffix}");
        let part = Part::bytes(jpeg)
            .file_name(format!("{key}.jpg"))
            .mime_str("image/jpeg")
            .map_err(|_| pipeline_error("封面 MIME 类型无效"))?;
        if entry.is_some() {
            metadata[field] = json!(format!("attach://{key}"));
        }
        form = form.part(key, part);
    }
    if let Some((target, _)) = entry {
        target
            .as_object_mut()
            .unwrap()
            .extend(metadata.as_object_mut().unwrap().clone());
    } else {
        for (key, value) in metadata.as_object().unwrap() {
            form = form.text(key.clone(), value.to_string());
        }
    }
    Ok(form)
}

fn check_bot_receipt(item: &PreparedMedia, position: usize, message: &Value) {
    if let Some(info) = &item.video {
        let video = &message["video"];
        let dimension = |field: &str| video[field].as_u64().and_then(|v| u32::try_from(v).ok());
        let size = dimension("width").zip(dimension("height"));
        let cover = video["cover"].as_array().is_some_and(|v| !v.is_empty());
        info.check_receipt("bot", position, size, cover);
    }
}

async fn send_one(
    client: &reqwest::Client,
    api_url: &str,
    token: &str,
    chat_id: &str,
    item: &PreparedMedia,
    caption: &str,
    reply_to: Option<i32>,
    rules: &crate::model::tg::args::atg_download_template::TgTemplateRules,
) -> SendResult<i32> {
    let use_photo = item.media_type == "image" && rules.image_send_mode == "photo";
    let use_video = item.media_type == "video" && rules.video_send_mode == "video";
    let method = if use_photo {
        "sendPhoto"
    } else if use_video {
        "sendVideo"
    } else {
        "sendDocument"
    };
    let field = if use_photo {
        "photo"
    } else if use_video {
        "video"
    } else {
        "document"
    };
    let mut upload = BotUpload::new(api_url);
    let mut form = Form::new().text("chat_id", chat_id.to_string());
    if !caption.is_empty() {
        form = form.text("caption", caption.to_string());
    }
    if let Some(reply_to) = reply_to {
        form = form.text("reply_to_message_id", reply_to.to_string());
    }
    if use_video {
        form = video_fields(form, item, None).await?;
    }
    if !use_video && !use_photo {
        form = form.text("disable_content_type_detection", "true");
    }
    form = form.part(field, upload.part(item).await?);
    let response = send_form(client, api_url, token, method, form)
        .await
        .map_err(SendFailure::submitted)?;
    let id = bot_message_id(&response["result"], chat_id).map_err(SendFailure::submitted)?;
    check_bot_receipt(item, 1, &response["result"]);
    Ok(id)
}

async fn send_album(
    client: &reqwest::Client,
    api_url: &str,
    token: &str,
    chat_id: &str,
    items: &[PreparedMedia],
    caption: &str,
    reply_to: Option<i32>,
    rules: &crate::model::tg::args::atg_download_template::TgTemplateRules,
) -> SendResult<Vec<i32>> {
    let mut form = Form::new().text("chat_id", chat_id.to_string());
    if let Some(reply_to) = reply_to {
        form = form.text("reply_to_message_id", reply_to.to_string());
    }
    let mut upload = BotUpload::new(api_url);
    let mut media = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let preparing = |error| SendFailure::preparing(index, error);
        let attachment = format!("attach://file{index}");
        let use_photo = item.media_type == "image" && rules.image_send_mode == "photo";
        let use_video = item.media_type == "video" && rules.video_send_mode == "video";
        let media_type = if use_photo {
            "photo"
        } else if use_video {
            "video"
        } else {
            "document"
        };
        let mut entry = json!({ "type": media_type, "media": attachment });
        if index == 0 && !caption.is_empty() {
            entry["caption"] = json!(caption);
        }
        if use_video {
            form = video_fields(form, item, Some((&mut entry, index)))
                .await
                .map_err(preparing)?;
        }
        if !use_video && !use_photo {
            entry["disable_content_type_detection"] = json!(true);
        }
        media.push(entry);
        form = form.part(
            format!("file{index}"),
            upload.part(item).await.map_err(preparing)?,
        );
    }
    form = form.text("media", serde_json::to_string(&media).map_err(Error::from)?);
    let value = send_form(client, api_url, token, "sendMediaGroup", form)
        .await
        .map_err(SendFailure::submitted)?;
    let messages = value["result"]
        .as_array()
        .ok_or_else(|| pipeline_error("Bot API sendMediaGroup 响应缺少消息列表"))
        .map_err(SendFailure::submitted)?;
    let ids = messages
        .iter()
        .map(|message| bot_message_id(message, chat_id))
        .collect::<Result<Vec<_>>>()
        .map_err(SendFailure::submitted)?;
    let ids = account_publish::checked_receipts(items.len(), ids.into_iter().map(Some))
        .map_err(SendFailure::submitted)?;
    for (i, (item, message)) in items.iter().zip(messages).enumerate() {
        check_bot_receipt(item, i + 1, message);
    }
    Ok(ids)
}

enum Publisher {
    Account,
    BotApi {
        bot_id: i64,
        client: reqwest::Client,
        api_url: String,
        token: String,
    },
}

fn media_send_mode<'a>(item: &PreparedMedia, rules: &'a TgTemplateRules) -> &'a str {
    match item.media_type.as_str() {
        "video" => rules.video_send_mode.as_str(),
        "image" => rules.image_send_mode.as_str(),
        _ => "document",
    }
}

// Stamp the actual request mode only after validating the whole response.
// Keep the source media type for previews, grouping and restart decisions.
fn record_upload(
    record: &mut TgDownloadRecord,
    item: &PreparedMedia,
    rules: &TgTemplateRules,
    id: i32,
) {
    record.published_message_ids.push(id);
    record.file_name.clone_from(&item.file_name);
    record.sent_as_document = matches!(record.media_type.as_str(), "video" | "image")
        && media_send_mode(item, rules) == "document";
}

fn account_upload_item(
    item: &PreparedMedia,
    rules: &crate::model::tg::args::atg_download_template::TgTemplateRules,
) -> AccountUploadItem {
    let send_mode = media_send_mode(item, rules);
    AccountUploadItem {
        message_id: item.message_id,
        path: item.processed_path.to_string_lossy().into_owned(),
        source_cover: item.source_cover.clone(),
        video: item.video.clone(),
        file_name: item.file_name.clone(),
        media_type: item.media_type.clone(),
        caption: item.caption.clone(),
        send_mode: send_mode.to_string(),
    }
}

async fn publish_text(
    publisher: &Publisher,
    account_id: i64,
    chat_id: &str,
    chat_type: &str,
    text: &str,
    reply_to: Option<i32>,
) -> SendResult<i32> {
    match publisher {
        Publisher::Account => {
            account_publish::send_account_text(account_id, chat_id, chat_type, text, reply_to).await
        }
        Publisher::BotApi {
            client,
            api_url,
            token,
            ..
        } => send_text(client, api_url, token, chat_id, text, reply_to)
            .await
            .map_err(SendFailure::submitted),
    }
}

async fn publish_one(
    publisher: &Publisher,
    account_id: i64,
    chat_id: &str,
    chat_type: &str,
    item: &PreparedMedia,
    caption: &str,
    reply_to: Option<i32>,
    rules: &crate::model::tg::args::atg_download_template::TgTemplateRules,
) -> SendResult<i32> {
    match publisher {
        Publisher::Account => {
            let upload_item = account_upload_item(item, rules);
            account_publish::send_account_one(
                account_id,
                chat_id,
                chat_type,
                &upload_item,
                caption,
                reply_to,
                "document",
            )
            .await
        }
        Publisher::BotApi {
            client,
            api_url,
            token,
            bot_id,
        } => {
            let _permit = transfer::acquire(*bot_id).await?;
            send_one(
                client, api_url, token, chat_id, item, caption, reply_to, rules,
            )
            .await
        }
    }
}

async fn publish_album(
    publisher: &Publisher,
    account_id: i64,
    chat_id: &str,
    chat_type: &str,
    items: &[PreparedMedia],
    caption: &str,
    reply_to: Option<i32>,
    rules: &crate::model::tg::args::atg_download_template::TgTemplateRules,
) -> SendResult<Vec<i32>> {
    match publisher {
        Publisher::Account => {
            let upload_items = items
                .iter()
                .map(|item| account_upload_item(item, rules))
                .collect::<Vec<_>>();
            account_publish::send_account_album(
                account_id,
                chat_id,
                chat_type,
                &upload_items,
                (rules.publish_mode != "forward").then_some(caption),
                reply_to,
                "document",
            )
            .await
        }
        Publisher::BotApi {
            client,
            api_url,
            token,
            bot_id,
        } => {
            let _permit = transfer::acquire(*bot_id).await?;
            send_album(
                client, api_url, token, chat_id, items, caption, reply_to, rules,
            )
            .await
        }
    }
}

fn sample_video_timestamps(duration: f64, count: usize) -> Vec<f64> {
    if count == 0 || !duration.is_finite() || duration <= 0.0 {
        return Vec::new();
    }
    let count = count as f64;
    (0..count as usize)
        .map(|index| {
            // Use the midpoint of each segment. This keeps screenshots separated and
            // avoids the unstable first/last frames of a video.
            (index as f64 + 0.5) * duration / count
        })
        .collect()
}

async fn extract_cover_at(
    video: &Path,
    info: &Video,
    destination: &Path,
    timestamp: f64,
    index: usize,
) -> Result<()> {
    let temp = PendingCopy(destination.with_extension("part.jpg"));
    let temporary = &temp.0;
    // A one-frame clip or a seek beyond the final PTS can yield a successful
    // command with no file. Retry from the start of this exact video only.
    let mut seek = timestamp;
    loop {
        if let Err(error) = tokio::fs::remove_file(temporary).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(error.into());
            }
        }
        // Be explicit about JPEG's full range. FFmpeg 8 can reject the
        // default limited-range input when a seek yields no decoded frames.
        let filter = info.jpeg_filter(4096);
        let output = local::output(
            ffmpeg_seek(video, seek)
                .args([
                    "-map",
                    &info.mapping(),
                    "-vf",
                    &filter,
                    "-frames:v",
                    "1",
                    "-q:v",
                    "3",
                ])
                .arg(temporary),
        )
        .await
        .map_err(|error| {
            pipeline_error(format!("无法启动 ffmpeg 截取封面，原视频已保留: {error}"))
        })?;
        if seek > 0.0 && !media_files::file_complete(temporary, None) {
            seek = 0.0;
            continue;
        }
        if !output.status.success() {
            let _ = tokio::fs::remove_file(temporary).await;
            return Err(pipeline_error(format!(
                "视频封面截取失败（视频 {}），原视频已保留",
                index + 1
            )));
        }
        return finish_generated_file(temporary, destination).await;
    }
}

async fn write_cover(
    destination: &Path,
    render: impl FnOnce(&Path) -> Result<()> + Send + 'static,
) -> Result<()> {
    let temporary = destination.with_extension("part.jpg");
    let output = temporary.clone();
    if let Err(error) = media_io(move || render(&output)).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error);
    }
    finish_generated_file(&temporary, destination).await
}

async fn layout_cover(source: PathBuf, layout: &str, number: usize) -> Result<PathBuf> {
    if layout == "original"
        || matches!(
            attachment_mime(&source.to_string_lossy()),
            "image/avif" | "image/heic" | "image/heif"
        )
    {
        return Ok(source);
    }
    let info = photo::inspect_image(&source).await?;
    if info.animated || info.transparent {
        return Ok(source);
    }
    // Generated files live under the task/message-specific processing directory.
    // Rebuild on every attempt, including after an interrupted older version.
    let destination = covers::normalized(&source, layout, number);
    tokio::fs::create_dir_all(destination.parent().unwrap()).await?;
    let layout = layout.to_owned();
    write_cover(&destination, move |path| {
        normalize_cover(&source, path, &layout)
    })
    .await?;
    Ok(destination)
}

async fn extract_video_covers(
    video: &Path,
    message_id: i32,
    count: usize,
    layout: &str,
) -> Result<Vec<PathBuf>> {
    let stage = transfer::processing(message_id, Phase::Cover);
    let info = Video::probe(video).await?;
    let duration = info.duration.as_secs_f64();
    let parent = video.with_file_name(".tgdown-covers");
    tokio::fs::create_dir_all(&parent).await?;
    let mut paths = Vec::with_capacity(count);
    let mut portrait = false;
    for (index, timestamp) in sample_video_timestamps(duration, count)
        .into_iter()
        .enumerate()
    {
        if let Some(scope) = &stage {
            scope.frames_ready(paths.len(), count);
        }
        let number = index + 1;
        let center = covers::frame(video, message_id, number, "");
        extract_cover_at(video, &info, &center, timestamp, index).await?;
        if index == 0 && layout == "landscape" {
            portrait = cover_is_portrait(&center)?;
        }
        if !portrait {
            paths.push(layout_cover(center, layout, number).await?);
            continue;
        }
        // The already sampled midpoint is the middle column. Sample the
        // other two thirds of this segment without reusing their filenames.
        let offset = duration / (3.0 * count as f64);
        let left = covers::frame(video, message_id, number, "-left");
        let right = covers::frame(video, message_id, number, "-right");
        extract_cover_at(video, &info, &left, timestamp - offset, index).await?;
        extract_cover_at(video, &info, &right, timestamp + offset, index).await?;
        let collage = covers::collage(video, message_id, number);
        write_cover(&collage, move |path| {
            normalize_portrait_collage(&[left, center, right], path, "landscape")
        })
        .await?;
        paths.push(collage);
    }
    Ok(paths)
}

fn preview_video_path(source: &Path, message_id: i32) -> PathBuf {
    source.with_file_name(format!(".tgdown-preview-{message_id}.mp4"))
}

fn preview_frame_path(source: &Path, message_id: i32, index: usize) -> PathBuf {
    source.with_file_name(format!(
        ".tgdown-preview-{message_id}-frame-{}.jpg",
        index + 1
    ))
}

async fn finish_generated_file(temporary: &Path, destination: &Path) -> Result<()> {
    if !media_files::file_complete(temporary, None) {
        let _ = tokio::fs::remove_file(temporary).await;
        return Err(pipeline_error("封面或预览文件生成不完整，已保留原件"));
    }
    if let Err(error) = tokio::fs::rename(temporary, destination).await {
        let _ = tokio::fs::remove_file(temporary).await;
        return Err(error.into());
    }
    Ok(())
}

async fn create_preview_video(
    message_id: i32,
    source: &Path,
    destination: &Path,
    duration_secs: u16,
) -> Result<()> {
    let scope = transfer::processing(message_id, Phase::Preview);
    // Old files may have been interrupted partway through encoding. Only use
    // the output of this successful invocation, in the per-message directory.
    let temp = PendingCopy(destination.with_extension("part.mp4"));
    let temporary = &temp.0;
    let info = Video::probe(source).await?;
    let output = local::encode(
        ffmpeg(source)
            .args([
                "-xerror",
                "-abort_on",
                "empty_output_stream",
                "-t",
                &duration_secs.to_string(),
                "-map",
                &info.mapping(),
                "-vf",
                &info.encode_filter(0),
                "-map",
                "0:a:0?",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "28",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
            ])
            .arg(temporary),
        scope.as_ref(),
        Some(
            info.duration
                .min(Duration::from_secs(u64::from(duration_secs))),
        ),
    )
    .await
    .map_err(|error| pipeline_error(format!("无法启动 ffmpeg 生成预览视频: {error}")))?;
    if !output.status.success() || !output.stderr.is_empty() {
        let _ = tokio::fs::remove_file(temporary).await;
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(pipeline_error(format!(
            "生成预览视频失败: {}",
            if detail.is_empty() {
                "ffmpeg 返回失败"
            } else {
                detail.as_str()
            }
        )));
    }
    finish_generated_file(temporary, destination).await
}

fn preview_timestamps(
    duration: f64,
    rules: &crate::model::tg::args::atg_download_template::TgTemplateRules,
) -> Vec<f64> {
    if rules.preview_frame_count == 0 {
        return vec![];
    }
    if rules.frame_mode == "interval" {
        let interval = rules.frame_interval_secs.max(1) as f64;
        let mut values = Vec::new();
        let mut timestamp = interval / 2.0;
        while timestamp < duration && values.len() < rules.preview_frame_count as usize {
            values.push(timestamp);
            timestamp += interval;
        }
        if values.is_empty() && duration > 0.0 {
            values.push(duration / 2.0);
        }
        values
    } else {
        sample_video_timestamps(duration, rules.preview_frame_count as usize)
    }
}

async fn extract_preview_frames(
    video: &Path,
    message_id: i32,
    rules: &TgTemplateRules,
    sent: usize,
) -> Result<Vec<PathBuf>> {
    if rules.preview_frame_count == 0 && sent == 0 {
        return Ok(Vec::new());
    }
    let stage = transfer::processing(message_id, Phase::PreviewFrames);
    let info = Video::probe(video).await?;
    let timestamps = preview_timestamps(info.duration.as_secs_f64(), rules);
    if sent > timestamps.len() {
        return Err(pipeline_error("预览图片进度与视频不符，请核对预览群组"));
    }
    let total = timestamps.len();
    let mut paths = Vec::with_capacity(total - sent);
    for (index, timestamp) in timestamps.into_iter().enumerate().skip(sent) {
        // Earlier frames are either confirmed on Telegram or already extracted.
        if let Some(scope) = &stage {
            scope.frames_ready(index, total);
        }
        let path = preview_frame_path(video, message_id, index);
        extract_cover_at(video, &info, &path, timestamp, index).await?;
        paths.push(path);
    }
    Ok(paths)
}

async fn publisher(task: &TgDownloadTask) -> Result<Publisher> {
    let rules = &task.rules;
    let publisher = if rules.upload_mode == "account" {
        Publisher::Account
    } else {
        let bot_id = task
            .bot_id
            .ok_or_else(|| pipeline_error("Bot API 上传模式下请为任务选择上传机器人"))?;
        let api_url = if rules.bot_api_url.trim().is_empty() {
            "https://api.telegram.org"
        } else {
            rules.bot_api_url.trim()
        };
        if !valid_bot_api_url(api_url) {
            return Err(pipeline_error(
                "Bot API 地址无效，只能包含 HTTP(S) 服务地址",
            ));
        }
        let token = TgAccountModel::get_bot_token(bot_id).await?;
        Publisher::BotApi {
            bot_id,
            client: telegram_client().await?,
            api_url: api_url.to_string(),
            token,
        }
    };
    Ok(publisher)
}

async fn prepare_covers(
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
    if rules.publish_mode == "cover_reply"
        && cover_paths.is_empty()
        && matches!(rules.cover_source.as_str(), "video" | "auto")
    {
        let videos: Vec<_> = media
            .iter()
            .filter(|item| item.media_type == "video")
            .collect();
        let total = rules.cover_count as usize;
        let video_count = videos.len();
        for (index, video) in videos.into_iter().take(total).enumerate() {
            let count = total / video_count + usize::from(index < total % video_count);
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
            caption: String::new(),
            checksum: None,
            checksum_algorithm: None,
        })
        .collect())
}

struct Destination<'a> {
    publisher: &'a Publisher,
    account: i64,
    chat_id: &'a str,
    chat_type: &'a str,
    rules: &'a TgTemplateRules,
}

impl Destination<'_> {
    async fn preflight(&self, item: &mut PreparedMedia) -> Result<()> {
        let bot = if let Publisher::BotApi { api_url, .. } = self.publisher {
            BotUpload::new(api_url).preflight(item).await?;
            true
        } else {
            false
        };
        preflight(item, self.rules, bot).await
    }

    async fn send(
        &self,
        items: &[PreparedMedia],
        caption: &str,
        reply_to: Option<i32>,
    ) -> SendResult<Vec<i32>> {
        local::admitted(Box::pin(self.send_admitted(items, caption, reply_to))).await
    }

    async fn send_admitted(
        &self,
        items: &[PreparedMedia],
        caption: &str,
        reply_to: Option<i32>,
    ) -> SendResult<Vec<i32>> {
        let Self {
            publisher,
            account,
            chat_id,
            chat_type,
            rules,
        } = self;
        let ids = match items {
            [] if caption.trim().is_empty() => return Err(pipeline_error("不能发送空标题").into()),
            [] => vec![
                publish_text(publisher, *account, chat_id, chat_type, caption, reply_to).await?,
            ],
            [item] => vec![
                publish_one(
                    publisher, *account, chat_id, chat_type, item, caption, reply_to, rules,
                )
                .await?,
            ],
            _ => {
                publish_album(
                    publisher, *account, chat_id, chat_type, items, caption, reply_to, rules,
                )
                .await?
            }
        };
        account_publish::checked_receipts(items.len().max(1), ids.into_iter().map(Some))
            .map_err(SendFailure::submitted)
    }
}

fn record_cover(batch: &mut [TgDownloadRecord], root: i32, sent: usize, complete: bool) {
    for record in batch {
        record.publish_root_message_id = Some(root);
        record.cover_frames_sent = sent;
        record.cover_published = complete;
    }
}

async fn publish_primary(
    target: &Destination<'_>,
    batch: &mut [TgDownloadRecord],
    media: &[PreparedMedia],
    journal: &impl Journal,
) -> DeliveryResult<bool> {
    let rules = target.rules;
    let mode = rules.publish_mode.as_str();
    let scope = receipts::Scope::new(rules, Some(target.chat_id));
    // A bad video must fail before a separate cover or title is posted.
    // Classify only the send copy so persisted records stay resumable.
    let mut pending = batch
        .iter()
        .enumerate()
        .filter(|(_, record)| needs_primary(record, rules))
        .map(|(index, record)| prepared_for(media, record).map(|item| (index, item.clone())))
        .collect::<Result<Vec<_>>>()?;
    let reply = matches!(mode, "cover_reply" | "text_reply");
    let title_item = if reply {
        captions::reply_title(batch, media, rules)
    } else {
        None
    };
    let title = title_item
        .as_ref()
        .map(|(_, text)| text.as_str())
        .unwrap_or_default();
    for (index, item) in &mut pending {
        // Cover mode only replies with videos. Selected (possibly normalized)
        // cover images are checked below; unused originals are never uploaded.
        if mode == "cover_reply" && batch[*index].media_type != "video" {
            continue;
        }
        if reply && item.caption == title {
            item.caption.clear();
        }
        if mode != "album" {
            captions::check_length(item.message_id, &item.caption, false)?;
        }
        target
            .preflight(item)
            .await
            .map_err(|e| attachment_failure(item.message_id, &item.file_name, "预检", e))?;
    }
    let mut root = batch.iter().find_map(|r| r.publish_root_message_id);
    if matches!(mode, "cover_reply" | "text_reply") {
        let cover_sent = batch.iter().any(|r| r.cover_published);
        if cover_sent && root.is_none() {
            return Err(
                pipeline_error("历史封面已发但回复目标未知，请先在目标群组手动核对").into(),
            );
        }
        let sent = batch.iter().map(|r| r.cover_frames_sent).max().unwrap_or(0);
        if !cover_sent && (root.is_none() || sent > 0) {
            let mut covers = prepare_covers(media, rules).await?;
            if let Some((id, _)) = &title_item {
                if sent == 0 {
                    captions::check_length(*id, title, covers.is_empty())?;
                }
            }
            if sent > covers.len() || (sent > 0 && root.is_none()) {
                return Err(pipeline_error("封面进度与当前文件不符，请核对发布记录").into());
            }
            if let Some((title_source, _)) = title_item.as_ref().filter(|_| covers.is_empty()) {
                let sources = [*title_source];
                if !journal
                    .begin(batch, &sources, rules.send_interval_secs)
                    .await?
                {
                    return Ok(false);
                }
                let id = target
                    .send(&[], title, None)
                    .await
                    .map_err(|e| e.for_sources("标题发送", &sources))?[0];
                receipts::check_new(batch, &[id], false, scope)
                    .map_err(|e| SendFailure::submitted(e).for_sources("标题发送", &sources))?;
                if let Some(owner) = batch.iter_mut().find(|r| r.message_id == sources[0]) {
                    owner.cover_message_ids.push(id);
                }
                root = Some(id);
                record_cover(batch, id, 0, true);
                journal.confirm_delivery(batch, &sources).await?;
            } else if covers.is_empty()
                && mode == "cover_reply"
                && media.iter().any(|m| m.media_type != "video")
            {
                return Err(
                    pipeline_error("没有可用的封面或标题，未发布非视频媒体，已保留原件").into(),
                );
            }
            if mode == "cover_reply" && covers.is_empty() && title.is_empty() {
                for record in &mut *batch {
                    record.without_cover = true;
                }
            }
            let mut done = sent;
            for cover in &mut covers[sent..] {
                target.preflight(cover).await.map_err(|e| {
                    attachment_failure(cover.message_id, &cover.file_name, "封面预检", e)
                })?;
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
                let ids = target
                    .send(chunk, if done == 0 { title } else { "" }, root)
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
                        record.cover_image_confirmed = true;
                    } else if let Some(owner) =
                        batch.iter_mut().find(|r| r.message_id == cover.message_id)
                    {
                        owner.cover_message_ids.push(receipt);
                    }
                }
                record_cover(batch, id, done, done == covers.len());
                journal.confirm_delivery(batch, &sources).await?;
            }
        }
    }
    // Cover delivery may have confirmed some of the original photos.
    pending.retain(|(index, _)| needs_primary(&batch[*index], rules));
    let limit = if matches!(mode, "album" | "forward") {
        ALBUM_ITEM_LIMIT
    } else {
        1
    };
    let groups = account_publish::compatible_album_ranges(&pending, |(_, item)| {
        account_publish::album_class(
            &item.media_type,
            media_send_mode(item, rules),
            &item.file_name,
        )
    });
    if mode == "album" {
        // Check actual captions of all outgoing chunks before the first send.
        for range in &groups {
            for chunk in pending[range.clone()].chunks(limit) {
                if let Some((_, item)) = chunk.iter().find(|(_, m)| !m.caption.trim().is_empty()) {
                    captions::check_length(item.message_id, &item.caption, false)?;
                }
            }
        }
    }
    for range in groups {
        for chunk in pending[range].chunks(limit) {
            let items = chunk
                .iter()
                .map(|(_, item)| item.clone())
                .collect::<Vec<_>>();
            let sources: Vec<_> = items.iter().map(|m| m.message_id).collect();
            if !journal
                .begin(batch, &sources, rules.send_interval_secs)
                .await?
            {
                return Ok(false);
            }
            // Telegram uses the first item's caption for a media group. Use
            // the first non-empty rendered caption in *this* outgoing chunk,
            // so reordering, splitting, and retrying do not move receipts.
            let caption = items
                .iter()
                .map(|i| i.caption.as_str())
                .find(|caption| !caption.trim().is_empty())
                .unwrap_or_default();
            let ids = transfer::primary_upload(target.send(&items, caption, root))
                .await
                .map_err(|e| e.for_sources("媒体发布", &sources))?;
            receipts::check_new(batch, &ids, false, scope)
                .map_err(|e| SendFailure::submitted(e).for_sources("媒体发布", &sources))?;
            if root.is_none() && matches!(mode, "album" | "individual") {
                root = Some(ids[0]);
                for record in &mut *batch {
                    record.publish_root_message_id = root;
                }
            }
            for ((index, item), id) in chunk.iter().zip(ids) {
                record_upload(&mut batch[*index], item, rules, id);
            }
            journal.confirm_delivery(batch, &sources).await?;
        }
    }
    // Receipt-backed cleanup runs after the entire batch (including preview)
    // commits. It also reconstructs covers generated before a pause or crash.
    Ok(true)
}

async fn remove_generated(paths: Vec<PathBuf>) {
    for path in paths {
        if let Err(error) = tokio::fs::remove_file(&path).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %path.display(), "清理临时文件失败: {error}");
            }
        }
    }
}

async fn publish_previews(
    target: &Destination<'_>,
    scope: receipts::Scope,
    batch: &mut [TgDownloadRecord],
    media: &[PreparedMedia],
    journal: &impl Journal,
) -> DeliveryResult<bool> {
    let rules = target.rules;
    for index in 0..batch.len() {
        if !needs_preview(&batch[index], rules) {
            continue;
        }
        let sources = [batch[index].message_id];
        let preparing = |e| DeliveryFailure::preparing(sources[0], e);
        let item = prepared_for(media, &batch[index]).map_err(preparing)?;
        let sent = batch[index].preview_frames_sent;
        let clip = preview_video_path(&item.processed_path, item.message_id);
        let root = match batch[index].preview_root_message_id {
            Some(root) if root > 0 => root,
            None if sent == 0 => {
                create_preview_video(
                    item.message_id,
                    &item.processed_path,
                    &clip,
                    rules.preview_duration_secs,
                )
                .await
                .map_err(preparing)?;
                let caption = captions::preview_caption(rules, &batch[index], &item.caption, batch);
                let mut preview = PreparedMedia {
                    processed_size: None,
                    processed_path: clip.clone(),
                    source_cover: None,
                    video: None,
                    file_name: format!("preview-{}.mp4", item.message_id),
                    checksum: None,
                    checksum_algorithm: None,
                    ..item.clone()
                };
                target.preflight(&mut preview).await.map_err(preparing)?;
                if !journal
                    .begin(batch, &sources, rules.preview_send_interval_secs)
                    .await?
                {
                    return Ok(false);
                }
                let root = target
                    .send(&[preview], &caption, None)
                    .await
                    .map_err(|e| e.for_sources("预览视频发送", &sources))?[0];
                receipts::check_new(batch, &[root], true, scope)
                    .map_err(|e| SendFailure::submitted(e).for_sources("预览视频发送", &sources))?;
                batch[index].preview_root_message_id = Some(root);
                batch[index].preview_published = rules.preview_frame_count == 0;
                journal.confirm_delivery(batch, &sources).await?;
                root
            }
            _ => return Err(pipeline_error("预览回执异常，请核对预览目标群组").into()),
        };
        // Store the clip receipt before extracting frames. A failed ffmpeg run
        // or a later album failure must never cause a second clip to be sent.
        remove_generated(vec![clip]).await;
        let frames = extract_preview_frames(&item.processed_path, item.message_id, rules, sent)
            .await
            .map_err(preparing)?;
        let total = sent + frames.len();
        remove_generated(
            (0..sent)
                .map(|i| preview_frame_path(&item.processed_path, item.message_id, i))
                .collect(),
        )
        .await;
        let mut remaining = frames
            .into_iter()
            .enumerate()
            .map(|(i, path)| PreparedMedia {
                message_id: item.message_id,
                processed_size: None,
                processed_path: path,
                source_cover: None,
                video: None,
                file_name: format!("preview-{}-frame-{}.jpg", item.message_id, sent + i + 1),
                media_type: "image".into(),
                caption: String::new(),
                checksum: None,
                checksum_algorithm: None,
            })
            .collect::<Vec<_>>();
        for frame in &mut remaining {
            target.preflight(frame).await.map_err(preparing)?;
        }
        let groups = account_publish::compatible_album_ranges(&remaining, |m| {
            account_publish::album_class(&m.media_type, media_send_mode(m, rules), &m.file_name)
        });
        for range in groups {
            let chunk = &remaining[range];
            if !journal
                .begin(batch, &sources, rules.preview_send_interval_secs)
                .await?
            {
                return Ok(false);
            }
            let ids = target
                .send(chunk, "", Some(root))
                .await
                .map_err(|e| e.for_sources("预览帧发送", &sources))?;
            receipts::check_new(batch, &ids, true, scope)
                .map_err(|e| SendFailure::submitted(e).for_sources("预览帧发送", &sources))?;
            batch[index]
                .preview_frame_message_ids
                .extend_from_slice(&ids);
            batch[index].preview_frames_sent += ids.len();
            batch[index].preview_published = batch[index].preview_frames_sent == total;
            journal.confirm_delivery(batch, &sources).await?;
            remove_generated(chunk.iter().map(|m| m.processed_path.clone()).collect()).await;
        }
        if !batch[index].preview_published {
            batch[index].preview_published = true;
            journal.confirm(batch).await?;
        }
    }
    Ok(true)
}

// The temporary source has already been verified by the downloader. Keep the
// original filename, caption and bytes, independent of any legacy template edits.
fn forward_media(
    task: &TgDownloadTask,
    batch: &[TgDownloadRecord],
) -> DeliveryResult<Vec<PreparedMedia>> {
    batch
        .iter()
        .filter(|r| needs_primary(r, &task.rules))
        .map(|record| {
            if !record.forward_via_upload || record.media_type == "message" {
                return Err(
                    pipeline_error("相册转发方式不一致，已停止发送，请核对来源消息").into(),
                );
            }
            let source = media_files::verified_source(task, record)
                .map_err(|e| DeliveryFailure::preparing(record.message_id, e))?;
            let file_name =
                media_files::output_file_name(record, &source, record.original_file_name.clone())
                    .map_err(|e| DeliveryFailure::preparing(record.message_id, e))?;
            Ok(PreparedMedia {
                message_id: record.message_id,
                processed_size: None,
                processed_path: source,
                source_cover: source_cover(task.task_id, record),
                video: None,
                file_name,
                media_type: record.media_type.clone(),
                caption: record.caption.clone(),
                checksum: None,
                checksum_algorithm: None,
            })
        })
        .collect()
}

pub(super) async fn process_and_publish(
    task: &TgDownloadTask,
    batch: &mut [TgDownloadRecord],
    journal: &impl Journal,
) -> DeliveryResult<bool> {
    receipts::validate(task, batch.iter())?;
    let rules = &task.rules;
    let account = task.upload_account_id.unwrap_or(task.account_id);
    let chat_id = task.target_chat_id.as_deref().unwrap_or_default();
    let chat_type = task.target_chat_type.as_deref().unwrap_or_default();
    let primary = batch.iter().any(|r| needs_primary(r, rules));
    let preview = batch.iter().any(|r| needs_preview(r, rules));
    if rules.publish_mode == "forward" {
        if rules.preview_enabled || rules.upload_mode != "account" {
            return Err(pipeline_error("原样转发只支持已登录账号，不能同时生成视频预览").into());
        }
        if !primary {
            return Ok(true);
        }
        if batch
            .iter()
            .any(|r| r.forward_via_upload && needs_primary(r, rules))
        {
            let media = forward_media(task, batch)?;
            let target = Destination {
                publisher: &Publisher::Account,
                account,
                chat_id,
                chat_type,
                rules,
            };
            return publish_primary(&target, batch, &media, journal).await;
        }
        let ids = batch
            .iter()
            .filter(|r| needs_primary(r, rules))
            .map(|r| r.message_id)
            .collect::<Vec<_>>();
        if !journal.begin(batch, &ids, rules.send_interval_secs).await? {
            return Ok(false);
        }
        let receipts = account_publish::forward_account_messages(
            account,
            &format!("{}", task.peer_id),
            &task.chat_type,
            chat_id,
            chat_type,
            &ids,
        )
        .await
        .map_err(|e| e.for_sources("原样转发", &ids))?;
        receipts::check_new(batch, &receipts, false, receipts::Scope::for_task(task))
            .map_err(|e| SendFailure::submitted(e).for_sources("原样转发", &ids))?;
        for (record, id) in batch
            .iter_mut()
            .filter(|r| needs_primary(r, rules))
            .zip(receipts)
        {
            record.published_message_ids.push(id);
        }
        journal.confirm_delivery(batch, &ids).await?;
        return Ok(true);
    }
    if !primary && !preview && !batch.iter().any(|r| needs_processing(r, rules)) {
        return Ok(true);
    }
    let media = prepare_media(task, batch).await?;
    if !primary && !preview {
        record_prepared(batch, &media, rules)?;
        journal.confirm(batch).await?;
        return Ok(true);
    }
    let publisher = publisher(task).await?;
    publish_prepared(task, &publisher, batch, &media, journal).await
}

fn prepared_for<'a>(
    media: &'a [PreparedMedia],
    record: &TgDownloadRecord,
) -> Result<&'a PreparedMedia> {
    media
        .iter()
        .find(|item| item.message_id == record.message_id && item.media_type == record.media_type)
        .ok_or_else(|| pipeline_error(format!("消息 {} 缺少对应的待发文件", record.message_id)))
}

fn record_prepared(
    batch: &mut [TgDownloadRecord],
    media: &[PreparedMedia],
    rules: &TgTemplateRules,
) -> Result<()> {
    // A restored batch can contain previously cleaned members. Preflight each
    // pending message before the first send and leave completed metadata intact.
    for record in batch {
        if !needs_primary(record, rules)
            && !needs_preview(record, rules)
            && !needs_processing(record, rules)
        {
            continue;
        }
        let item = prepared_for(media, record)?;
        if record.published_message_ids.is_empty() {
            record.file_name.clone_from(&item.file_name);
        }
        record.processed_path = Some(item.processed_path.to_string_lossy().into_owned());
        record.processed_size = item.processed_size;
        record.checksum.clone_from(&item.checksum);
        record
            .checksum_algorithm
            .clone_from(&item.checksum_algorithm);
        if rules.publish_mode == "none" && !rules.preview_enabled {
            record.error = None;
        }
    }
    Ok(())
}

async fn publish_prepared(
    task: &TgDownloadTask,
    publisher: &Publisher,
    batch: &mut [TgDownloadRecord],
    media: &[PreparedMedia],
    journal: &impl Journal,
) -> DeliveryResult<bool> {
    let rules = &task.rules;
    receipts::validate(task, batch.iter())?;
    record_prepared(batch, media, rules)?;
    if rules.preview_enabled && rules.preview_caption_mode == "original" {
        for record in batch
            .iter()
            .filter(|row| needs_preview(row, rules) && row.preview_root_message_id.is_none())
        {
            let item = prepared_for(media, record)?;
            let caption = captions::preview_caption(rules, record, &item.caption, batch);
            captions::check_length(item.message_id, &caption, false)?;
        }
    }
    let account = task.upload_account_id.unwrap_or(task.account_id);
    if batch.iter().any(|r| needs_primary(r, rules)) {
        let target = Destination {
            publisher,
            account,
            chat_id: task.target_chat_id.as_deref().unwrap_or_default(),
            chat_type: task.target_chat_type.as_deref().unwrap_or_default(),
            rules,
        };
        if !publish_primary(&target, batch, media, journal).await? {
            return Ok(false);
        }
    }
    if batch.iter().any(|r| needs_preview(r, rules)) {
        let mut preview_rules = rules.clone();
        preview_rules.video_send_mode = "video".into();
        preview_rules.image_send_mode = "photo".into();
        let target = Destination {
            publisher,
            account: rules.preview_account_id.unwrap_or(account),
            chat_id: rules
                .preview_target_chat_id
                .as_deref()
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| pipeline_error("预览发布必须设置目标群组"))?,
            chat_type: rules
                .preview_target_chat_type
                .as_deref()
                .unwrap_or_default(),
            rules: &preview_rules,
        };
        return publish_previews(
            &target,
            receipts::Scope::for_task(task),
            batch,
            media,
            journal,
        )
        .await;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{
        cover_canvas_size, process_hashtags, sample_video_timestamps, sanitized_name,
        valid_bot_api_url,
    };

    #[test]
    fn lookahead_is_specific_to_the_main_video_stream_and_keeps_the_old_default() {
        for frames in [None, Some(0), Some(8)] {
            let mut command = super::Command::new("ffmpeg");
            super::main_video_rate_control(&mut command, 23, frames);
            let mut args = command.as_std().get_args();
            assert!(args.by_ref().take(2).eq(["-crf:v:0", "23"]));
            if let Some(n) = frames {
                assert!(args
                    .by_ref()
                    .take(2)
                    .eq(["-rc-lookahead:v:0", &n.to_string()]));
            }
            assert!(args.next().is_none());
        }
    }

    #[test]
    fn optional_nice_preserves_ffmpeg_arguments_and_handles_missing_utility() {
        use std::{num::NonZeroU8, path::Path};
        let source = Path::new("folder with spaces/视频.mp4");
        let build = |nice| super::ffmpeg_input(source, 0.0, NonZeroU8::new(1), nice);
        let direct = build(None);
        let missing = build(Some(Path::new("missing-test-directory/nice")));
        assert_eq!(direct.as_std().get_program(), "ffmpeg");
        assert_eq!(missing.as_std().get_program(), "ffmpeg");
        assert!(direct.as_std().get_args().eq(missing.as_std().get_args()));
        let utility = std::env::current_exe().unwrap();
        let lowered = build(Some(&utility));
        let mut args = lowered.as_std().get_args();
        assert_eq!(lowered.as_std().get_program(), utility.as_os_str());
        assert!(args.by_ref().take(3).eq(["-n", "10", "ffmpeg"]));
        assert!(args.eq(direct.as_std().get_args()));
    }

    #[test]
    fn file_names_cannot_escape_the_media_directory() {
        assert_eq!(sanitized_name("../folder/video.mp4"), "_folder_video.mp4");
        assert_eq!(sanitized_name("  "), "media.bin");
    }

    #[test]
    fn bot_api_url_rejects_embedded_credentials_and_request_parts() {
        assert!(valid_bot_api_url("https://api.telegram.org"));
        assert!(valid_bot_api_url("http://127.0.0.1:8081/bot"));
        assert!(!valid_bot_api_url("javascript:alert(1)"));
        assert!(!valid_bot_api_url("https://user:pass@example.com"));
        assert!(!valid_bot_api_url("https://example.com?redirect=evil"));
        assert!(!valid_bot_api_url("https://example.com/#fragment"));
    }

    #[test]
    fn video_cover_samples_are_segment_midpoints() {
        let samples = sample_video_timestamps(600.0, 6);
        assert_eq!(samples, vec![50.0, 150.0, 250.0, 350.0, 450.0, 550.0]);
        assert!(samples.windows(2).all(|pair| pair[1] > pair[0]));
    }

    #[test]
    fn video_cover_samples_handle_empty_and_short_videos() {
        assert!(sample_video_timestamps(0.0, 4).is_empty());
        assert!(sample_video_timestamps(60.0, 0).is_empty());
        let samples = sample_video_timestamps(1.0, 4);
        assert_eq!(samples.len(), 4);
        assert!(samples.iter().all(|value| *value >= 0.0 && *value < 1.0));
    }

    #[test]
    fn hashtags_are_preserved_by_default() {
        assert_eq!(
            process_hashtags("标题 #xxx #1ddd", "preserve"),
            "标题 #xxx #1ddd"
        );
    }

    #[test]
    fn hashtags_can_be_removed_or_selected() {
        assert_eq!(process_hashtags("标题 #xxx #1ddd", "remove"), "标题  ");
        assert_eq!(process_hashtags("标题 #xxx #1ddd", "only"), "#xxx #1ddd");
    }

    #[test]
    fn hashtag_normalize_keeps_valid_tag_tokens() {
        assert_eq!(
            process_hashtags("标题 ##xxx #1ddd", "normalize"),
            "标题 #xxx #1ddd"
        );
    }

    #[test]
    fn cover_layouts_have_stable_canvas_sizes() {
        assert_eq!(cover_canvas_size("landscape"), Some((1280, 720)));
        assert_eq!(cover_canvas_size("square"), Some((1080, 1080)));
        assert_eq!(cover_canvas_size("portrait"), Some((720, 1280)));
        assert_eq!(cover_canvas_size("original"), None);
    }
}
#[cfg(test)]
mod delivery_tests {
    use super::*;
    use crate::service::tg::test_fixtures::download_record;
    fn filter_task() -> TgDownloadTask {
        let mut task = crate::service::tg::test_fixtures::filter_task();
        task.target_chat_id = Some("-123".into());
        task
    }
    use std::sync::{Arc, Mutex};

    include!("media_pipeline/delivery_cases.rs");
    include!("media_pipeline/tests/attachments.rs");
    include!("media_pipeline/bot_upload_cases.rs");
    include!("media_pipeline/caption_cases.rs");

    #[derive(Default)]
    struct Checkpoints {
        saved: Mutex<Vec<Vec<TgDownloadRecord>>>,
        pause_after: Option<usize>,
    }

    impl Journal for Checkpoints {
        async fn begin(&self, _: &[TgDownloadRecord], _: &[i32], _: u16) -> Result<bool> {
            Ok(self.pause_after != Some(self.saved.lock().unwrap().len()))
        }
        async fn confirm(&self, batch: &[TgDownloadRecord]) -> Result<()> {
            let bytes = serde_json::to_vec(batch)?;
            self.saved
                .lock()
                .unwrap()
                .push(serde_json::from_slice(&bytes)?);
            Ok(())
        }
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "tgdown-delivery-{}-{}",
                std::process::id(),
                PROCESSED_COPY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn image_budget_rejects_large_decode_and_intermediate_before_output() {
        let dir = TempDir::new();
        let source = dir.0.join("source.png");
        let original = dir.0.join("copy.png");
        image::RgbImage::new(1024, 384).save(&source).unwrap();
        assert!(std::fs::metadata(&source).unwrap().len() < 1024 * 1024);
        let err = decode_image(&source, "图片", Some(1 << 20)).unwrap_err();
        assert!(format!("{err}").contains("1 MiB"));
        let image = decode_image(&source, "图片", Some(8 << 20)).unwrap();
        // Both source and target fit separately, but the vertical pass needs 4 MiB.
        assert!(resize_image(image, 300, 256, Some(2 << 20)).is_err());
        let image = decode_image(&source, "封面", None).unwrap();
        let smaller = resize_image(image, 64, 24, Some(2 << 20)).unwrap();
        assert_eq!((smaller.width(), smaller.height()), (64, 24));
        convert_image(&source, &original, 10, "original", 75).unwrap();
        assert_eq!(
            std::fs::read(&original).unwrap(),
            std::fs::read(&source).unwrap()
        );
    }

    #[tokio::test]
    async fn distinct_photos_keep_names_content_and_originals_across_tasks() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.image_format = "png".into();
        let mut batch = vec![];
        let mut originals = vec![];
        for (id, color) in [(1, [240u8, 12, 15]), (2, [10, 225, 20])] {
            let source = dir.0.join(format!("{id}-photo.jpg"));
            image::RgbImage::from_pixel(16, 16, image::Rgb(color))
                .save(&source)
                .unwrap();
            originals.push(std::fs::read(&source).unwrap());
            let mut record = download_record(id, Some(7), "image", vec![]);
            record.original_file_name = "photo.jpg".into();
            record.local_path = Some(source.to_string_lossy().into_owned());
            batch.push(record);
        }
        let journal = Checkpoints::default();
        assert!(process_and_publish(&task, &mut batch, &journal)
            .await
            .unwrap());
        let first = batch[0].processed_path.clone().unwrap();
        let second = batch[1].processed_path.clone().unwrap();
        assert_ne!(first, second);
        assert!(Path::new(&first).ends_with("photo.png"));
        assert!(Path::new(&second).ends_with("photo.png"));
        assert_ne!(
            std::fs::read(&first).unwrap(),
            std::fs::read(&second).unwrap()
        );
        for (index, record) in batch.iter().enumerate() {
            let path = record.local_path.as_deref().unwrap();
            assert_eq!(std::fs::read(path).unwrap(), originals[index]);
            assert_eq!(
                image::open(path).unwrap().to_rgb8(),
                image::open(record.processed_path.as_deref().unwrap())
                    .unwrap()
                    .to_rgb8()
            );
        }
        task.task_id += 1;
        for record in &mut batch {
            record.processed_path = None;
        }
        let processed = prepare_media(&task, &batch).await.unwrap();
        assert_ne!(PathBuf::from(first), processed[0].processed_path);
    }

    type Requests = Arc<Mutex<Vec<(String, String)>>>;
    async fn mock_publisher(
        replies: Vec<String>,
    ) -> (Publisher, Requests, tokio::task::JoinHandle<()>) {
        use axum::{body::Bytes, http::Uri, routing::post, Router};
        let requests = Requests::default();
        let log = requests.clone();
        let replies = Arc::new(Mutex::new(replies.into_iter()));
        let app = Router::new().route(
            "/{bot}/{method}",
            post(move |uri: Uri, body: Bytes| {
                let log = log.clone();
                let replies = replies.clone();
                async move {
                    let method = uri.path().split('/').next_back().unwrap().to_owned();
                    log.lock()
                        .unwrap()
                        .push((method, String::from_utf8_lossy(&body).into_owned()));
                    replies.lock().unwrap().next().unwrap_or_default()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        (
            Publisher::BotApi {
                bot_id: -1,
                client,
                api_url,
                token: "fixture-only".into(),
            },
            requests,
            handle,
        )
    }

    fn reply(id: i32) -> String {
        format!(
            "{}",
            json!({"ok":true,"result":{"message_id":id,"chat":{"id":-123}}})
        )
    }
    fn album(ids: std::ops::Range<i32>) -> String {
        format!(
            "{}",
            json!({"ok":true,"result":ids.map(|id|json!({"message_id":id,"chat":{"id":-123}})).collect::<Vec<_>>()})
        )
    }
    fn file_record(dir: &TempDir, id: i32, kind: &str) -> TgDownloadRecord {
        let mut record = download_record(id, Some(39), kind, vec![]);
        let path = dir.0.join(format!("source-{id}.bin"));
        if kind == "image" {
            image::RgbImage::from_pixel(18, 24, image::Rgb([7u8, 19, 201]))
                .save_with_format(&path, ImageFormat::Jpeg)
                .unwrap();
        } else {
            std::fs::write(&path, b"fixture").unwrap();
        }
        record.local_path = Some(path.to_string_lossy().into_owned());
        record
    }

    #[tokio::test]
    async fn forward_upload_keeps_original_media_and_skips_confirmed_album_members() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "forward".into();
        task.rules.upload_mode = "account".into();
        let mut batch: Vec<_> = (21..24)
            .map(|id| {
                let mut r = file_record(&dir, id, "image");
                r.forward_via_upload = true;
                r.caption = format!("原始说明 {id}");
                r.original_file_name = format!("IMG_{id}.jpg");
                r.size = Some(
                    std::fs::metadata(r.local_path.as_ref().unwrap())
                        .unwrap()
                        .len(),
                );
                r
            })
            .collect();
        batch[0].local_path = None;
        batch[0].published_message_ids = vec![30];
        let media = forward_media(&task, &batch).unwrap();
        assert_eq!(media.len(), 2);
        assert_eq!(media[0].file_name, "IMG_22.jpg");
        assert_eq!(media[1].caption, "原始说明 23");
        assert_eq!(
            std::fs::read(&media[1].processed_path).unwrap(),
            std::fs::read(dir.0.join("source-23.bin")).unwrap()
        );
        let pause = Checkpoints {
            pause_after: Some(0),
            ..Default::default()
        };
        assert!(!process_and_publish(&task, &mut batch, &pause)
            .await
            .unwrap());
        assert!(pause.saved.lock().unwrap().is_empty());
        batch[2].forward_via_upload = false;
        assert!(forward_media(&task, &batch).is_err());
        batch[2].forward_via_upload = true;
        let (publisher, requests, handle) = mock_publisher(vec![album(31..33)]).await;
        let target = Destination {
            publisher: &publisher,
            account: 2,
            chat_id: "-123",
            chat_type: "group",
            rules: &task.rules,
        };
        let journal = Checkpoints::default();
        assert!(publish_primary(&target, &mut batch, &media, &journal)
            .await
            .unwrap());
        assert_eq!(journal.saved.lock().unwrap().len(), 1);
        assert_eq!(requests.lock().unwrap().len(), 1);
        assert_eq!(requests.lock().unwrap()[0].0, "sendMediaGroup");
        assert_eq!(batch[0].published_message_ids, [30]);
        assert_eq!(batch[1].published_message_ids, [31]);
        assert_eq!(batch[2].published_message_ids, [32]);
        assert!(forward_media(&task, &batch).unwrap().is_empty());
        assert!(process_and_publish(&task, &mut batch, &journal)
            .await
            .unwrap());
        assert_eq!(journal.saved.lock().unwrap().len(), 1);
        handle.abort();
    }

    #[tokio::test]
    async fn retried_forward_album_clears_old_sending_flags_only_on_complete_receipts() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "forward".into();
        task.rules.upload_mode = "account".into();
        // The fixture is seven arbitrary bytes. Exercise delivery bookkeeping
        // on a document album without claiming those bytes are playable video.
        task.rules.video_send_mode = "document".into();
        let mut batch: Vec<_> = (1..=5)
            .map(|id| {
                let mut r = file_record(&dir, id, "video");
                r.forward_via_upload = true;
                r.publish_in_progress = true;
                r.error = Some("FILE_PART_MISSING".into());
                r
            })
            .collect();
        let media = forward_media(&task, &batch).unwrap();
        let (publisher, requests, handle) =
            mock_publisher(vec![album(101..105), album(101..106)]).await;
        let target = Destination {
            publisher: &publisher,
            account: 2,
            chat_id: "-123",
            chat_type: "group",
            rules: &task.rules,
        };
        let journal = Checkpoints::default();
        assert!(publish_primary(&target, &mut batch, &media, &journal)
            .await
            .is_err());
        assert!(journal.saved.lock().unwrap().is_empty());
        assert!(batch
            .iter()
            .all(|r| r.publish_in_progress && r.published_message_ids.is_empty()));
        assert!(publish_primary(&target, &mut batch, &media, &journal)
            .await
            .unwrap());
        for (index, record) in batch.iter().enumerate() {
            assert_eq!(record.published_message_ids, [101 + index as i32]);
            assert!(!record.publish_in_progress);
            assert!(record.error.is_none());
        }
        let mut recovered = journal.saved.lock().unwrap()[0].clone();
        assert_eq!(recovered, batch);
        assert!(process_and_publish(&task, &mut recovered, &journal)
            .await
            .unwrap());
        assert_eq!(requests.lock().unwrap().len(), 2);
        handle.abort();
    }

    #[tokio::test]
    async fn wrong_attachment_path_stops_album_before_any_publish_checkpoint() {
        use crate::model::tg::args::atg_download::TgMediaIdentity;
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "album".into();
        let first = file_record(&dir, 21, "file");
        let mut second = file_record(&dir, 22, "file");
        second.source_media = Some(TgMediaIdentity::Document(42));
        second.size = Some(7);
        let mut batch = [first, second];
        let journal = Checkpoints::default();
        let err = prepare_media(&task, &batch).await.unwrap_err();
        assert!(format!("{err}").contains("消息 22 的原件路径"));
        let err = process_and_publish(&task, &mut batch, &journal)
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("消息 22 的原件路径"));
        assert!(journal.saved.lock().unwrap().is_empty());
        assert!(batch
            .iter()
            .all(|r| r.published_message_ids.is_empty() && !r.publish_in_progress));
    }

    #[tokio::test]
    async fn processed_copy_accepts_full_length_names_and_long_multibyte_templates() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "individual".into();
        let mut record = file_record(&dir, 17, "video");
        record.original_file_name = format!("{}.mp4", "x".repeat(251));
        let batch = [record];
        let full = prepare_media(&task, &batch).await.unwrap().remove(0);
        assert_eq!(full.file_name, batch[0].original_file_name);
        assert_eq!(full.file_name.len(), 255);
        assert_eq!(std::fs::read(&full.processed_path).unwrap(), b"fixture");
        task.rules.filename_mode = "template".into();
        task.rules.filename_template = format!("{}-{{original_filename}}", "电影🎬".repeat(30));
        let long = prepare_media(&task, &batch).await.unwrap().remove(0);
        assert!(long.file_name.starts_with("电影🎬"));
        assert!(long.file_name.len() <= 255 && long.file_name.ends_with(".mp4"));
        std::fs::write(&long.processed_path, b"old copy").unwrap();
        let retry = prepare_media(&task, &batch).await.unwrap().remove(0);
        assert_eq!(long.processed_path, retry.processed_path);
        assert_eq!(std::fs::read(&retry.processed_path).unwrap(), b"fixture");
        assert_eq!(
            std::fs::read_dir(retry.processed_path.parent().unwrap())
                .unwrap()
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn legacy_rewrite_never_modifies_attachments_even_on_retry() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.checksum_mode = "sha256".into();
        task.rules.checksum_rewrite = true;
        let mut batch = [file_record(&dir, 42, "file")];
        let source = PathBuf::from(batch[0].local_path.as_ref().unwrap());
        let media = prepare_media(&task, &batch).await.unwrap();
        let destination = &media[0].processed_path;
        let first = std::fs::read(destination).unwrap();
        record_prepared(&mut batch, &media, &task.rules).unwrap();
        assert!(valid_local_copy(&task, &batch[0], &batch, &source, true).unwrap());
        std::fs::write(destination, vec![0; first.len()]).unwrap();
        assert!(!valid_local_copy(&task, &batch[0], &batch, &source, true).unwrap());
        batch[0].processed_path = None;
        prepare_media(&task, &batch).await.unwrap();
        let second = std::fs::read(destination).unwrap();
        assert_eq!(std::fs::read(source).unwrap(), b"fixture");
        assert_eq!(first, second);
        assert_eq!(second, b"fixture");
        assert_eq!(
            batch[0].checksum,
            Some(hex::encode(Sha256::digest(b"fixture")))
        );
    }

    #[tokio::test]
    async fn copy_and_checksum_include_the_last_partial_buffer() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.checksum_mode = "sha256".into();
        let record = file_record(&dir, 91, "file");
        let bytes: Vec<u8> = (0..(3 * 65536 + 13)).map(|i| (i % 251) as u8).collect();
        std::fs::write(record.local_path.as_ref().unwrap(), &bytes).unwrap();
        let media = prepare_media(&task, &[record]).await.unwrap();
        assert_eq!(media[0].checksum, Some(hex::encode(Sha256::digest(&bytes))));
        assert_eq!(std::fs::read(&media[0].processed_path).unwrap(), bytes);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn task_list_responds_while_media_work_is_blocked() {
        use axum::response::IntoResponse;
        let (started, ready) = tokio::sync::oneshot::channel();
        let (resume, wait) = std::sync::mpsc::channel();
        let job = tokio::spawn(media_io(move || {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        }));
        ready.await.unwrap();
        let response = crate::service::tg::stg_download::task_list(
            crate::common::validatedquery::VQuery(Default::default()),
        )
        .await
        .into_response();
        assert!(response.status().is_success());
        resume.send(()).unwrap();
        job.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn pause_after_first_send_prevents_next_request_and_resume_skips_first() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "individual".into();
        let mut batch = vec![file_record(&dir, 1, "file"), file_record(&dir, 2, "file")];
        let media = prepare_media(&task, &batch).await.unwrap();
        let (publisher, requests, handle) = mock_publisher(vec![reply(77), reply(78)]).await;
        let mut journal = Checkpoints {
            pause_after: Some(1),
            ..Default::default()
        };
        assert!(
            !publish_prepared(&task, &publisher, &mut batch, &media, &journal)
                .await
                .unwrap()
        );
        assert_eq!(requests.lock().unwrap().len(), 1);
        let mut restored = journal.saved.lock().unwrap()[0].clone();
        assert_eq!(restored[0].published_message_ids, [77]);
        assert!(restored[1].published_message_ids.is_empty());
        journal.pause_after = None;
        assert!(
            publish_prepared(&task, &publisher, &mut restored, &media, &journal)
                .await
                .unwrap()
        );
        assert_eq!(requests.lock().unwrap().len(), 2);
        assert_eq!(restored[1].published_message_ids, [78]);
        handle.abort();
    }
    #[tokio::test]
    async fn resume_keeps_album_positions_after_confirmed_file_was_cleaned() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "album".into();
        task.rules.filename_mode = "template".into();
        task.rules.filename_template = "item-{index}.bin".into();
        task.rules.caption_mode = "template".into();
        task.rules.caption_template = "position-{index}-{original_caption}".into();
        let mut batch = vec![file_record(&dir, 11, "file"), file_record(&dir, 19, "file")];
        batch[0].published_message_ids.push(777);
        batch[0].publish_root_message_id = Some(777);
        batch[0].checksum = Some("previous".into());
        batch[1].caption = "second".into();
        std::fs::remove_file(batch[0].local_path.take().unwrap()).unwrap();
        let journal = Checkpoints::default();
        journal.confirm(&batch).await.unwrap();
        let mut restored = journal.saved.lock().unwrap()[0].clone();
        let (publisher, requests, handle) = mock_publisher(vec![reply(778)]).await;
        let media = prepare_media(&task, &restored).await.unwrap();
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].message_id, 19);
        assert_eq!(media[0].file_name, "item-2.bin");
        assert_eq!(media[0].caption, "position-2-second");
        assert!(
            publish_prepared(&task, &publisher, &mut restored, &media, &journal)
                .await
                .unwrap()
        );
        let saved = journal.saved.lock().unwrap().last().unwrap().clone();
        assert_eq!(saved[0].published_message_ids, [777]);
        assert_eq!(saved[0].checksum.as_deref(), Some("previous"));
        assert!(saved[0].processed_path.is_none());
        assert_eq!(saved[1].published_message_ids, [778]);
        let processed = Path::new(saved[1].processed_path.as_deref().unwrap());
        assert!(processed.ends_with("19/item-2.bin"));
        {
            let log = requests.lock().unwrap();
            assert_eq!(log.len(), 1);
            assert_eq!(log[0].0, "sendDocument");
            assert!(log[0].1.contains("item-2.bin") && log[0].1.contains("position-2-second"));
            assert!(log[0].1.contains("777"));
        }
        std::fs::remove_file(batch[1].local_path.as_deref().unwrap()).unwrap();
        assert!(process_and_publish(&task, &mut batch, &journal)
            .await
            .is_err());
        assert_eq!(batch[0].published_message_ids, [777]);
        assert!(batch[1].published_message_ids.is_empty());
        assert_eq!(requests.lock().unwrap().len(), 1);
        handle.abort();
    }

    #[tokio::test]
    async fn partial_album_never_creates_shifted_receipts() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "album".into();
        let mut batch = vec![file_record(&dir, 1, "file"), file_record(&dir, 2, "file")];
        let media = prepare_media(&task, &batch).await.unwrap();
        let (publisher, requests, handle) =
            mock_publisher(vec![album(1..2), "invalid".to_owned()]).await;
        let journal = Checkpoints::default();
        for _ in 0..2 {
            let error = publish_prepared(&task, &publisher, &mut batch, &media, &journal)
                .await
                .unwrap_err();
            assert!(!format!("{error}").contains("fixture-only"));
            assert!(journal.saved.lock().unwrap().is_empty());
            assert!(batch.iter().all(|r| r.published_message_ids.is_empty()));
        }
        assert_eq!(requests.lock().unwrap().len(), 2);
        handle.abort();
    }

    #[tokio::test]
    async fn cover_resume_rebuilds_original_order_and_only_sends_last_two_images() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "cover_reply".into();
        task.rules.cover_source = "original".into();
        task.rules.cover_layout = "original".into();
        task.rules.cover_count = 12;
        // Synthetic input large enough to force two Bot API media groups.
        let mut batch: Vec<_> = (1..=12)
            .map(|id| {
                let mut record = file_record(&dir, id, "image");
                record.original_file_name = format!("cover-{id:02}.jpg");
                record
            })
            .collect();
        let (publisher, requests, handle) =
            mock_publisher(vec![album(501..511), album(511..513)]).await;
        let paused = Checkpoints {
            pause_after: Some(1),
            ..Default::default()
        };
        let media = prepare_media(&task, &batch).await.unwrap();
        assert!(
            !publish_prepared(&task, &publisher, &mut batch, &media, &paused)
                .await
                .unwrap()
        );
        let mut restored = paused.saved.lock().unwrap().last().unwrap().clone();
        assert_eq!(restored.len(), 12);
        for record in &restored {
            assert_eq!(record.publish_root_message_id, Some(501));
            assert_eq!(record.cover_frames_sent, 10);
            assert!(!record.cover_published);
            assert_eq!(record.cover_image_confirmed, record.message_id <= 10);
            if record.cover_image_confirmed {
                assert_eq!(record.published_message_ids, [500 + record.message_id]);
            } else {
                assert!(record.published_message_ids.is_empty());
            }
        }

        let resumed = Checkpoints::default();
        let media = prepare_media(&task, &restored).await.unwrap();
        assert!(
            publish_prepared(&task, &publisher, &mut restored, &media, &resumed)
                .await
                .unwrap()
        );
        let saved = resumed.saved.lock().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].len(), 12);
        for record in &saved[0] {
            assert!(record.cover_image_confirmed && record.cover_published);
            assert_eq!(record.cover_frames_sent, 12);
            assert_eq!(record.publish_root_message_id, Some(501));
            assert_eq!(record.published_message_ids, [500 + record.message_id]);
        }
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests
            .iter()
            .all(|(method, _)| method == "sendMediaGroup"));
        assert!(!requests[0].1.contains("reply_to_message_id"));
        assert!(requests[1]
            .1
            .contains("name=\"reply_to_message_id\"\r\n\r\n501\r\n"));
        for id in 1..=12 {
            let name = format!("cover-{id:02}.jpg");
            assert_eq!(requests[0].1.contains(&name), id <= 10);
            assert_eq!(requests[1].1.contains(&name), id > 10);
        }
        handle.abort();
    }

    #[tokio::test]
    async fn cover_receipts_survive_a_later_video_failure() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.cover_layout = "original".into();
        task.rules.publish_mode = "cover_reply".into();
        let mut batch = vec![
            file_record(&dir, 1, "image"),
            file_record(&dir, 2, "video"),
            file_record(&dir, 3, "image"),
        ];
        let media = prepare_media(&task, &batch).await.unwrap();
        task.rules.video_send_mode = "document".into();
        let (publisher, requests, handle) =
            mock_publisher(vec![album(8..10), reply(0), reply(11)]).await;
        let journal = Checkpoints::default();
        assert!(
            publish_prepared(&task, &publisher, &mut batch, &media, &journal)
                .await
                .is_err()
        );
        let mut restored = journal.saved.lock().unwrap().last().unwrap().clone();
        assert!(restored
            .iter()
            .all(|r| r.cover_published && r.publish_root_message_id == Some(8)));
        assert_eq!(restored[0].published_message_ids, [8]);
        assert_eq!(restored[2].published_message_ids, [9]);
        assert!(restored[0].cover_image_confirmed && restored[2].cover_image_confirmed);
        assert!(restored[1].published_message_ids.is_empty());
        assert!(
            publish_prepared(&task, &publisher, &mut restored, &media, &journal)
                .await
                .unwrap()
        );
        assert_eq!(restored[1].published_message_ids, [11]);
        assert_eq!(
            requests
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.0.as_str())
                .collect::<Vec<_>>(),
            ["sendMediaGroup", "sendDocument", "sendDocument"]
        );
        handle.abort();
    }

    #[tokio::test]
    async fn cover_selection_only_confirms_images_actually_sent() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.cover_layout = "original".into();
        task.rules.publish_mode = "cover_reply".into();
        task.rules.cover_count = 1;
        let mut batch = vec![
            file_record(&dir, 1, "file"),
            file_record(&dir, 2, "image"),
            file_record(&dir, 3, "image"),
        ];
        let media = prepare_media(&task, &batch).await.unwrap();
        let (publisher, requests, handle) = mock_publisher(vec![reply(92), reply(93)]).await;
        let journal = Checkpoints::default();
        assert!(
            publish_prepared(&task, &publisher, &mut batch, &media, &journal)
                .await
                .unwrap()
        );
        assert_eq!(batch[1].published_message_ids, [92]);
        assert!(batch[1].cover_image_confirmed);
        for i in [0, 2] {
            assert!(!batch[i].cover_image_confirmed);
            assert!(batch[i].published_message_ids.is_empty());
            assert!(!needs_primary(&batch[i], &task.rules));
        }
        task.rules.cover_source = "none".into();
        let mut caption_only = vec![file_record(&dir, 4, "image")];
        caption_only[0].caption = "title".into();
        let media = prepare_media(&task, &caption_only).await.unwrap();
        assert!(
            publish_prepared(&task, &publisher, &mut caption_only, &media, &journal)
                .await
                .unwrap()
        );
        assert!(caption_only[0].published_message_ids.is_empty());
        assert!(!caption_only[0].cover_image_confirmed);
        assert_eq!(caption_only[0].publish_root_message_id, Some(93));
        assert_eq!(requests.lock().unwrap().len(), 2);
        handle.abort();
    }

    #[tokio::test]
    async fn failed_cover_render_never_replaces_the_previous_file() {
        let dir = TempDir::new();
        let path = dir.0.join("cover.jpg");
        let temporary = path.with_extension("part.jpg");
        std::fs::write(&path, b"previous").unwrap();
        let result = write_cover(&path, |part| {
            std::fs::write(part, b"partial")?;
            Err(pipeline_error("interrupted"))
        })
        .await;
        assert!(result.is_err());
        assert!(!temporary.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"previous");
        write_cover(&path, |part| Ok(std::fs::write(part, b"new")?))
            .await
            .unwrap();
        assert!(!temporary.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[tokio::test]
    #[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
    async fn real_portrait_cover_uses_three_timestamps_and_rebuilds_interrupted_outputs() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "cover_reply".into();
        task.rules.cover_source = "video".into();
        task.rules.cover_layout = "landscape".into();
        task.rules.cover_count = 1;
        let mut record = file_record(&dir, 7, "video");
        record.original_file_name = "sample.mp4".into();
        let video = dir.0.join("portrait.mp4");
        let segments = concat!(
            "color=red:s=64x96:r=12:d=1[r];",
            "color=lime:s=64x96:r=12:d=1[g];",
            "color=blue:s=64x96:r=12:d=1[b];",
            "[r][g][b]concat=n=3:v=1:a=0"
        );
        assert!(Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                segments,
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-y"
            ])
            .arg(&video)
            .status()
            .await
            .unwrap()
            .success());
        record.local_path = Some(video.to_string_lossy().into_owned());
        let media = prepare_media(&task, &[record]).await.unwrap();
        for attempt in 0..2 {
            let video_path = &media[0].processed_path;
            let generated = vec![
                covers::frame(video_path, 7, 1, ""),
                covers::frame(video_path, 7, 1, "-left"),
                covers::frame(video_path, 7, 1, "-right"),
                covers::collage(video_path, 7, 1),
            ];
            let covers = prepare_covers(&media, &task.rules).await.unwrap();
            assert_eq!(covers.len(), 1);
            let canvas = image::open(&covers[0].processed_path).unwrap().into_rgb8();
            assert_eq!(canvas.dimensions(), (1280, 720));
            let colors = [213, 640, 1066].map(|x| canvas.get_pixel(x, 360).0);
            eprintln!("portrait cover attempt {attempt}, RGB = {colors:?}");
            for (channel, pixel) in colors.iter().enumerate() {
                assert!(pixel[channel] > 200, "attempt {attempt}, RGB = {colors:?}");
            }
            assert!(generated.contains(&covers[0].processed_path));
            assert!(!generated.contains(&media[0].processed_path));
            if attempt == 0 {
                for path in generated {
                    std::fs::write(path, b"partial").unwrap();
                }
            } else {
                remove_generated(generated).await;
                assert!(!covers[0].processed_path.exists());
            }
        }
        // For a regular cover the video contributes just its middle frame.
        task.rules.cover_layout = "square".into();
        let square = prepare_covers(&media, &task.rules).await.unwrap();
        let canvas = image::open(&square[0].processed_path).unwrap().into_rgb8();
        assert_eq!(canvas.dimensions(), (1080, 1080));
        assert!(canvas.get_pixel(540, 540).0[1] > 200);
        let frame = covers::frame(&media[0].processed_path, 7, 1, "");
        assert_eq!(
            square[0].processed_path,
            covers::normalized(&frame, "square", 1)
        );
        assert!(frame.is_file());
        remove_generated(vec![frame, square[0].processed_path.clone()]).await;
        assert_eq!(
            std::fs::read(&video).unwrap(),
            std::fs::read(&media[0].processed_path).unwrap()
        );
    }

    #[tokio::test]
    #[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
    async fn real_preview_upload_resumes_only_unconfirmed_frames() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.video_mode = "transcode".into();
        task.rules.video_width = 96;
        task.rules.publish_mode = "individual".into();
        task.rules.preview_enabled = true;
        task.rules.preview_target_chat_id = Some("-12345".into());
        task.rules.preview_target_chat_type = Some("group".into());
        task.rules.preview_frame_count = 12;
        task.rules.preview_duration_secs = 1;
        let mut batch = vec![file_record(&dir, 1, "video")];
        let source = dir.0.join("source.mp4");
        assert!(Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=blue:s=128x96:r=30:d=3",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-y"
            ])
            .arg(&source)
            .status()
            .await
            .unwrap()
            .success());
        batch[0].local_path = Some(source.to_string_lossy().into_owned());
        batch[0].original_file_name = "source.mp4".into();
        let media = prepare_media(&task, &batch).await.unwrap();
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height",
                "-of",
                "csv=p=0",
            ])
            .arg(&media[0].processed_path)
            .output()
            .await
            .unwrap();
        assert!(probe.status.success());
        assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "96,72");
        let (publisher, requests, handle) = mock_publisher(vec![
            reply(501),
            reply(502).replace("-123", "-12345"),
            album(510..520).replace("-123", "-12345"),
            "invalid".into(),
            album(520..522).replace("-123", "-12345"),
            reply(600).replace("-123", "-12345"),
        ])
        .await;
        let journal = Checkpoints::default();
        let failure = publish_prepared(&task, &publisher, &mut batch, &media, &journal)
            .await
            .unwrap_err();
        assert!(format!("{failure}").contains("响应解析失败"), "{failure}");
        let mut restored = journal.saved.lock().unwrap().last().unwrap().clone();
        assert_eq!(restored[0].published_message_ids, [501]);
        assert_eq!(restored[0].preview_root_message_id, Some(502));
        assert_eq!(restored[0].preview_frames_sent, 10);
        assert!(!restored[0].preview_published);
        let processed = &media[0].processed_path;
        let clip = preview_video_path(processed, 1);
        let first = preview_frame_path(processed, 1, 0);
        let next = preview_frame_path(processed, 1, 10);
        assert!(!clip.exists() && !first.exists());
        assert!(next.is_file());
        // Simulate a legacy run with old clip and incomplete frame files.
        std::fs::write(&clip, b"old").unwrap();
        std::fs::write(&next, b"truncated").unwrap();
        let frames = extract_preview_frames(processed, 1, &task.rules, 10)
            .await
            .unwrap();
        assert_eq!(frames.len(), 2);
        assert!(!first.exists());
        assert!(image::open(&next).is_ok());
        assert!(extract_preview_frames(processed, 1, &task.rules, 13)
            .await
            .is_err());
        assert!(
            publish_prepared(&task, &publisher, &mut restored, &media, &journal)
                .await
                .unwrap()
        );
        assert_eq!(restored[0].preview_frames_sent, 12);
        assert!(restored[0].preview_published);
        assert!(source.is_file() && processed.is_file());
        assert_eq!(
            std::fs::read_dir(processed.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
        {
            let log = requests.lock().unwrap();
            assert_eq!(
                log.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                [
                    "sendVideo",
                    "sendVideo",
                    "sendMediaGroup",
                    "sendMediaGroup",
                    "sendMediaGroup"
                ]
            );
            assert!(
                log[4].1.contains("-12345")
                    && log[4].1.contains("502")
                    && log[4].1.contains("frame-11.jpg")
            );
            assert!(!log[4].1.contains("frame-1.jpg"));
        }
        task.rules.publish_mode = "none".into();
        task.rules.preview_frame_count = 0;
        let mut preview_only = vec![file_record(&dir, 1, "video")];
        assert!(
            publish_prepared(&task, &publisher, &mut preview_only, &media, &journal)
                .await
                .unwrap()
        );
        assert_eq!(preview_only[0].preview_root_message_id, Some(600));
        assert!(
            preview_only[0].published_message_ids.is_empty() && preview_only[0].preview_published
        );
        assert_eq!(requests.lock().unwrap().len(), 6);
        handle.abort();
    }
}
