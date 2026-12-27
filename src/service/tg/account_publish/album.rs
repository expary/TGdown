//! Resolve each upload into an album reference while the file parts are fresh.
//! This module never sends a message or retries a publish operation.

use super::{
    account_error, effective_send_mode, upload_item_file, AccountUploadItem, ItemUpload,
    TransferScope, Video, PART_BYTES,
};
use crate::common::error::{Error, Result};
use crate::service::tg::media_pipeline::video::Posters;
use grammers_client::{
    media::{InputVideo, Media, Uploaded},
    Client,
};
use grammers_mtsender::InvocationError;
use grammers_session::types::PeerRef;
use grammers_tl_types::{
    self as tl,
    enums::{InputFile, InputMedia, InputPhoto},
    functions::upload,
};
use std::{fs::Metadata, io::SeekFrom, path::Path};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
};

const MAX_REPAIRS: usize = 3;

pub(super) async fn prepare(
    client: &Client,
    peer: PeerRef,
    item: &AccountUploadItem,
    send_mode: &str,
) -> Result<(InputMedia, Option<TransferScope>)> {
    let kind = (
        item.media_type.as_str(),
        effective_send_mode(item, send_mode),
    );
    // Complete local validation and frame selection before sending file parts.
    let video = if kind == ("video", "video") {
        let info = item
            .video
            .as_ref()
            .ok_or_else(|| account_error("缺少视频信息，未发送文件"))?;
        let _stage = crate::service::tg::transfer::processing(
            item.message_id,
            crate::service::tg::transfer::Phase::Cover,
        );
        let posters = info
            .posters(Path::new(&item.path), item.source_cover.as_deref())
            .await?;
        Some((info, posters))
    } else {
        None
    };
    let ItemUpload {
        uploaded,
        scope,
        mut file,
        metadata,
    } = upload_item_file(client, item).await?;
    let input = if let Some((info, posters)) = video {
        let (thumb, cover) = upload_posters(client, peer, &posters).await?;
        video_input(uploaded, info, thumb, cover)
    } else if kind == ("image", "photo") {
        photo_input(uploaded.raw)
    } else {
        document(uploaded.raw, &item.file_name)
    };
    let reference = confirm(&AlbumPeer { client, peer }, &input, &mut file, &metadata).await?;
    Ok((reference, scope))
}

fn photo_input(file: InputFile) -> InputMedia {
    tl::types::InputMediaUploadedPhoto {
        file,
        spoiler: false,
        stickers: None,
        ttl_seconds: None,
        live_photo: false,
        video: None,
    }
    .into()
}

fn video_input(file: Uploaded, info: &Video, thumb: Uploaded, cover: InputPhoto) -> InputMedia {
    InputVideo::new(file)
        .mime_type(info.mime)
        .thumb(Some(thumb))
        .video_cover(Some(cover))
        .duration(info.duration)
        .size(info.width as i32, info.height as i32)
        .nosound(info.silent)
        .nosound_video(true)
        .supports_streaming(info.streaming)
        .video_codec(info.codec)
        .into()
}

async fn upload_jpeg(client: &Client, mut jpeg: &[u8], name: &str) -> Result<Uploaded> {
    let size = jpeg.len();
    client
        .upload_stream(&mut jpeg, size, name.to_owned())
        .await
        .map_err(account_error)
}

async fn upload_posters(
    client: &Client,
    peer: PeerRef,
    posters: &Posters,
) -> Result<(Uploaded, InputPhoto)> {
    // UploadMedia creates a reference, not a message. The full cover is an
    // InputPhoto, the small thumbnail is a distinct, one-use InputFile.
    let upload = upload_jpeg(client, &posters.cover, "cover.jpg").await?;
    let photo = client
        .upload_media(peer, photo_input(upload.raw))
        .await
        .map_err(account_error)?;
    let Some(Media::Photo(photo)) = photo else {
        return Err(account_error("Telegram 未返回该视频的封面照片"));
    };
    let cover = photo.to_raw_input_photo();
    if !matches!(cover, InputPhoto::Photo(_)) {
        return Err(account_error("Telegram 返回了空视频封面"));
    }
    let thumb = upload_jpeg(client, &posters.thumbnail, "thumb.jpg").await?;
    Ok((thumb, cover))
}

