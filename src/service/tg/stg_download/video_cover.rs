//! Keep the cover attached to this video, not another image in the album.
//! Telegram file references are account-specific. Cache only the JPEG so the
//! sender can create its own InputPhoto, even when using a different account.
use crate::common::error::{Error, Result};
use crate::service::tg::media_files::video_cover_path;
use grammers_client::{
    media::{Media, Photo},
    Client,
};
use grammers_tl_types::enums::Photo as RawPhoto;
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const LIMIT: usize = 10 * 1024 * 1024;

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
) -> bool {
    let Media::Document(doc) = media else {
        return false;
    };
    let destination = video_cover_path(path, task, message);
    refresh(&destination, || async {
        let raw @ RawPhoto::Photo(_) = doc.raw.video_cover.as_ref()? else {
            return None;
        };
        let photo = Photo::from_raw(raw.clone());
        let size = photo.size().filter(|s| (1..=LIMIT).contains(s))?;
        let _permit = crate::service::tg::transfer::acquire(account).await.ok()?;
        // Only the network operation may time out. Let writes settle atomically.
        match tokio::time::timeout(Duration::from_secs(20), download(client, photo, size)).await {
            Ok(Ok(data)) => Some(data),
            _ => {
                tracing::warn!("未取得原视频的独立封面，上传时将从该视频取帧");
                None
            }
        }
    })
    .await
}

// Existence alone is never authority to use the old file. Only a successful
// replacement for this fetch is carried to the durable download record.
async fn refresh<F>(destination: &Path, fetch: impl FnOnce() -> F) -> bool
where
    F: std::future::Future<Output = Option<Vec<u8>>>,
{
    if let Err(e) = tokio::fs::remove_file(destination).await {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("无法更新视频附带的本地封面，将从视频取帧");
            return false;
        }
    }
    let Some(data) = fetch().await else {
        return false;
    };
    if store(data, destination).await.is_err() {
        tracing::warn!("原视频封面写入失败，将从视频取帧");
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn removed_or_unreplaceable_cover_is_not_authorized_for_upload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cover.jpg");
        std::fs::write(&path, b"old").unwrap();
        assert!(!refresh(&path, || async { None }).await);
        assert!(!path.exists());
        std::fs::create_dir(&path).unwrap();
        assert!(
            !refresh(&path, || async {
                panic!("an invalid destination cannot be refreshed")
            })
            .await
        );
        assert!(path.is_dir());
        std::fs::remove_dir(&path).unwrap();
        assert!(refresh(&path, || async { Some(b"first".to_vec()) }).await);
        assert!(refresh(&path, || async { Some(b"second".to_vec()) }).await);
        assert_eq!(std::fs::read(path).unwrap(), b"second");
    }
}
