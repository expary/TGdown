fn upload_item(record: &TgDownloadRecord) -> PreparedMedia {
    PreparedMedia {
        message_id: record.message_id,
        processed_path: PathBuf::from(record.local_path.as_ref().unwrap()),
        file_name: format!("upload-{}.bin", record.message_id),
        media_type: record.media_type.clone(),
        caption: Caption::source(record),
        source_cover: None,
        video: None,
        processed_size: None,
        checksum: None,
        checksum_algorithm: None,
    }
}

fn set_upload_size(item: &PreparedMedia, size: u64) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(&item.processed_path)
        .unwrap()
        .set_len(size)
        .unwrap();
}

#[tokio::test]
async fn bot_upload_checks_exact_limits_on_path_and_on_open_file() {
    let dir = TempDir::new();
    let item = upload_item(&file_record(&dir, 89, "file"));
    for (host, limit) in [
        ("https://API.TELEGRAM.ORG:443/api", CLOUD_UPLOAD_LIMIT),
        ("http://localhost/api.telegram.org", LOCAL_UPLOAD_LIMIT),
    ] {
        let mut request = BotUpload::new(host);
        set_upload_size(&item, limit);
        request.preflight(&item).await.unwrap();
        drop(request.part(&item).await.unwrap());
        set_upload_size(&item, limit + 1);
        assert!(request.preflight(&item).await.is_err());
        assert!(request.part(&item).await.is_err());
    }
}

#[tokio::test]
async fn bot_upload_rejects_the_last_oversize_member_before_a_title_or_any_prior_album() {
    let dir = TempDir::new();
    let mut task = filter_task();
    let (publisher, requests, server) = mock_publisher(vec![]).await;
    for mode in ["text_reply", "individual", "album", "cover_reply"] {
        task.rules.publish_mode = mode.into();
        task.rules.video_send_mode = "document".into();
        task.rules.cover_source = "original".into();
        task.rules.cover_layout = "original".into();
        let mut batch = (1..=12)
            .map(|id| {
                file_record(
                    &dir,
                    id,
                    if mode == "cover_reply" {
                        if id == 1 {
                            "image"
                        } else {
                            "video"
                        }
                    } else {
                        "file"
                    },
                )
            })
            .collect::<Vec<_>>();
        batch[0].caption = "title".into();
        let media = batch.iter().map(upload_item).collect::<Vec<_>>();
        set_upload_size(&media[11], LOCAL_UPLOAD_LIMIT + 1);
        let log = Checkpoints::default();
        let err = publish_prepared(&task, &publisher, &mut batch, &media, &log)
            .await
            .unwrap_err();
        assert_eq!(err.source, Some(12), "{mode}: {err}");
        assert!(err
            .to_string()
            .contains(&(LOCAL_UPLOAD_LIMIT + 1).to_string()));
        assert!(requests.lock().unwrap().is_empty());
        assert!(media.iter().all(|m| m.processed_path.exists()));
        assert!(batch
            .iter()
            .all(|r| r.published_message_ids.is_empty() && !r.cover_published));
    }
    server.abort();
}

#[tokio::test]
async fn bot_upload_checks_only_selected_covers_and_unconfirmed_members() {
    let dir = TempDir::new();
    for mode in ["cover_reply", "individual"] {
        let mut task = filter_task();
        task.rules.publish_mode = mode.into();
        task.rules.cover_source = "original".into();
        task.rules.cover_layout = "original".into();
        task.rules.cover_count = 1;
        let mut batch = [
            file_record(&dir, 75, "image"),
            file_record(&dir, 76, "image"),
        ];
        if mode == "individual" {
            batch[1].published_message_ids.push(31);
        }
        let media = batch.iter().map(upload_item).collect::<Vec<_>>();
        set_upload_size(&media[1], LOCAL_UPLOAD_LIMIT + 1);
        let (publisher, requests, server) = mock_publisher(vec![reply(32)]).await;
        assert!(publish_prepared(
            &task,
            &publisher,
            &mut batch,
            &media,
            &Checkpoints::default()
        )
        .await
        .unwrap());
        assert_eq!(requests.lock().unwrap().len(), 1);
        server.abort();
    }
}

