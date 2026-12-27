use super::super::delivery;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgMediaIdentity};
use crate::service::tg::media_files::{
    owned_paths, record_path, source_directory, video_cover_path,
};
use crate::service::tg::media_pipeline::Journal;
use crate::service::tg::test_fixtures::{download_record, filter_task};

#[tokio::test]
async fn cleanup_preserves_unselected_and_legacy_cover_files_without_requeue() {
    struct Save;
    impl Journal for Save {
        async fn begin(&self, _: &[TgDownloadRecord], _: &[i32], _: u16) -> Result<bool> {
            unreachable!()
        }
        async fn confirm(&self, _: &[TgDownloadRecord]) -> Result<()> {
            Ok(())
        }
    }
    let mut task = filter_task();
    task.task_id = -i64::from(std::process::id()) - 1;
    task.account_id = task.task_id;
    task.rules.publish_mode = "cover_reply".into();
    task.rules.cleanup_local_files = true;
    let dir = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    std::fs::create_dir_all(&dir).unwrap();
    let mut records = vec![
        download_record(1, Some(42), "image", vec![100]),
        download_record(2, Some(42), "image", vec![]),
        download_record(3, Some(42), "image", vec![100]),
        download_record(4, Some(42), "file", vec![100]),
    ];
    for record in &mut records {
        let path = dir.join(format!(
            "{}-{}",
            record.message_id, record.original_file_name
        ));
        std::fs::write(&path, b"original").unwrap();
        record.local_path = Some(path.display().to_string());
        record.cover_published = true;
        record.publish_root_message_id = Some(100);
    }
    records[0].cover_image_confirmed = true;
    task.rules.cover_layout = "square".into();
    task.rules.cover_count = 1;
    let mut layouts = Vec::new();
    for row in &mut records[..2] {
        let processed = dir
            .join("processed")
            .join(task.task_id.to_string())
            .join(row.message_id.to_string())
            .join("photo.jpg");
        let layout = processed.with_file_name(".tgdown-normalized/cover-square-1.jpg");
        std::fs::create_dir_all(layout.parent().unwrap()).unwrap();
        std::fs::write(&processed, b"photo").unwrap();
        std::fs::write(&layout, b"layout").unwrap();
        row.processed_path = Some(processed.to_string_lossy().into_owned());
        layouts.push(layout);
    }
    #[cfg(unix)]
    {
        let folder = layouts[0].parent().unwrap();
        let other = folder.with_file_name("other");
        std::fs::rename(folder, &other).unwrap();
        std::os::unix::fs::symlink("other", folder).unwrap();
        assert!(delivery::cleanup_batch(&task, &mut records, &Save)
            .await
            .is_err());
        assert_eq!(std::fs::read(&layouts[0]).unwrap(), b"layout");
        assert!(dir.join("1-1.bin").is_file());
        std::fs::remove_file(folder).unwrap();
        std::fs::rename(other, folder).unwrap();
    }
    delivery::cleanup_batch(&task, &mut records, &Save)
        .await
        .unwrap();
    assert!(!dir.join("1-1.bin").exists());
    assert!(!layouts[0].exists());
    assert_eq!(std::fs::read(&layouts[1]).unwrap(), b"layout");
    assert_eq!(
        std::fs::read(records[1].processed_path.as_ref().unwrap()).unwrap(),
        b"photo"
    );
    std::fs::remove_dir_all(dir.join("processed")).unwrap();
    for id in 2..=4 {
        let path = dir.join(format!("{id}-{id}.bin"));
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        std::fs::remove_file(path).unwrap();
    }
    assert!(delivery::publish_batches(&task, &records.into()).is_empty());
    for path in dir.ancestors().take(4) {
        let _ = std::fs::remove_dir(path);
    }
}

#[test]
fn only_a_task_owned_video_has_a_deletable_cover() {
    let task = filter_task();
    let mut record = download_record(104, None, "video", vec![401]);
    record.source_media = Some(TgMediaIdentity::Document(26));
    let base = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let source = record_path(&base, &record);
    record.local_path = Some(source.to_string_lossy().into_owned());
    let cover = video_cover_path(&source, task.task_id, record.message_id);
    assert_ne!(
        cover,
        video_cover_path(&source, task.task_id + 1, record.message_id)
    );
    assert_ne!(
        cover,
        video_cover_path(&source, task.task_id, record.message_id + 1)
    );
    assert_eq!(
        owned_paths(&task, &record).collect::<Vec<_>>(),
        [source, cover]
    );
    record.local_path = Some("/shared/104.bin".into());
    assert!(owned_paths(&task, &record).next().is_none());
}