// Keep explicit document uploads as files even when they have a photo or video MIME.
fn document(file: InputFile, name: &str) -> InputMedia {
    let file_name = if name.is_empty() { "a" } else { name }.to_owned();
    tl::types::InputMediaUploadedDocument {
        mime_type: crate::service::tg::media_files::document_mime(&file_name).to_owned(),
        file,
        attributes: vec![tl::types::DocumentAttributeFilename { file_name }.into()],
        nosound_video: false,
        force_file: true,
        spoiler: false,
        thumb: None,
        stickers: None,
        ttl_seconds: None,
        video_cover: None,
        video_timestamp: None,
    }
    .into()
}

trait AlbumStorage {
    async fn resolve(
        &self,
        input: &InputMedia,
    ) -> std::result::Result<Option<InputMedia>, InvocationError>;
    async fn save(&self, part: Part) -> std::result::Result<bool, InvocationError>;
}

struct AlbumPeer<'a> {
    client: &'a Client,
    peer: PeerRef,
}

enum Part {
    Big(upload::SaveBigFilePart),
    Small(upload::SaveFilePart),
}

impl AlbumStorage for AlbumPeer<'_> {
    async fn resolve(
        &self,
        input: &InputMedia,
    ) -> std::result::Result<Option<InputMedia>, InvocationError> {
        Ok(self
            .client
            .upload_media(self.peer, input.clone())
            .await?
            .and_then(|media| media.to_raw_input_media()))
    }
    async fn save(&self, part: Part) -> std::result::Result<bool, InvocationError> {
        match part {
            Part::Big(request) => self.client.invoke(&request).await,
            Part::Small(request) => self.client.invoke(&request).await,
        }
    }
}

fn matches_reference(input: &InputMedia, reference: &InputMedia) -> bool {
    match (input, reference) {
        (InputMedia::UploadedPhoto(_), InputMedia::Photo(photo)) => {
            matches!(photo.id, tl::enums::InputPhoto::Photo(_))
        }
        (InputMedia::UploadedDocument(_), InputMedia::Document(doc)) => {
            matches!(doc.id, tl::enums::InputDocument::Document(_))
        }
        _ => false,
    }
}

// Keep Telegram's original diagnosis even if the next attempt fails locally,
// is rejected by part storage or returns a different RPC error. The list is
// bounded by MAX_REPAIRS plus the last reported index. Never include file data.
fn merge_error(missing: &[i32], cause: impl std::fmt::Display) -> Error {
    if missing.is_empty() {
        return account_error(cause);
    }
    account_error(format!(
        "合并文件时收到 FILE_PART_MISSING，缺块编号 {missing:?}。{cause}"
    ))
}

