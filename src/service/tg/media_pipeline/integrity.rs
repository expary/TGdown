//! Local attachment checks. Run before admitting a send to the delivery journal.
//! A digest of a corrupt download alone cannot establish that it is playable.
use super::{ffmpeg, media_io, pipeline_error, PreparedMedia};
use crate::common::error::Result;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Stdio;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

fn suffix(name: &str) -> &str {
    Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

use super::attachment_mime;

// Prefer unambiguous signatures over a placeholder or a stale extension. Do
// not rename every ZIP-based document (.docx, .epub, ...) as a .zip archive.
pub(super) fn original_extension<'a>(
    path: &Path,
    name: &'a str,
    kind: &str,
) -> Result<Option<&'a str>> {
    let mut header = [0u8; 4096];
    let n = File::open(path)?.read(&mut header)?;
    let bytes = &header[..n];
    let ext = suffix(name);
    let placeholder = ext.is_empty() || ext.eq_ignore_ascii_case("bin");
    let detected = match bytes {
        [0xff, 0xd8, 0xff, ..] => "jpg",
        b if b.starts_with(b"\x89PNG\r\n\x1a\n") => "png",
        b if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") => "gif",
        b if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") => "webp",
        b if b.starts_with(b"BM") && kind == "image" => "bmp",
        b if b.starts_with(b"%PDF-") => "pdf",
        b if placeholder && (b.starts_with(b"PK\x03\x04") || b.starts_with(b"PK\x05\x06")) => "zip",
        b if placeholder && b.starts_with(b"ID3") => "mp3",
        b if b.starts_with(b"fLaC") => "flac",
        b if b.starts_with(b"\x1f\x8b") && kind == "sticker" => "tgs",
        b if b.starts_with(b"\x1a\x45\xdf\xa3")
            && b.windows(7).any(|s| s == b"\x42\x82\x84webm") =>
        {
            "webm"
        }
        b if b.starts_with(b"\x1a\x45\xdf\xa3") && kind == "video" => "mkv",
        b if b.get(4..8) == Some(b"ftyp") => match b.get(8..12) {
            Some(b"avif" | b"avis") => "avif",
            Some(b"heic" | b"heix" | b"hevc" | b"hevx") => "heic",
            Some(b"qt  ") => "mov",
            Some(b"M4A " | b"M4B ") if placeholder => "m4a",
            Some(b"isom" | b"iso2" | b"mp41" | b"mp42" | b"avc1") if placeholder => "mp4",
            Some(v) if v.starts_with(b"3gp") => "3gp",
            Some(v) if v.starts_with(b"3g2") => "3g2",
            _ if kind == "video" => "mp4",
            _ => ext,
        },
        b if kind == "video"
            && b.first() == Some(&0x47)
            && b.get(188) == Some(&0x47)
            && b.get(376) == Some(&0x47) =>
        {
            "ts"
        }
        _ => ext,
    };
    Ok((!detected.is_empty()
        && detected.len() <= 32
        && detected
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-')))
    .then_some(detected))
}

// FFmpeg may report a damaged frame at loglevel error and still exit 0.
// Read only one bounded diagnostic. Dropping the child also stops a cancelled job.
pub(super) async fn checked_ffmpeg(command: &mut Command, label: &str) -> Result<()> {
    let _permit = super::local::permit().await?;
    super::local::until_paused(async {
        let mut child = command
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| pipeline_error(format!("无法启动 ffmpeg {label}，已保留原件: {e}")))?;
        let mut err = child
            .stderr
            .take()
            .ok_or_else(|| pipeline_error("无法读取 ffmpeg 诊断"))?;
        let mut detail = [0; 1024];
        let count = err.read(&mut detail).await?;
        if count != 0 {
            let _ = child.kill().await;
            let msg = String::from_utf8_lossy(&detail[..count]);
            return Err(pipeline_error(format!(
                "{label}失败，已保留原件: {}",
                msg.trim()
            )));
        }
        if !child.wait().await?.success() {
            return Err(pipeline_error(format!(
                "{label}失败，已保留原件，请检查文件完整性"
            )));
        }
        Ok(())
    })
    .await
}

