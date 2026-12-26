//! Resolve each upload into an album reference while the file parts are fresh.
//! This module never sends a message or retries a publish operation.

use super::{
    account_error, effective_send_mode, probe_video_metadata, upload_item_file,
    upload_video_thumbnail, video_mime_type, AccountUploadItem, ItemUpload, TransferScope,
    PART_BYTES,
};
use crate::common::error::Result;
use grammers_client::{media::InputVideo, Client};
use grammers_mtsender::InvocationError;
use grammers_session::types::PeerRef;
use grammers_tl_types::{
    self as tl,
    enums::{InputFile, InputMedia},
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
    let ItemUpload {
        uploaded,
        scope,
        mut file,
        metadata,
    } = upload_item_file(client, item).await?;
    let input = match (
        item.media_type.as_str(),
        effective_send_mode(item, send_mode),
    ) {
        ("image", "photo") => tl::types::InputMediaUploadedPhoto {
            file: uploaded.raw,
            spoiler: false,
            stickers: None,
            ttl_seconds: None,
            live_photo: false,
            video: None,
        }
        .into(),
        ("video", "video") => {
            let (duration, width, height) = probe_video_metadata(Path::new(&item.path)).await?;
            let thumb = upload_video_thumbnail(client, item).await?;
            InputVideo::new(uploaded)
                .mime_type(video_mime_type(&item.file_name))
                .thumb(thumb)
                .duration(duration)
                .size(width, height)
                .supports_streaming(true)
                .into()
        }
        _ => document(uploaded.raw, &item.file_name),
    };
    let reference = confirm(&AlbumPeer { client, peer }, &input, &mut file, &metadata).await?;
    Ok((reference, scope))
}

// Match the document defaults of the grammers album builder. upload_media
// accepts a TL input, whereas the higher-level builder keeps its input private.
fn document(file: InputFile, name: &str) -> InputMedia {
    let file_name = if name.is_empty() { "a" } else { name }.to_owned();
    tl::types::InputMediaUploadedDocument {
        mime_type: mime_guess::from_path(&file_name)
            .first_or_octet_stream()
            .essence_str()
            .to_owned(),
        file,
        attributes: vec![tl::types::DocumentAttributeFilename { file_name }.into()],
        nosound_video: false,
        force_file: false,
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

async fn confirm(
    storage: &impl AlbumStorage,
    input: &InputMedia,
    file: &mut File,
    original: &Metadata,
) -> Result<InputMedia> {
    let mut repaired = Vec::new();
    loop {
        let err = match storage.resolve(input).await {
            Ok(Some(reference)) if matches_reference(input, &reference) => return Ok(reference),
            Ok(_) => return Err(account_error("Telegram 未返回匹配的相册媒体引用")),
            Err(InvocationError::Rpc(err))
                if err.code == 400 && err.name == "FILE_PART_MISSING" =>
            {
                err
            }
            Err(error) => return Err(account_error(error)),
        };
        let Some(part) = err.value.and_then(|n| i32::try_from(n).ok()) else {
            return Err(account_error(err));
        };
        tracing::warn!(
            part,
            code = "FILE_PART_MISSING",
            repairs = repaired.len(),
            "Telegram 合并相册文件时缺少上传分块"
        );
        let reason = || {
            account_error(format!(
                "Telegram 未能合并文件，缺少编号 {part} 的上传分块（FILE_PART_MISSING）"
            ))
        };
        if repaired.len() >= MAX_REPAIRS || repaired.contains(&part) {
            return Err(reason());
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
                    return Err(reason());
                }
                &doc.file
            }
            InputMedia::UploadedPhoto(photo) => &photo.file,
            _ => return Err(reason()),
        };
        let Some(total) = part_count(source)
            .filter(|&n| part < n && n as u64 == original.len().div_ceil(PART_BYTES))
        else {
            return Err(reason());
        };

        let bytes = read_part(file, original, part).await?;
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
            _ => return Err(reason()),
        };
        if !storage.save(request).await.map_err(account_error)? {
            return Err(reason());
        }
        tracing::info!(part, total, "已补传相册文件分块，等待 Telegram 确认文件");
        repaired.push(part);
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
    let offset = u64::try_from(part).map_err(account_error)? * PART_BYTES;
    let length = original.len().saturating_sub(offset).min(PART_BYTES);
    if length == 0 {
        return Err(account_error("上传分块编号超出本地文件范围"));
    }
    let mut bytes = vec![0; length as usize];
    file.seek(SeekFrom::Start(offset))
        .await
        .map_err(account_error)?;
    file.read_exact(&mut bytes).await.map_err(account_error)?;
    let current = file.metadata().await.map_err(account_error)?;
    if current.len() != original.len()
        || current.modified().map_err(account_error)?
            != original.modified().map_err(account_error)?
    {
        return Err(account_error("本地文件已变化，已停止补传"));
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
            Ok(!self.refuse)
        }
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
            assert!(confirm(&storage, &input, &mut file, &original)
                .await
                .is_err());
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
}