async fn confirm(
    storage: &impl AlbumStorage,
    input: &InputMedia,
    file: &mut File,
    original: &Metadata,
) -> Result<InputMedia> {
    let mut missing = Vec::new();
    loop {
        let err = match storage.resolve(input).await {
            Ok(Some(mut reference)) if matches_reference(input, &reference) => {
                // grammers 0.12 Document::to_raw_input_media resets both fields.
                // Preserve each specific cover across the UploadMedia boundary.
                if let (InputMedia::UploadedDocument(source), InputMedia::Document(doc)) =
                    (input, &mut reference)
                {
                    doc.video_cover = source.video_cover.clone();
                    doc.video_timestamp = source.video_timestamp;
                }
                return Ok(reference);
            }
            Ok(_) => return Err(merge_error(&missing, "合并时未返回匹配的相册媒体引用")),
            Err(InvocationError::Rpc(err))
                if err.code == 400 && err.name == "FILE_PART_MISSING" =>
            {
                err
            }
            Err(error) => return Err(merge_error(&missing, format!("合并文件失败。{error}"))),
        };
        let Some(part) = err.value.and_then(|n| i32::try_from(n).ok()) else {
            return Err(merge_error(&missing, format!("缺块编号无效。{err}")));
        };
        tracing::warn!(
            part,
            code = "FILE_PART_MISSING",
            repairs = missing.len(),
            "Telegram 合并相册文件时缺少上传分块"
        );
        if missing.contains(&part) {
            return Err(merge_error(
                &missing,
                format!("补传后仍报告缺块 {part}，已停止重试"),
            ));
        }
        missing.push(part);
        if missing.len() > MAX_REPAIRS {
            return Err(merge_error(&missing, "已达到单文件补传次数上限"));
        }
        let source = match input {
            InputMedia::UploadedDocument(doc) => {
                // A small index may refer to the thumbnail. Never guess which
                // file Telegram meant when both contain the requested index.
                if doc
                    .thumb
                    .as_ref()
                    .is_some_and(|thumb| part_count(thumb).is_none_or(|n| part < n))
                {
                    return Err(merge_error(&missing, "无法区分原文件与缩略图的分块"));
                }
                &doc.file
            }
            InputMedia::UploadedPhoto(photo) => &photo.file,
            _ => return Err(merge_error(&missing, "该媒体类型不能补传")),
        };
        let Some(total) = part_count(source)
            .filter(|&n| part < n && n as u64 == original.len().div_ceil(PART_BYTES))
        else {
            return Err(merge_error(&missing, "缺块编号越界或文件分块总数不符"));
        };

        let bytes = read_part(file, original, part)
            .await
            .map_err(|e| merge_error(&missing, format!("补读分块失败。{e}")))?;
        let request = match source {
            InputFile::Big(big) => Part::Big(upload::SaveBigFilePart {
                file_id: big.id,
                file_part: part,
                file_total_parts: total,
                bytes,
            }),
            InputFile::File(small) => Part::Small(upload::SaveFilePart {
                file_id: small.id,
                file_part: part,
                bytes,
            }),
            _ => return Err(merge_error(&missing, "原上传文件类型不能补传")),
        };
        if !storage
            .save(request)
            .await
            .map_err(|e| merge_error(&missing, format!("补传分块失败。{e}")))?
        {
            return Err(merge_error(&missing, "Telegram 拒收补传分块"));
        }
        tracing::info!(part, total, "已补传相册文件分块，等待 Telegram 确认文件");
    }
}

fn part_count(file: &InputFile) -> Option<i32> {
    match file {
        InputFile::Big(big) => Some(big.parts),
        InputFile::File(small) => Some(small.parts),
        _ => None,
    }
}