pub(super) async fn decode_streams(path: &Path, video: bool) -> Result<()> {
    let mut cmd = ffmpeg(path);
    cmd.args(["-xerror", "-abort_on", "empty_output_stream"]);
    if video {
        cmd.args(["-map", "0:V:0", "-map", "0:a?"]);
    } else {
        cmd.args(["-map", "0:a"]);
    }
    cmd.args(["-f", "null", "-"]);
    checked_ffmpeg(
        &mut cmd,
        if video {
            "视频解码校验"
        } else {
            "音频解码校验"
        },
    )
    .await
}

// OGG can contain video even when its filename maps to audio/ogg. Inspect the
// actual streams, including for document uploads, before requiring an audio track.
async fn ogg_has_video(path: &Path) -> Result<bool> {
    let output = super::local::timed_output(
        super::ffprobe()
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-select_streams",
                "V:0",
                "-show_entries",
                "stream=index",
                "-of",
                "json",
                "-i",
            ])
            .arg(path),
        "读取 OGG 轨道超时，已保留原件",
    )
    .await
    .map_err(|e| pipeline_error(format!("无法读取 OGG 媒体轨道，已保留原件: {e}")))?;
    if !output.status.success() {
        return Err(pipeline_error("无法读取 OGG 媒体轨道，已保留原件"));
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| pipeline_error("无法解析 OGG 媒体轨道，已保留原件"))?;
    let streams = value["streams"]
        .as_array()
        .ok_or_else(|| pipeline_error("OGG 缺少媒体轨道信息，已保留原件"))?;
    Ok(!streams.is_empty())
}

// Bound the scan for the terminal marker while allowing small trailing metadata.
pub(super) fn has_trailer(path: &Path, end: &[u8]) -> Result<bool> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut tail = [0; 4096];
    let count = size.min(tail.len() as u64) as usize;
    file.seek(SeekFrom::End(-(count as i64)))?;
    file.read_exact(&mut tail[..count])?;
    Ok(tail[..count].windows(end.len()).any(|s| s == end))
}

// A WebP decoder may accept earlier animation frames and silently ignore a
// malformed final chunk. Validate the RIFF boundaries without buffering data.
pub(super) fn check_webp(path: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut header = [0u8; 8];
    file.read_exact(&mut header)?;
    let end = 8 + u64::from(u32::from_le_bytes(header[4..].try_into().unwrap()));
    let invalid = || pipeline_error("WebP 数据块长度无效，已保留原件");
    if end > size || end < 20 {
        return Err(invalid());
    }
    let mut pos = 12;
    while pos < end {
        if end - pos < 8 {
            return Err(invalid());
        }
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut header)?;
        if !header[..4].iter().all(|c| (32..=126).contains(c)) {
            return Err(invalid());
        }
        let n = u64::from(u32::from_le_bytes(header[4..].try_into().unwrap()));
        pos += 8 + n + (n & 1);
        if pos > end {
            return Err(invalid());
        }
    }
    Ok(())
}

// The built-in image codecs cannot reliably flatten HEIF item collections.
// Check the top-level ISO BMFF boxes and retain these images as documents.
fn check_heif(path: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let end = file.metadata()?.len();
    let invalid = || pipeline_error("HEIF/AVIF 容器不完整，已保留原件");
    let mut meta = false;
    let mut pos = 0;
    while pos < end {
        if end - pos < 8 {
            return Err(invalid());
        }
        file.seek(SeekFrom::Start(pos))?;
        let mut header = [0; 8];
        file.read_exact(&mut header)?;
        let (len, min) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            0 => (end - pos, 8),
            1 => {
                let mut b = [0; 8];
                file.read_exact(&mut b)?;
                (u64::from_be_bytes(b), 16)
            }
            n => (u64::from(n), 8),
        };
        if len < min || len > end - pos || (pos == 0 && &header[4..] != b"ftyp") {
            return Err(invalid());
        }
        meta |= matches!(&header[4..], b"meta" | b"moov") && len > min;
        pos += len;
    }
    if !meta {
        return Err(invalid());
    }
    Ok(())
}

