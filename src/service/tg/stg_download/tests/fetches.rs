use super::super::fetch::{media_download_lock, run_bounded_operations};
use super::super::{delivery, fetch, records, recovery, registry, source};
use super::running_state;
use crate::common::error::Error;
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgMediaIdentity};
use crate::service::tg::media_files::{
    download_temporary_path, file_complete, record_path, source_file_name,
};
use crate::service::tg::test_fixtures::download_record;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn bounded_downloads_limit_concurrency_and_finish_every_file() {
    let active = AtomicUsize::new(0);
    let maximum = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    run_bounded_operations(
        vec![0, 1, 2, 3, 4],
        2,
        || async { Ok(true) },
        |index| {
            let active = &active;
            let maximum = &maximum;
            let completed = &completed;
            async move {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5 + index)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                completed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(maximum.load(Ordering::SeqCst), 2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(completed.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn failed_download_stops_admission_and_drains_active_work() {
    let started = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let result = run_bounded_operations(
        vec![0, 1, 2, 3],
        2,
        || async { Ok(true) },
        |index| {
            let started = &started;
            let completed = &completed;
            async move {
                started.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(if index == 0 { 5 } else { 20 })).await;
                completed.fetch_add(1, Ordering::SeqCst);
                if index == 0 {
                    Err(Error::Message("simulated transfer failure".into()))
                } else {
                    Ok(())
                }
            }
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(started.load(Ordering::SeqCst), 2);
    assert_eq!(completed.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn pause_stops_new_downloads_and_waits_for_active_files() {
    let accepting = AtomicBool::new(true);
    let started = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    run_bounded_operations(
        vec![0, 1, 2, 3],
        2,
        || async { Ok(accepting.load(Ordering::SeqCst)) },
        |index| {
            let accepting = &accepting;
            let started = &started;
            let completed = &completed;
            async move {
                started.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(if index == 0 { 5 } else { 20 })).await;
                accepting.store(false, Ordering::SeqCst);
                completed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(started.load(Ordering::SeqCst), 2);
    assert_eq!(completed.load(Ordering::SeqCst), 2);
}

#[test]
fn long_source_names_use_the_same_utf8_path_after_snapshot_restore() {
    let prefix = "影".repeat(84);
    let mut record = download_record(7, None, "video", vec![]);
    record.original_file_name = format!("{prefix}.mp4");
    record.source_media = Some(TgMediaIdentity::Document(73));
    let base = std::env::temp_dir().join(format!("tgdown-names-{}", std::process::id()));
    let dir = base.join("media/document-73");
    let file = source_file_name(7, &record.original_file_name);
    assert!(file.len() <= 255 && file.starts_with("7-影") && file.ends_with(".mp4"));
    assert_ne!(file, source_file_name(7, &format!("{prefix}2.mp4")));
    assert_eq!(source_file_name(7, "短片.mp4"), "7-短片.mp4");
    let path = dir.join(&file);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&path, b"video").unwrap();
    record.local_path = Some(format!("{}", path.display()));
    let restored: TgDownloadRecord =
        serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(restored.original_file_name, record.original_file_name);
    let recovered = record_path(&base, &restored);
    assert_eq!(recovered, path);
    assert!(file_complete(&recovered, Some(5)));
    std::fs::remove_file(path).unwrap();
    for part in dir.ancestors().take(3) {
        let _ = std::fs::remove_dir(part);
    }
}

#[test]
fn media_download_part_path_is_stable_per_message_and_mode() {
    let target = std::path::Path::new("media/55-video.mp4");
    assert_eq!(
        download_temporary_path(target, 55, false),
        std::path::PathBuf::from("media/.tgdown-download-55-chunks.part")
    );
    assert_eq!(
        download_temporary_path(target, 55, false),
        download_temporary_path(std::path::Path::new("media/55-renamed.mov"), 55, false)
    );
    assert_ne!(
        download_temporary_path(target, 55, false),
        download_temporary_path(target, 56, false)
    );
    assert_ne!(
        download_temporary_path(target, 55, false),
        download_temporary_path(target, 55, true)
    );
}

#[tokio::test]
async fn concurrent_downloads_for_one_path_share_a_lock() {
    let path = std::path::PathBuf::from("tg-download-lock-test");
    let first = media_download_lock(&path).await;
    let second = media_download_lock(&path).await;
    assert!(Arc::ptr_eq(&first, &second));
    drop(first);
    drop(second);
    let replacement = media_download_lock(&path).await;
    assert_eq!(Arc::strong_count(&replacement), 2);
}

#[test]
fn active_downloads_finish_in_any_order_without_scanning_history() {
    let mut state = running_state();
    state.records = Arc::new(
        (1..=5000)
            .map(|id| download_record(id, None, "video", vec![]))
            .collect(),
    );
    for pos in 0..state.records.len() {
        state.active_downloads.insert(pos);
        records::finish_current_download(&mut state, pos);
        assert!(state.task.current_message_id.is_none());
    }
    for (position, result, next) in [
        (10, "skipped", Some(4000)),
        (3999, "failed", Some(3)),
        (2, "pending", None),
    ] {
        if position == 10 {
            state.active_downloads.extend([2, 10, 3999]);
        }
        Arc::make_mut(&mut state.records)[position].status = result.into();
        records::finish_current_download(&mut state, position);
        assert_eq!(state.task.current_message_id, next);
    }
    assert!(state.task.current_file_name.is_none());
    assert!(recovery::restore_snapshot(state.snapshot())
        .active_downloads
        .is_empty());
}

#[test]
fn frozen_download_checks_attachment_identity_and_legacy_metadata() {
    use crate::model::tg::args::atg_download::TgMediaIdentity::{Document, Photo};
    let mut record = download_record(21, Some(90), "image", vec![]);
    record.size = Some(4);
    record.source_media = Some(Document(i64::MAX));
    let mut data = serde_json::to_value(&record).unwrap();
    assert_eq!(data["source_media"]["document"], "9223372036854775807");
    let restored: TgDownloadRecord = serde_json::from_value(data.clone()).unwrap();
    let check = |id, group, media, kind, size| {
        source::check_download_source(&restored, id, group, media, kind, size)
    };
    let original = Document(i64::MAX);
    assert!(check(21, Some(90), original, "image", Some(4)).is_ok());
    for replacement in [Document(42), Photo(i64::MAX)] {
        assert!(check(21, Some(90), replacement, "image", Some(4)).is_err());
    }
    assert!(check(22, Some(90), original, "image", Some(4)).is_err());
    assert!(check(21, None, original, "image", Some(4)).is_err());
    assert!(check(21, Some(90), original, "video", Some(4)).is_err());
    assert!(check(21, Some(90), original, "image", None).is_err());
    data.as_object_mut().unwrap().remove("source_media");
    let legacy: TgDownloadRecord = serde_json::from_value(data).unwrap();
    assert!(legacy.source_media.is_none());
    assert!(
        source::check_download_source(&legacy, 21, Some(90), original, "image", Some(4)).is_ok()
    );
    assert!(
        source::check_download_source(&legacy, 21, Some(90), original, "image", Some(3)).is_err()
    );
}

#[test]
fn file_checks_skip_old_history_and_confirmed_cleanup_only() {
    let mut state = running_state();
    let mut records = vec![
        download_record(15, None, "file", vec![]),
        download_record(21, None, "video", vec![501]),
        download_record(26, None, "file", vec![]),
    ];
    for item in &mut records {
        item.local_path = None;
    }
    state.records = Arc::new(records.into());
    state.task.rules.publish_mode = "album".into();
    state.task.rules.cleanup_local_files = true;
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_ok());
    state.task.rules.preview_enabled = true;
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_err());
    let video = &mut Arc::make_mut(&mut state.records)[1];
    video.preview_published = true;
    video.preview_root_message_id = Some(901);
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_ok());
    state.task.rules.cleanup_local_files = false;
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_err());
    state.task.rules.preview_enabled = false;
    state.task.rules.publish_mode = "forward".into();
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_ok());
}

#[tokio::test]
async fn sequential_download_waits_for_slow_writer_and_keeps_last_short_chunk() {
    use std::cell::Cell;
    use tokio::io::AsyncReadExt;

    let (writer, mut reader) = tokio::io::duplex(1);
    let requested = Cell::new(0);
    let mut chunks = [b"abcd".to_vec(), b"efgh".to_vec(), b"i".to_vec()].into_iter();
    let stream = futures::stream::poll_fn(|_| {
        requested.set(requested.get() + 1);
        std::task::Poll::Ready(chunks.next().map(Ok))
    });
    let copy = fetch::write_media_chunks(writer, stream);
    tokio::pin!(copy);
    // One byte fits. The remaining three must drain before pulling chunk 2.
    assert!(futures::poll!(&mut copy).is_pending());
    assert_eq!(requested.get(), 1);
    let mut output = [0; 9];
    let (written, read) = tokio::join!(copy, reader.read_exact(&mut output));
    written.unwrap();
    assert_eq!(read.unwrap(), 9);
    assert_eq!(&output, b"abcdefghi");
    assert_eq!(requested.get(), 4); // Three chunks and EOF.
}

#[tokio::test]
async fn sequential_download_stops_on_write_failure_and_cleans_only_partial_file() {
    use tokio::io::AsyncWriteExt;

    let dir = std::env::temp_dir().join(format!(
        "tgdown-io-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    tokio::fs::create_dir(&dir).await.unwrap();
    let path = dir.join("media.mp4");
    let tmp = download_temporary_path(&path, 7, true);
    tokio::fs::write(&path, b"original").await.unwrap();
    let requested = std::cell::Cell::new(0);
    let result = fetch::transfer_media(None, &tmp, || async {
        let mut partial = tokio::fs::File::create(&tmp).await?;
        partial.write_all(b"partial").await?;
        partial.flush().await?;
        drop(partial);
        // A read-only file deterministically fails writes even when running as root.
        let readonly = tokio::fs::File::open(&tmp).await?;
        let stream = futures::stream::poll_fn(|_| {
            requested.set(requested.get() + 1);
            std::task::Poll::Ready(Some(Ok(vec![1, 2, 3])))
        });
        fetch::write_media_chunks(readonly, stream).await
    })
    .await;
    assert!(result.is_err());
    assert_eq!(requested.get(), 1);
    assert!(!tmp.exists());
    assert_eq!(tokio::fs::read(&path).await.unwrap(), b"original");
    tokio::fs::remove_dir_all(&dir).await.unwrap();
}

#[tokio::test]
async fn pause_wins_before_rename_for_both_download_modes_without_touching_completed_media() {
    let dir = std::env::temp_dir().join(format!("tgdown-pause-{}", rand::random::<u64>()));
    tokio::fs::create_dir(&dir).await.unwrap();
    let path = dir.join("media.mp4");
    tokio::fs::write(&path, b"original").await.unwrap();
    for sequential in [false, true] {
        let tmp = download_temporary_path(&path, 7, sequential);
        tokio::fs::write(&tmp, b"partial").await.unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let done = fetch::commit_download(&tmp, &path, Some(7), Ok(true), &cancel)
            .await
            .unwrap();
        assert!(!done);
        assert!(!tmp.exists());
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"original");
    }
    let tmp = download_temporary_path(&path, 7, false);
    tokio::fs::write(&tmp, b"partial").await.unwrap();
    let cancel = CancellationToken::new();
    let error = Err(Error::Message("network failure".into()));
    assert!(fetch::commit_download(&tmp, &path, None, error, &cancel)
        .await
        .is_err());
    assert_eq!(tokio::fs::read(&tmp).await.unwrap(), b"partial");
    tokio::fs::write(&tmp, b"complete").await.unwrap();
    assert!(
        fetch::commit_download(&tmp, &path, Some(8), Ok(true), &cancel)
            .await
            .unwrap()
    );
    assert_eq!(tokio::fs::read(&path).await.unwrap(), b"complete");
    tokio::fs::remove_dir_all(dir).await.unwrap();
}

#[tokio::test]
async fn transfer_retries_only_transient_download_failures_and_honors_pause() {
    use grammers_mtsender::{InvocationError, RpcError};
    use std::io::{Error as IoError, ErrorKind};
    let rpc = |code| {
        InvocationError::Rpc(RpcError {
            code,
            name: "TEST".into(),
            value: None,
            caused_by: None,
        })
    };
    for code in [400, 401, 403, 420, 429] {
        assert!(!fetch::transient_transfer_error(&rpc(code)));
    }
    assert!(fetch::transient_transfer_error(&InvocationError::Io(
        IoError::other(rpc(503))
    )));
    assert!(!fetch::transient_transfer_error(&InvocationError::Io(
        ErrorKind::PermissionDenied.into()
    )));
    let mut state = running_state();
    state.task.task_id = -3211;
    state.task.rules.retry_limit = 1;
    let mut task = state.task.clone();
    let id = task.task_id;
    registry::test_tasks().await.insert(id, state);
    let tmp =
        std::env::temp_dir().join(format!("tgdown-transfer-{}-test.part", std::process::id()));
    let mut calls = 0;
    let completed = fetch::transfer_media(Some(&task), &tmp, || {
        calls += 1;
        std::future::ready(if calls == 1 {
            std::fs::write(&tmp, b"partial").unwrap();
            Err(InvocationError::Io(ErrorKind::ConnectionReset.into()))
        } else {
            assert!(!tmp.exists());
            Ok(())
        })
    })
    .await
    .unwrap();
    assert!(completed);
    assert_eq!(calls, 2);
    for (limit, code, expected) in [(0, 500, 1), (1, 500, 2), (3, 403, 1)] {
        task.rules.retry_limit = limit;
        let mut attempts = 0;
        let result = fetch::transfer_media(Some(&task), &tmp, || {
            attempts += 1;
            std::future::ready(Err(rpc(code)))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(attempts, expected);
    }
    let mut attempts = 0;
    let completed = fetch::transfer_media(Some(&task), &tmp, || {
        attempts += 1;
        async move {
            registry::test_tasks()
                .await
                .get_mut(&id)
                .unwrap()
                .pause_requested = true;
            Err(rpc(503))
        }
    })
    .await
    .unwrap();
    assert!(!completed);
    assert_eq!(attempts, 1);
    registry::test_tasks().await.remove(&id);
}

#[test]
fn deduplication_requires_a_regular_complete_file() {
    let path = std::env::temp_dir().join(format!("tgdown-length-{}", std::process::id()));
    assert!(!file_complete(&std::env::temp_dir(), None));
    std::fs::write(&path, b"").unwrap();
    assert!(!file_complete(&path, None));
    std::fs::write(&path, b"123").unwrap();
    assert!(!file_complete(&path, Some(4)));
    assert!(file_complete(&path, Some(3)));
    std::fs::remove_file(&path).unwrap();
    assert!(!file_complete(&path, Some(3)));
}

#[test]
fn sticker_documents_keep_their_mime_and_filter_class() {
    use grammers_client::media::Media;
    use grammers_tl_types as tl;
    for (mime, expected) in [
        ("image/webp", "webp"),
        ("video/webm", "webm"),
        ("application/x-tgsticker", "tgs"),
        ("application/octet-stream", "bin"),
    ] {
        for named in [true, false] {
            let mut attributes = vec![tl::types::DocumentAttributeSticker {
                mask: false,
                alt: String::new(),
                stickerset: tl::enums::InputStickerSet::Empty,
                mask_coords: None,
            }
            .into()];
            if named {
                attributes.push(
                    tl::types::DocumentAttributeFilename {
                        file_name: format!("example.{expected}"),
                    }
                    .into(),
                );
            }
            let doc = tl::types::Document {
                id: 121,
                access_hash: 0,
                file_reference: vec![],
                date: 0,
                mime_type: mime.into(),
                size: 22,
                thumbs: None,
                video_thumbs: None,
                dc_id: 1,
                attributes,
            };
            let media = Media::from_raw(
                tl::types::MessageMediaDocument {
                    nopremium: false,
                    spoiler: false,
                    video: false,
                    round: false,
                    voice: false,
                    document: Some(doc.into()),
                    alt_documents: None,
                    video_cover: None,
                    video_timestamp: None,
                    ttl_seconds: None,
                }
                .into(),
            )
            .unwrap();
            let (name, kind, len, id) = source::media_info(&media).unwrap();
            assert_eq!(kind, "sticker");
            assert_eq!(
                name,
                format!("{}.{expected}", if named { "example" } else { "sticker" })
            );
            assert_eq!(len, Some(22));
            assert_eq!(id, TgMediaIdentity::Document(121));
        }
    }
}

#[test]
fn overlapping_pause_and_detail_preserve_their_records_across_download_outcomes() {
    exercise_overlapping_history(1024);
}

#[test]
#[ignore = "isolated large pause and detail memory probe"]
fn profile_overlapping_history() {
    exercise_overlapping_history(100_000);
}

fn exercise_overlapping_history(n: usize) {
    use crate::service::tg::test_fixtures::media_item;
    let mut s = running_state();
    s.records = Arc::new(
        (1..=n)
            .map(|i| {
                let mut r = download_record(i as i32, None, "video", vec![]);
                r.status = "pending".into();
                r.caption = "x".repeat(512);
                r
            })
            .collect(),
    );
    let positions = [0, n / 4, n / 2, n - 1];
    let expected = positions.map(|i| records::start_download(&mut s, i).unwrap().unwrap().0);
    let pause = super::super::state::pause_transition(&s, true).unwrap();
    let detail = s.records.clone();
    let item = media_item(n as i32, "");
    let start = std::time::Instant::now();
    for ((position, original), outcome) in positions.into_iter().zip(&expected).zip([
        records::DownloadOutcome::Cached {
            path: "cached".into(),
            size: 42,
        },
        records::DownloadOutcome::Failed("interrupted".into()),
        records::DownloadOutcome::Paused,
        records::DownloadOutcome::Downloaded {
            source_cover_cached: false,
            item: &item,
            size: Some(80),
        },
    ]) {
        records::end_download(&mut s, position, original, outcome).unwrap();
    }
    eprintln!("PAUSE records={n} elapsed={:?}", start.elapsed());
    assert_eq!(
        positions.map(|i| s.records[i].status.as_str()),
        ["skipped", "failed", "pending", "downloaded"]
    );
    for i in positions {
        assert_eq!(pause.records[i].status, "downloading");
        assert_eq!(detail[i].status, "downloading");
    }
    assert!(Arc::ptr_eq(&detail, &pause.records));
    assert!(s.active_downloads.is_empty());
    super::super::state::apply_control(&mut s, pause);
    assert!(s.download_cancel.is_cancelled());
    assert_eq!(s.records[n - 1].status, "downloaded");
    assert_eq!(s.records[0].size, Some(42));
}

#[test]
fn telegram_video_hint_survives_queueing_cache_hits_and_restoration() {
    use crate::service::tg::test_fixtures::media_item;
    use grammers_client::media::Media;
    use grammers_tl_types as tl;
    let video = tl::types::DocumentAttributeVideo {
        round_message: false,
        supports_streaming: false,
        nosound: false,
        duration: 3.0,
        w: 240,
        h: 160,
        preload_prefix_size: None,
        video_start_ts: None,
        video_codec: None,
    };
    let source = |video, attributes| {
        let doc = tl::types::Document {
            id: 121,
            access_hash: 0,
            file_reference: vec![],
            date: 0,
            mime_type: "video/mp4".into(),
            size: 22,
            thumbs: None,
            video_thumbs: None,
            dc_id: 1,
            attributes,
        };
        Media::from_raw(
            tl::types::MessageMediaDocument {
                nopremium: false,
                spoiler: false,
                video,
                round: false,
                voice: false,
                document: Some(doc.into()),
                alt_documents: None,
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
            }
            .into(),
        )
        .unwrap()
    };
    assert!(!source::telegram_video(&source(false, vec![])));
    assert!(source::telegram_video(&source(true, vec![])));
    assert!(!source::telegram_video(&source(
        true,
        vec![tl::enums::DocumentAttribute::Animated]
    )));
    let post = source(false, vec![video.into()]);
    let mut item = media_item(16, "");
    item.source_tg_video = source::telegram_video(&post);
    item.source_media = Some(TgMediaIdentity::Document(121));
    let mut state = running_state();
    records::stage_page(&mut state, vec![item], Some(16), false, None).unwrap();
    let before = state.records[0].clone();
    assert!(before.source_tg_video);
    records::end_download(
        &mut state,
        0,
        &before,
        records::DownloadOutcome::Cached {
            path: "cache.mp4".into(),
            size: 22,
        },
    )
    .unwrap();
    let mut snapshot = serde_json::to_value(&state.records[0]).unwrap();
    assert!(
        serde_json::from_value::<TgDownloadRecord>(snapshot.clone())
            .unwrap()
            .source_tg_video
    );
    snapshot.as_object_mut().unwrap().remove("source_tg_video");
    assert!(
        !serde_json::from_value::<TgDownloadRecord>(snapshot)
            .unwrap()
            .source_tg_video
    );
}