async fn read_part(file: &mut File, original: &Metadata, part: i32) -> Result<Vec<u8>> {
    // Use the original open handle, not the path. Re-reading a missing part
    // must not add bytes to the visible progress of the completed file.
    let offset =
        u64::try_from(part).map_err(|_| Error::Message("无效的分块编号".into()))? * PART_BYTES;
    let length = original.len().saturating_sub(offset).min(PART_BYTES);
    if length == 0 {
        return Err(Error::Message("上传分块编号超出本地文件范围".into()));
    }
    let mut bytes = vec![0; length as usize];
    file.seek(SeekFrom::Start(offset)).await?;
    file.read_exact(&mut bytes).await?;
    let current = file.metadata().await?;
    if current.len() != original.len() || current.modified()? != original.modified()? {
        return Err(Error::Message("本地文件已变化，已停止补传".into()));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque};
    use tokio::io::AsyncWriteExt;

    // No send method exists on this mock. Only uploadMedia and part storage are
    // available to the code under test.
    #[derive(Default)]
    struct Storage {
        errors: RefCell<VecDeque<InvocationError>>,
        saved: RefCell<Vec<Part>>,
        refuse: bool,
        save_error: bool,
        no_reference: bool,
    }
    impl Storage {
        fn missing(ids: &[u32]) -> Self {
            let storage = Self::default();
            for id in ids {
                storage.errors.borrow_mut().push_back(InvocationError::Rpc(
                    tl::types::RpcError {
                        error_code: 400,
                        error_message: format!("FILE_PART_{id}_MISSING"),
                    }
                    .into(),
                ));
            }
            storage
        }
    }
    impl AlbumStorage for Storage {
        async fn resolve(
            &self,
            _: &InputMedia,
        ) -> std::result::Result<Option<InputMedia>, InvocationError> {
            if let Some(error) = self.errors.borrow_mut().pop_front() {
                return Err(error);
            }
            if self.no_reference {
                return Ok(None);
            }
            Ok(Some(
                tl::types::InputMediaDocument {
                    id: tl::types::InputDocument {
                        id: 42,
                        access_hash: 1,
                        file_reference: vec![1],
                    }
                    .into(),
                    spoiler: false,
                    ttl_seconds: None,
                    query: None,
                    video_cover: None,
                    video_timestamp: None,
                }
                .into(),
            ))
        }
        async fn save(&self, part: Part) -> std::result::Result<bool, InvocationError> {
            self.saved.borrow_mut().push(part);
            if self.save_error {
                return Err(rpc_failure("TEST_SAVE_FAILURE"));
            }
            Ok(!self.refuse)
        }
    }

    fn rpc_failure(name: &str) -> InvocationError {
        InvocationError::Rpc(
            tl::types::RpcError {
                error_code: 500,
                error_message: name.into(),
            }
            .into(),
        )
    }

    fn small(parts: i32) -> InputFile {
        tl::types::InputFile {
            id: 8,
            parts,
            name: "file.bin".into(),
            md5_checksum: String::new(),
        }
        .into()
    }
    async fn test_file(len: u64) -> (File, Metadata) {
        let path = std::env::temp_dir().join(format!(
            "tgdown-album-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .unwrap();
        #[cfg(unix)]
        tokio::fs::remove_file(path).await.unwrap();
        file.set_len(len).await.unwrap();
        // Sparse leading region lets us test a real high offset without a 500 MiB fixture.
        file.seek(SeekFrom::Start(len.saturating_sub(PART_BYTES + 17)))
            .await
            .unwrap();
        let n = len.min(PART_BYTES + 17) as usize;
        file.write_all(&vec![0xb3; n]).await.unwrap();
        file.flush().await.unwrap();
        let original = file.metadata().await.unwrap();
        (file, original)
    }

    #[tokio::test]
    async fn repair_uses_original_big_upload_id_and_exact_part_962_then_short_tail() {
        let (mut file, original) = test_file(963 * PART_BYTES + 17).await;
        let mut input = document(
            tl::types::InputFileBig {
                id: 55,
                parts: 964,
                name: "movie.mp4".into(),
            }
            .into(),
            "movie.mp4",
        );
        if let InputMedia::UploadedDocument(ref mut doc) = input {
            doc.thumb = Some(small(1));
        }
        let storage = Storage::missing(&[962, 963]);
        let reference = confirm(&storage, &input, &mut file, &original)
            .await
            .unwrap();
        assert!(matches!(reference, InputMedia::Document(_)));
        let requests = storage.saved.borrow();
        assert_eq!(requests.len(), 2);
        for (i, request) in requests.iter().enumerate() {
            let Part::Big(part) = request else {
                panic!("expected saveBigFilePart")
            };
            assert_eq!(
                (part.file_id, part.file_part, part.file_total_parts),
                (55, 962 + i as i32, 964)
            );
            assert_eq!(
                part.bytes.len(),
                if i == 0 { PART_BYTES as usize } else { 17 }
            );
            assert!(part.bytes.iter().all(|&v| v == 0xb3));
        }
    }

    #[tokio::test]
    async fn small_upload_repairs_only_missing_bytes_and_keeps_document_details() {
        let (mut file, original) = test_file(PART_BYTES + 17).await;
        let input = document(small(2), "report.pdf");
        let InputMedia::UploadedDocument(ref doc) = input else {
            panic!()
        };
        assert_eq!(doc.mime_type, "application/pdf");
        assert_eq!(
            doc.attributes,
            vec![tl::enums::DocumentAttribute::Filename(
                tl::types::DocumentAttributeFilename {
                    file_name: "report.pdf".into()
                }
            )]
        );
        let storage = Storage::missing(&[1]);
        confirm(&storage, &input, &mut file, &original)
            .await
            .unwrap();
        let requests = storage.saved.borrow();
        let [Part::Small(part)] = requests.as_slice() else {
            panic!()
        };
        assert_eq!((part.file_id, part.file_part), (8, 1));
        assert_eq!(part.bytes, vec![0xb3; 17]);
    }

    #[tokio::test]
    async fn repairs_are_bounded_and_never_guess_or_retry_rejected_parts() {
        let (mut file, original) = test_file(5 * PART_BYTES).await;
        let mut input = document(small(5), "file.bin");
        for (missing, expected) in [
            (vec![1, 1], 1),
            (vec![0, 1, 2, 3], MAX_REPAIRS),
            (vec![5], 0),
            (vec![u32::MAX], 0),
        ] {
            let storage = Storage::missing(&missing);
            let message = confirm(&storage, &input, &mut file, &original)
                .await
                .err()
                .unwrap()
                .to_string();
            assert!(message.contains("FILE_PART_MISSING"), "{message}");
            for part in missing {
                assert!(message.contains(&part.to_string()), "{message}");
            }
            assert_eq!(storage.saved.borrow().len(), expected);
        }
        let mut storage = Storage::missing(&[1]);
        storage.refuse = true;
        assert!(confirm(&storage, &input, &mut file, &original)
            .await
            .is_err());
        assert_eq!(storage.saved.borrow().len(), 1);
        if let InputMedia::UploadedDocument(ref mut doc) = input {
            doc.thumb = Some(small(1));
        }
        let storage = Storage::missing(&[0]);
        assert!(confirm(&storage, &input, &mut file, &original)
            .await
            .is_err());
        assert!(storage.saved.borrow().is_empty());
    }

    async fn failed_repair(case: &str) -> Error {
        let (mut file, original) = test_file(963 * PART_BYTES + 17).await;
        let input = document(
            tl::types::InputFileBig {
                id: 55,
                parts: 964,
                name: "private-name.mp4".into(),
            }
            .into(),
            "private-name.mp4",
        );
        let mut storage = Storage::missing(&[962]);
        match case {
            "拒收" => storage.refuse = true,
            "补读" => file.set_len(962 * PART_BYTES + 16).await.unwrap(),
            "TEST_SAVE_FAILURE" => storage.save_error = true,
            "TEST_MERGE_FAILURE" => storage.errors.borrow_mut().push_back(rpc_failure(case)),
            "媒体引用" => storage.no_reference = true,
            _ => panic!("unknown test case"),
        }
        let error = confirm(&storage, &input, &mut file, &original)
            .await
            .err()
            .unwrap();
        assert_eq!(storage.saved.borrow().len(), usize::from(case != "补读"));
        let message = error.to_string();
        assert!(
            message.contains("FILE_PART_MISSING")
                && message.contains("962")
                && message.contains(case),
            "{message}"
        );
        assert!(!message.contains("private-name"));
        error
    }

    const FAILURES: [&str; 5] = [
        "拒收",
        "补读",
        "TEST_SAVE_FAILURE",
        "TEST_MERGE_FAILURE",
        "媒体引用",
    ];

    #[tokio::test]
    async fn later_errors_retain_the_original_missing_part_and_failed_stage() {
        for case in FAILURES {
            failed_repair(case).await;
        }
    }

    #[tokio::test]
    #[ignore = "requires a dedicated empty in-memory SQLite database"]
    async fn sqlite_album_repair_errors_survive_two_restarts() {
        for case in FAILURES {
            let failure = super::super::preparation_failure(1, 2, failed_repair(case).await)
                .for_sources("媒体发布", &[17, 18]);
            crate::service::tg::stg_download::tests::check_repair_recovery(failure, case).await;
        }
    }

    #[tokio::test]
    async fn unexpected_responses_changed_files_and_non_part_errors_stop_preparation() {
        let (mut file, original) = test_file(PART_BYTES + 17).await;
        let input = document(small(2), "file.bin");
        let storage = Storage {
            no_reference: true,
            ..Default::default()
        };
        assert!(confirm(&storage, &input, &mut file, &original)
            .await
            .is_err());
        for (code, name) in [
            (400, "FILE_PART_MISSING"),
            (420, "FLOOD_WAIT_30"),
            (403, "CHAT_WRITE_FORBIDDEN"),
            (500, "FILE_PART_1_MISSING"),
        ] {
            storage.errors.borrow_mut().push_back(InvocationError::Rpc(
                tl::types::RpcError {
                    error_code: code,
                    error_message: name.into(),
                }
                .into(),
            ));
            assert!(confirm(&storage, &input, &mut file, &original)
                .await
                .is_err());
            assert!(storage.saved.borrow().is_empty());
        }
        let storage = Storage::missing(&[0]);
        file.set_len(PART_BYTES).await.unwrap();
        assert!(confirm(&storage, &input, &mut file, &original)
            .await
            .is_err());
        assert!(storage.saved.borrow().is_empty());
        let storage = Storage::missing(&[0]);
        let other = document(small(1), "other.bin");
        assert!(confirm(&storage, &other, &mut file, &original)
            .await
            .is_err());
        assert!(storage.saved.borrow().is_empty());
    }

    #[tokio::test]
    async fn distinct_covers_survive_upload_media_and_missing_part_repair() {
        use tl::enums::DocumentAttribute;
        for (id, codec, tag) in [
            (61, "h264", "h264"),
            (62, "hevc", "h265"),
            (63, "av1", "av1"),
        ] {
            let info = Video::parse(&serde_json::json!({
                "streams":[{"index":0,"codec_type":"video","width":1280,"height":720,
                    "side_data_list":[{"rotation":90}],"codec_name":codec,"pix_fmt":"yuv420p","duration":"2.625"}],
                "format":{"format_name":"mov,mp4","tags":{"major_brand":"isom"}}
            })).unwrap();
            let cover: InputPhoto = tl::types::InputPhoto {
                id,
                access_hash: 4,
                file_reference: vec![id as u8],
            }
            .into();
            let media = video_input(
                Uploaded { raw: small(2) },
                &info,
                Uploaded { raw: small(1) },
                cover.clone(),
            );
            let InputMedia::UploadedDocument(raw) = &media else {
                panic!("expected uploaded video")
            };
            assert!(!raw.force_file && raw.nosound_video);
            assert_eq!(raw.mime_type, "video/mp4");
            assert_eq!(raw.thumb, Some(small(1)));
            assert_eq!(raw.video_cover.as_ref(), Some(&cover));
            let [DocumentAttribute::Filename(_), DocumentAttribute::Video(attrs)] =
                raw.attributes.as_slice()
            else {
                panic!("unexpected document type")
            };
            assert_eq!((attrs.w, attrs.h), (720, 1280));
            assert_eq!(attrs.duration, 2.625);
            assert!(attrs.nosound && attrs.supports_streaming && !attrs.round_message);
            assert_eq!(attrs.video_codec.as_deref(), Some(tag));
            let (mut file, original) = test_file(PART_BYTES + 7).await;
            let storage = Storage::missing(&[1]);
            let reference = confirm(&storage, &media, &mut file, &original)
                .await
                .unwrap();
            let InputMedia::Document(doc) = reference else {
                panic!("expected video reference")
            };
            assert_eq!(doc.video_cover, Some(cover));
            assert_eq!(storage.saved.borrow().len(), 1);
        }
    }

    #[test]
    fn sticker_uploads_keep_the_document_mime() {
        for (name, mime) in [
            ("a.tgs", "application/x-tgsticker"),
            ("b.webm", "video/webm"),
            ("c.webp", "image/webp"),
        ] {
            let InputMedia::UploadedDocument(data) = document(small(1), name) else {
                panic!("expected document")
            };
            assert_eq!(data.mime_type, mime);
        }
    }

    #[test]
    fn document_mode_does_not_reclassify_images_or_video() {
        for name in ["photo.jpg", "original.mp4"] {
            let InputMedia::UploadedDocument(data) = document(small(1), name) else {
                panic!("expected document")
            };
            assert!(data.force_file);
            assert!(data.thumb.is_none() && data.video_cover.is_none());
            assert!(
                matches!(data.attributes.as_slice(),[tl::enums::DocumentAttribute::Filename(attr)] if attr.file_name==name)
            );
        }
    }
}