// Some MP3 decoders silently accept missing final frames. A Xing/Info byte
// count, when present in the first MPEG Layer III frame, excludes ID3v2.
fn check_mp3(path: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut tag = [0u8; 10];
    file.read_exact(&mut tag)?;
    let offset = if tag.starts_with(b"ID3") && tag[6..].iter().all(|b| *b < 128) {
        10 + tag[6..].iter().fold(0u64, |n, &b| (n << 7) | u64::from(b))
    } else {
        0
    };
    file.seek(SeekFrom::Start(offset))?;
    let mut frame = [0u8; 64];
    let n = file.read(&mut frame)?;
    if n < 4 || frame[0] != 0xff || frame[1] & 0xe6 != 0xe2 {
        return Ok(());
    }
    let mpeg1 = frame[1] & 0x18 == 0x18;
    let mono = frame[3] & 0xc0 == 0xc0;
    let pos = 4 + match (mpeg1, mono) {
        (true, false) => 32,
        (false, true) => 9,
        _ => 17,
    };
    if n >= pos + 16 && matches!(&frame[pos..pos + 4], b"Xing" | b"Info") && frame[pos + 7] & 2 != 0
    {
        let start = pos + 8 + if frame[pos + 7] & 1 != 0 { 4 } else { 0 };
        let declared = u32::from_be_bytes(frame[start..start + 4].try_into().unwrap());
        if offset + u64::from(declared) > size {
            return Err(pipeline_error("MP3 长度小于音频头声明的长度，已保留原件"));
        }
    }
    Ok(())
}

fn check_zip(path: &Path) -> Result<()> {
    // Read entries into a sink to verify their CRC. Never extract archive paths.
    // Bound the total decompressed bytes and leave encrypted entries untouched.
    const LIMIT: u64 = 256 << 20;
    let file = File::open(path)?;
    let invalid = || pipeline_error("ZIP 目录、长度或 CRC 校验失败，已保留原件");
    let mut archive = zip::ZipArchive::new(file).map_err(|_| invalid())?;
    let mut remaining = LIMIT;
    for i in 0..archive.len() {
        let meta = archive.by_index_raw(i).map_err(|_| invalid())?;
        let size = meta.size();
        if meta.encrypted()
            || size > remaining
            || !matches!(
                meta.compression(),
                zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
            )
        {
            tracing::info!(
                index = i,
                "ZIP 条目已加密、超过校验预算或压缩算法不支持，仅核对目录"
            );
            continue;
        }
        drop(meta);
        let entry = archive.by_index(i).map_err(|_| invalid())?;
        if io::copy(&mut entry.take(size + 1), &mut io::sink()).map_err(|_| invalid())? != size {
            return Err(invalid());
        }
        remaining -= size;
    }
    Ok(())
}

fn check_tgs(path: &Path) -> Result<()> {
    let invalid = || pipeline_error("TGS 动画解压或内容校验失败，已保留原件");
    let mut bytes = Vec::new();
    flate2::read::MultiGzDecoder::new(File::open(path)?)
        .take((8 << 20) + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > 8 << 20
        || !serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|v| v.is_object())
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn before_send(item: &PreparedMedia) -> Result<()> {
    let path = item.processed_path.clone();
    let algorithm = item.checksum_algorithm.clone();
    let checksum = item.checksum.clone();
    let ext = suffix(&item.file_name).to_ascii_lowercase();
    let audio = attachment_mime(&item.file_name).starts_with("audio/");
    let ogg = matches!(ext.as_str(), "ogg" | "oga");
    media_io(move || {
        if let Some(algorithm) = algorithm {
            if super::calculate_checksum(&path, &algorithm)? != checksum {
                return Err(pipeline_error(
                    "待发文件校验和发生变化，已停止发送并保留原件",
                ));
            }
        }
        match ext.as_str() {
            "zip" => check_zip(&path),
            "pdf" if !has_trailer(&path, b"%%EOF")? => {
                Err(pipeline_error("PDF 缺少结束标志，已保留原件"))
            }
            "heif" | "heic" | "avif" => check_heif(&path),
            "tgs" => check_tgs(&path),
            "mp3" => check_mp3(&path),
            _ => Ok(()),
        }
    })
    .await?;
    if audio {
        let video = ogg && ogg_has_video(&item.processed_path).await?;
        decode_streams(&item.processed_path, video).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "integrity_tests.rs"]
mod tests;