#[tokio::test]
async fn bot_upload_waits_for_single_and_album_receipts_then_releases_every_scope() {
    use axum::{body::Bytes, routing::post, Router};
    use tokio::sync::Notify;
    let dir = TempDir::new();
    for count in [1, 2] {
        for outcome in ["ok", "invalid", "timeout", "cancel"] {
            let read = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let (arrived, permit) = (read.clone(), release.clone());
            let server = Router::new().route(
                "/{bot}/{method}",
                post(move |body: Bytes| {
                    let (arrived, permit) = (arrived.clone(), permit.clone());
                    async move {
                        assert!(!body.is_empty());
                        arrived.notify_one();
                        permit.notified().await;
                        if outcome == "invalid" {
                            reply(0)
                        } else if count == 1 {
                            reply(11)
                        } else {
                            album(11..13)
                        }
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let handle = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
            let items = (0..count)
                .map(|n| upload_item(&file_record(&dir, 20 + n, "file")))
                .collect::<Vec<_>>();
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(if outcome == "timeout" {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs(5)
                })
                .build()
                .unwrap();
            let task = -70010;
            let request = tokio::spawn(transfer::in_task(task, async move {
                let rules = TgTemplateRules::default();
                if count == 1 {
                    send_one(
                        &client,
                        &base,
                        "fixture",
                        "-123",
                        &items[0],
                        Caption::empty(),
                        None,
                        &rules,
                    )
                    .await
                    .map(Publication::single)
                } else {
                    send_album(
                        &client, &base, "fixture", "-123", &items, None, None, &rules,
                    )
                    .await
                }
            }));
            tokio::time::timeout(Duration::from_secs(4), read.notified())
                .await
                .unwrap();
            let meter = transfer::progress(task).expect("body reader dropped before confirmation");
            assert_eq!(meter.transferred_bytes, 7 * count as u64);
            assert_eq!(meter.total_bytes, Some(meter.transferred_bytes));
            assert_eq!(meter.bytes_per_second, 0);
            assert_eq!(meter.phase, "uploading");
            assert!(transfer::progress(task - 1).is_none());
            if outcome == "cancel" {
                request.abort();
                assert!(request.await.unwrap_err().is_cancelled());
            } else {
                if outcome != "timeout" {
                    release.notify_one();
                }
                let result = request.await.unwrap();
                assert_eq!(
                    result.is_ok(),
                    outcome == "ok",
                    "{count} {outcome}: {result:?}"
                );
            }
            assert!(transfer::progress(task).is_none());
            release.notify_one();
            handle.abort();
        }
    }
}

#[tokio::test]
async fn sticker_upload_preserves_bytes_and_repairs_legacy_webp_names() {
    use std::io::{Cursor, Write};
    let mut webp = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(24, 24, image::Rgb([7u8, 115, 165]))
        .write_to(&mut webp, ImageFormat::WebP)
        .unwrap();
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(br#"{"v":"5.5.2","w":512,"h":512,"fr":30,"ip":0,"op":30,"layers":[]}"#)
        .unwrap();
    let tgs = gzip.finish().unwrap();
    for (ext, mime, bytes) in [
        ("webp", "image/webp", &webp.get_ref()[..]),
        ("tgs", "application/x-tgsticker", &tgs[..]),
        ("bin", "application/octet-stream", &b"unknown"[..]),
    ] {
        check_sticker_upload(ext, mime, bytes).await;
    }
}

#[tokio::test]
#[ignore = "requires local ffmpeg; no Telegram account needed"]
async fn real_webm_sticker_keeps_its_document_type_and_repairs_old_names() {
    let dir = TempDir::new();
    let video = fixture_video(
        &dir,
        "sticker.webm",
        "color=c=blue:s=64x64:r=6:d=1",
        &["-c:v", "libvpx"],
    )
    .await;
    check_sticker_upload("webm", "video/webm", &std::fs::read(video).unwrap()).await;
}

#[tokio::test]
async fn incomplete_stickers_never_reach_the_send_journal() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "individual".into();
    for bytes in [&b"RIFF0000WEBPsample"[..], &b"\x1f\x8b\x08sticker"[..]] {
        let mut record = file_record(&dir, 41, "sticker");
        record.original_file_name = "sticker.webp".into();
        std::fs::write(record.local_path.as_ref().unwrap(), bytes).unwrap();
        let mut batch = vec![record];
        let prepared = prepare_media(&task, &batch).await.unwrap();
        let (publisher, requests, server) = mock_publisher(vec![reply(72)]).await;
        let journal = Checkpoints::default();
        assert!(
            publish_prepared(&task, &publisher, &mut batch, &prepared, &journal)
                .await
                .is_err()
        );
        assert!(requests.lock().unwrap().is_empty());
        assert!(journal.saved.lock().unwrap().is_empty());
        server.abort();
    }
}

async fn check_sticker_upload(ext: &str, mime: &str, bytes: &[u8]) {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "individual".into();
    for legacy in [false, true] {
        let mut record = file_record(&dir, 41, "sticker");
        record.original_file_name = if legacy {
            "sticker.webp".into()
        } else {
            format!("example.{ext}")
        };
        std::fs::write(record.local_path.as_ref().unwrap(), bytes).unwrap();
        let mut batch = vec![record];
        let prepared = prepare_media(&task, &batch).await.unwrap();
        let expected = format!("{}.{ext}", if legacy { "sticker" } else { "example" });
        assert_eq!(prepared[0].file_name, expected);
        assert_eq!(std::fs::read(&prepared[0].processed_path).unwrap(), bytes);
        let (publisher, requests, server) = mock_publisher(vec![reply(72)]).await;
        publish_prepared(
            &task,
            &publisher,
            &mut batch,
            &prepared,
            &Checkpoints::default(),
        )
        .await
        .unwrap();
        let log = requests.lock().unwrap();
        assert_eq!(log[0].0, "sendDocument");
        assert!(log[0].1.contains(&format!("filename=\"{expected}\"")));
        assert!(log[0].1.contains(&format!("Content-Type: {mime}")));
        server.abort();
    }
}
