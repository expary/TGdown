//! Keep the cover attached to this video, not another image in the album.
//! Telegram file references are account-specific. Cache only the JPEG so the
//! sender can create its own InputPhoto, even when using a different account.
use crate::common::error::{Error, Result};
use grammers_client::{
    media::{Media, Photo},
    Client,
};
use grammers_tl_types::enums::Photo as RawPhoto;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const LIMIT: usize = 10 * 1024 * 1024;

pub(crate) fn video_cover_path(source: &Path, task: i64, message: i32) -> PathBuf {
    source.with_file_name(format!(".tgdown-video-cover-{task}-{message}.jpg"))
}

async fn download(client: &Client, photo: Photo, size: usize) -> Result<Vec<u8>> {
    let mut data = Vec::with_capacity(size);
    let mut parts = client.iter_download(&photo);
    while let Some(chunk) = parts
        .next()
        .await
        .map_err(|_| Error::Message("原封面下载失败".into()))?
    {
        if chunk.is_empty() || data.len() + chunk.len() > size {
            return Err(Error::Message("原封面大小异常".into()));
        }
        data.extend_from_slice(&chunk);
        if data.len() == size {
            break;
        }
    }
    if data.len() != size || !matches!(image::guess_format(&data), Ok(image::ImageFormat::Jpeg)) {
        return Err(Error::Message("原封面格式或大小异常".into()));
    }
    Ok(data)
}

async fn store(data: Vec<u8>, destination: &Path) -> Result<()> {
    let tmp = destination.with_extension(format!("{}.part", rand::random::<u64>()));
    let mut output = tokio::fs::File::create_new(&tmp).await?;
    let result = async {
        output.write_all(&data).await?;
        output.flush().await?;
        drop(output);
        tokio::fs::rename(&tmp, destination).await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    Ok(result?)
}

pub(super) async fn cache(
    client: &Client,
    media: &Media,
    path: &Path,
    task: i64,
    message: i32,
    account: i64,
) {
    let Media::Document(doc) = media else { return };
    let destination = video_cover_path(path, task, message);
    // An edited post may keep the video ID but replace or remove its cover.
    if let Err(e) = tokio::fs::remove_file(&destination).await {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("无法更新视频附带的本地封面");
            return;
        }
    }
    let Some(raw @ RawPhoto::Photo(_)) = doc.raw.video_cover.as_ref() else {
        return;
    };
    let photo = Photo::from_raw(raw.clone());
    let Some(size) = photo.size().filter(|s| (1..=LIMIT).contains(s)) else {
        return;
    };
    let Ok(_permit) = super::transfer::acquire(account).await else {
        return;
    };
    // Put the timeout around network I/O only. Cancelling a write after
    // create_new could leave a partial cover behind on disk.
    let result = tokio::time::timeout(Duration::from_secs(20), download(client, photo, size)).await;
    drop(_permit);
    if let Ok(Ok(data)) = result {
        if store(data, &destination).await.is_ok() {
            return;
        }
    }
    tracing::warn!("未取得原视频的独立封面，上传时将从该视频取帧");
}