#[tokio::test]
async fn unfinished_preview_preserves_original_and_processed_copy_across_restart() {
    #[derive(Default)]
    struct Save(std::sync::Mutex<Vec<Vec<TgDownloadRecord>>>);
    impl Journal for Save {
        async fn begin(&self, _: &[TgDownloadRecord], _: &[i32], _: u16) -> Result<bool> {
            unreachable!()
        }
        async fn confirm(&self, records: &[TgDownloadRecord]) -> Result<()> {
            self.0.lock().unwrap().push(records.to_vec());
            Ok(())
        }
    }
    let mut task = filter_task();
    task.task_id = -i64::from(std::process::id()) - 2;
    task.account_id = task.task_id;
    task.rules.publish_mode = "individual".into();
    task.rules.cleanup_local_files = true;
    task.rules.preview_enabled = true;
    task.rules.preview_frame_count = 12;
    let dir = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let mut video = download_record(7, None, "video", vec![501]);
    video.source_media = Some(TgMediaIdentity::Document(177));
    video.publish_root_message_id = Some(501);
    video.preview_root_message_id = Some(502);
    video.preview_frames_sent = 10;
    let source = record_path(&dir, &video);
    let processed = source
        .parent()
        .unwrap()
        .join("processed")
        .join(format!("{}", task.task_id))
        .join(format!("{}", video.message_id))
        .join("video.mp4");
    std::fs::create_dir_all(processed.parent().unwrap()).unwrap();
    std::fs::write(&source, b"original video").unwrap();
    std::fs::write(&processed, b"processed copy").unwrap();
    video.local_path = Some(format!("{}", source.display()));
    video.processed_path = Some(format!("{}", processed.display()));
    let snapshot = serde_json::to_vec(&[video]).unwrap();
    let mut restored: Vec<TgDownloadRecord> = serde_json::from_slice(&snapshot).unwrap();
    let journal = Save::default();
    assert!(delivery::cleanup_batch(&task, &mut restored, &journal)
        .await
        .is_err());
    assert!(journal.0.lock().unwrap().is_empty());
    assert_eq!(serde_json::to_vec(&restored).unwrap(), snapshot);
    assert_eq!(std::fs::read(&source).unwrap(), b"original video");
    assert_eq!(std::fs::read(&processed).unwrap(), b"processed copy");

    restored[0].preview_frames_sent = 12;
    restored[0].preview_published = true;
    delivery::cleanup_batch(&task, &mut restored, &journal)
        .await
        .unwrap();
    let saved = journal.0.lock().unwrap();
    assert_eq!(saved.len(), 2);
    let before = &saved[0][0];
    assert!(before.local_path.is_some() && before.processed_path.is_some());
    assert!(before.preview_published);
    assert_eq!(before.preview_frames_sent, 12);
    assert_eq!(before.preview_root_message_id, Some(502));
    assert_eq!(before.published_message_ids, [501]);
    let after = &saved[1][0];
    assert!(after.local_path.is_none() && after.processed_path.is_none());
    assert!(!source.exists() && !processed.exists());
    for path in processed.ancestors().skip(1).take(9) {
        let _ = std::fs::remove_dir(path);
    }
}

#[tokio::test]
async fn cleanup_requires_durable_receipts_and_ignores_unowned_files() {
    struct Save(bool);
    impl Journal for Save {
        async fn begin(&self, _: &[TgDownloadRecord], _: &[i32], _: u16) -> Result<bool> {
            unreachable!()
        }
        async fn confirm(&self, _: &[TgDownloadRecord]) -> Result<()> {
            if self.0 {
                Ok(())
            } else {
                Err(Error::Message("database offline".into()))
            }
        }
    }
    let mut task = filter_task();
    task.task_id = -(std::process::id() as i64);
    task.account_id = task.task_id;
    task.rules.publish_mode = "album".into();
    task.rules.cleanup_local_files = true;
    let dir = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let source = dir.join("1-1.bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&source, b"original").unwrap();
    let mut records = vec![
        download_record(1, Some(42), "video", vec![10]),
        download_record(2, Some(42), "video", vec![]),
    ];
    records[0].local_path = Some(source.to_string_lossy().into_owned());
    assert!(delivery::cleanup_batch(&task, &mut records, &Save(true))
        .await
        .is_err());
    assert!(source.is_file());
    records[1].published_message_ids.push(11);
    assert!(delivery::cleanup_batch(&task, &mut records, &Save(false))
        .await
        .is_err());
    assert_eq!(std::fs::read(&source).unwrap(), b"original");
    task.rules.preview_enabled = true;
    assert!(delivery::cleanup_batch(&task, &mut records, &Save(true))
        .await
        .is_err());
    assert!(source.is_file());
    task.rules.preview_enabled = false;
    delivery::cleanup_batch(&task, &mut records, &Save(true))
        .await
        .unwrap();
    assert!(!source.exists());
    assert!(records[0].local_path.is_none());
    assert!(records[1].local_path.is_some());
    for path in dir.ancestors().take(4) {
        let _ = std::fs::remove_dir(path);
    }
}
