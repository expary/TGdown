#[tokio::test]
async fn bot_album_uses_one_unique_file_part_per_photo() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.image_send_mode = "photo".into();
    let batch = (31..33)
        .map(|id| file_record(&dir, id, "image"))
        .collect::<Vec<_>>();
    let mut media = prepare_media(&task, &batch).await.unwrap();
    for item in &mut media {
        preflight(item, &task.rules, true).await.unwrap();
    }
    let (publisher, requests, handle) = mock_publisher(vec![album(701..703)]).await;
    let target = Destination {
        publisher: &publisher,
        account: 2,
        chat_id: "-1001",
        chat_type: "group",
        rules: &task.rules,
    };
    let ids = target.send(&media, "album", None).await.unwrap();
    assert_eq!(ids, vec![701, 702]);
    let log = requests.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].0, "sendMediaGroup");
    for number in [0, 1] {
        assert_eq!(
            log[0].1.matches(&format!(r#"name="file{number}""#)).count(),
            1
        );
        assert_eq!(
            log[0].1.matches(&format!("attach://file{number}")).count(),
            1
        );
    }
    assert!(!log[0].1.contains("thumbnail0"));
    handle.abort();
}

#[tokio::test]
async fn photo_classifier_keeps_wide_images_as_documents() {
    let dir = TempDir::new();
    let path = dir.0.join("panorama.jpg");
    image::RgbImage::from_pixel(420, 12, image::Rgb([10, 20, 30]))
        .save_with_format(&path, ImageFormat::Jpeg)
        .unwrap();
    let mut item = PreparedMedia {
        message_id: 77,
        processed_path: path,
        source_cover: None,
        video: None,
        file_name: "panorama.jpg".into(),
        media_type: "image".into(),
        caption: String::new(),
        checksum: None,
        checksum_algorithm: None,
    };
    photo::classify(&mut item).await.unwrap();
    assert_eq!(item.media_type, "file");
    assert_eq!(item.file_name, "panorama.jpg");
}

async fn fixture_video(dir: &TempDir, name: &str, filter: &str, options: &[&str]) -> PathBuf {
    let file = dir.0.join(name);
    let output = Command::new("ffmpeg")
        .args([
            "-v", "error", "-nostdin", "-f", "lavfi", "-i", filter, "-c:v", "libx264", "-pix_fmt",
            "yuv420p", "-threads", "1",
        ])
        .args(options)
        .arg(&file)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    file
}

fn check_poster_jpeg(
    posters: &video::Posters,
    cover: (u32, u32),
    thumb: (u32, u32),
) -> image::RgbImage {
    let read = |bytes: &[u8]| {
        assert_eq!(image::guess_format(bytes).unwrap(), ImageFormat::Jpeg);
        image::load_from_memory(bytes).unwrap().into_rgb8()
    };
    let full = read(&posters.cover);
    assert_eq!(full.dimensions(), cover);
    assert_eq!(read(&posters.thumbnail).dimensions(), thumb);
    assert!(posters.thumbnail.len() < 200_000);
    eprintln!(
        "JPEG cover {cover:?} ({} B), thumbnail {thumb:?} ({} B)",
        posters.cover.len(),
        posters.thumbnail.len()
    );
    full
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_video_display_rotation_survives_preview_transcode_and_bot_album() {
    let dir = TempDir::new();
    let land = fixture_video(
        &dir,
        "land.mp4",
        "color=c=red:s=400x300:r=5:d=2,drawbox=x=200:y=0:w=200:h=300:color=blue:t=fill",
        &[],
    )
    .await;
    let rotated = dir.0.join("rotated.mp4");
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-display_rotation:v:0", "90", "-i"])
        .arg(&land)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&rotated)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "rotation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let source_bytes = std::fs::read(&rotated).unwrap();
    let info = Video::probe(&rotated).await.unwrap();
    assert_eq!(
        (info.width, info.height, info.silent, info.streaming),
        (300, 400, true, true)
    );
    let pair = info.posters(&rotated, None).await.unwrap();
    let cover = check_poster_jpeg(&pair, (300, 400), (240, 320));
    assert!(
        cover.get_pixel(150, 40).0[2] > 220 && cover.get_pixel(150, 350).0[0] > 220,
        "direction must match the display matrix"
    );
    let mut task = filter_task();
    task.rules.video_mode = "transcode".into();
    task.rules.video_width = 180;
    let output = dir.0.join("transcode.mp4");
    let preview = dir.0.join("preview.mp4");
    process_video(&rotated, &output, &task, "transcode")
        .await
        .unwrap();
    create_preview_video(&rotated, &preview, 1).await.unwrap();
    for (file, dims) in [(&output, (180, 240)), (&preview, (300, 400))] {
        let video = Video::probe(file).await.unwrap();
        assert_eq!(
            (video.width, video.height),
            dims,
            "double rotation in {file:?}"
        );
        assert!(video.streaming);
        let pair = video.posters(file, None).await.unwrap();
        let img = image::load_from_memory(&pair.cover).unwrap().into_rgb8();
        assert!(
            img.get_pixel(dims.0 / 2, dims.1 / 4).0[2] > 215
                && img.get_pixel(dims.0 / 2, dims.1 * 3 / 4).0[0] > 215
        );
    }
    task.rules.video_mode = "original".into();
    task.rules.publish_mode = "album".into();
    let mut batch = vec![
        file_record(&dir, 1, "video"),
        file_record(&dir, 2, "image"),
        file_record(&dir, 3, "video"),
    ];
    for (index, path) in [(0, &rotated), (2, &land)] {
        batch[index].local_path = Some(path.to_string_lossy().into_owned());
        batch[index].original_file_name = format!("sample-{index}.mov");
    }
    batch[0].caption = "仅首条保留这个标题".into();
    let media = prepare_media(&task, &batch).await.unwrap();
    let journal = Checkpoints::default();
    let (publisher, requests, handle) = mock_publisher(vec![album(801..804), reply(805)]).await;
    assert!(
        publish_prepared(&task, &publisher, &mut batch, &media, &journal)
            .await
            .unwrap()
    );
    assert_eq!(
        batch
            .iter()
            .map(|r| r.published_message_ids[0])
            .collect::<Vec<_>>(),
        [801, 802, 803]
    );
    let mut single = vec![batch[0].clone()];
    single[0].published_message_ids.clear();
    assert!(
        publish_prepared(&task, &publisher, &mut single, &media, &journal)
            .await
            .unwrap()
    );
    assert_eq!(single[0].published_message_ids, [805]);
    {
        let log = requests.lock().unwrap();
        assert_eq!(log.len(), 2);
        let (method, body) = &log[0];
        assert_eq!(method, "sendMediaGroup");
        let payload = body
            .split_once("name=\"media\"\r\n\r\n")
            .unwrap()
            .1
            .split_once("\r\n")
            .unwrap()
            .0;
        let entries: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(entries[1], json!({"type":"photo","media":"attach://file1"}));
        assert!(!body.contains("thumbnail1") && !body.contains("cover1"));
        assert_eq!(body.matches("仅首条保留这个标题").count(), 1);
        for (i, w, h, streaming) in [(0, 300, 400, true), (2, 400, 300, false)] {
            let item = &entries[i];
            assert_eq!(item["type"], "video");
            assert_eq!(item["width"], w);
            assert_eq!(item["height"], h);
            assert_eq!(item["duration"], 2);
            assert_eq!(item["supports_streaming"], streaming);
            for key in ["thumbnail", "cover"] {
                let name = format!("{key}{i}");
                assert_eq!(item[key], format!("attach://{name}"));
                assert_eq!(
                    body.matches(&format!("name=\"{name}\"; filename=\"{name}.jpg\""))
                        .count(),
                    1
                );
            }
            assert!(body.contains(&format!("filename=\"sample-{i}.mp4\"")));
        }
        assert_eq!(body.matches("Content-Type: video/mp4").count(), 2);
        let (method, body) = &log[1];
        assert_eq!(method, "sendVideo");
        for (key, value) in [
            ("width", "300"),
            ("height", "400"),
            ("duration", "2"),
            ("supports_streaming", "true"),
        ] {
            assert!(
                body.contains(&format!("name=\"{key}\"\r\n\r\n{value}\r\n")),
                "{key}"
            );
        }
        for key in ["thumbnail", "cover"] {
            assert_eq!(
                body.matches(&format!("name=\"{key}\"; filename=\"{key}.jpg\""))
                    .count(),
                1
            );
        }
    }
    assert_eq!(std::fs::read(&rotated).unwrap(), source_bytes);
    assert_eq!(
        std::fs::read(&media[0].processed_path).unwrap(),
        source_bytes
    );
    handle.abort();
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_portrait_sar_dark_intros_and_external_cover_selection() {
    let dir = TempDir::new();
    let clip = fixture_video(&dir,"portrait.mp4",
        "color=c=black:s=720x1280:r=10:d=2,drawbox=color=white:w=8:h=8:t=fill,drawbox=w=iw:h=ih:color=lime:t=fill:enable='gte(t,0.7)'",
        &["-movflags","+faststart"]).await;
    let video = Video::probe(&clip).await.unwrap();
    assert!(video.streaming && video.silent);
    let frames = video.posters(&clip, None).await.unwrap();
    let full = check_poster_jpeg(&frames, (720, 1280), (180, 320));
    assert!(
        full.get_pixel(300, 300).0[1] > 215,
        "should prefer visible frame to near-black intro"
    );
    let custom = dir.0.join("custom.jpg");
    image::RgbImage::from_pixel(160, 160, image::Rgb([250, 5, 10]))
        .save(&custom)
        .unwrap();
    let pair = video.posters(&clip, Some(&custom)).await.unwrap();
    let full = check_poster_jpeg(&pair, (720, 1280), (180, 320));
    assert!(
        full.get_pixel(360, 640).0[0] > 220 && full.get_pixel(360, 25).0[0] < 45,
        "custom cover must be centered, not stretched"
    );
    std::fs::write(&custom, b"broken").unwrap();
    let pair = video.posters(&clip, Some(&custom)).await.unwrap();
    assert_eq!(
        pair.thumbnail, frames.thumbnail,
        "corrupt cache must fall back to the matching source"
    );
    let sar = fixture_video(
        &dir,
        "sar.mp4",
        "color=c=blue:s=720x576:r=4:d=1,setsar=64/45",
        &[],
    )
    .await;
    let info = Video::probe(&sar).await.unwrap();
    assert_eq!(
        (info.width, info.height, info.streaming),
        (1024, 576, false)
    );
    let pair = info.posters(&sar, None).await.unwrap();
    check_poster_jpeg(&pair, (1024, 576), (320, 180));
    let preview = dir.0.join("square-pixels.mp4");
    create_preview_video(&sar, &preview, 1).await.unwrap();
    let normalized = Video::probe(&preview).await.unwrap();
    assert_eq!(
        (normalized.width, normalized.height, normalized.streaming),
        (1024, 576, true)
    );
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_single_frame_and_non_mp4_use_their_own_type_and_content() {
    let dir = TempDir::new();
    let clip = fixture_video(
        &dir,
        "single.mp4",
        "color=c=red:s=96x64:r=10:d=1",
        &["-frames:v", "1"],
    )
    .await;
    let video = Video::probe(&clip).await.unwrap();
    let frames = video.posters(&clip, None).await.unwrap();
    check_poster_jpeg(&frames, (96, 64), (96, 64));
    let jpg = dir.0.join("extracted.jpg");
    std::fs::write(jpg.with_extension("part.jpg"), b"stale").unwrap();
    extract_cover_at(&clip, &video, &jpg, 0.09, 0)
        .await
        .unwrap();
    let img = image::open(&jpg).unwrap().into_rgb8();
    assert_eq!(img.dimensions(), (96, 64));
    assert!(img.get_pixel(20, 20).0[0] > 220);
    let mkv = fixture_video(&dir, "movie.mkv", "color=c=blue:s=144x80:r=8:d=1", &[]).await;
    let renamed = dir.0.join("misleading.mp4");
    std::fs::rename(&mkv, &renamed).unwrap();
    let mut task = filter_task();
    task.rules.publish_mode = "individual".into();
    let mut batch = vec![file_record(&dir, 1, "video")];
    batch[0].local_path = Some(renamed.to_string_lossy().into_owned());
    batch[0].original_file_name = "movie.mp4".into();
    let media = prepare_media(&task, &batch).await.unwrap();
    let mut account = media[0].clone();
    preflight(&mut account, &task.rules, false).await.unwrap();
    assert_eq!(account.video.unwrap().mime, "video/x-matroska");
    assert_eq!(account.file_name, "movie.mkv");
    let (publisher, requests, handle) = mock_publisher(vec![reply(601)]).await;
    assert!(publish_prepared(
        &task,
        &publisher,
        &mut batch,
        &media,
        &Checkpoints::default()
    )
    .await
    .unwrap());
    let log = requests.lock().unwrap();
    assert_eq!(log[0].0, "sendDocument");
    assert!(log[0]
        .1
        .contains("name=\"disable_content_type_detection\"\r\n\r\ntrue"));
    assert!(log[0].1.contains("filename=\"movie.mkv\""));
    assert!(!log[0].1.contains("video/mp4"));
    handle.abort();
}

#[test]
fn jpeg_orientation_is_applied_before_resizing_and_alpha_is_composited_only_for_jpeg() {
    let dir = TempDir::new();
    let src = dir.0.join("rotated.jpg");
    let pixels = image::RgbImage::from_fn(18, 24, |x, _| {
        if x < 9 {
            image::Rgb([240u8, 10, 10])
        } else {
            image::Rgb([5, 5, 240])
        }
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 98)
        .encode_image(&pixels)
        .unwrap();
    let mut exif=b"Exif\0\0II\x2a\x00\x08\x00\x00\x00\x01\x00\x12\x01\x03\x00\x01\x00\x00\x00\x06\x00\x00\x00\x00\x00\x00\x00".to_vec();
    let mut marker = vec![0xff, 0xe1];
    marker.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    marker.append(&mut exif);
    jpeg.splice(2..2, marker);
    std::fs::write(&src, &jpeg).unwrap();
    let decoded = decode_image(&src, "test", Some(1 << 20))
        .unwrap()
        .into_rgb8();
    assert_eq!(decoded.dimensions(), (24, 18));
    assert!(decoded.get_pixel(10, 2).0[0] > 200 && decoded.get_pixel(10, 15).0[2] > 200);
    let dst = dir.0.join("resized.png");
    convert_image(&src, &dst, 12, "png", 90).unwrap();
    assert_eq!(image::image_dimensions(&dst).unwrap(), (12, 9));
    assert_eq!(std::fs::read(&src).unwrap(), jpeg);
    let transparent = dir.0.join("transparent.png");
    image::RgbaImage::from_pixel(12, 12, image::Rgba([0, 0, 0, 0]))
        .save(&transparent)
        .unwrap();
    convert_image(&transparent, &dst, 0, "png", 90).unwrap();
    assert_eq!(
        image::open(&dst).unwrap().into_rgba8().get_pixel(5, 5).0[3],
        0
    );
    let jpg = dir.0.join("opaque.jpg");
    convert_image(&transparent, &jpg, 0, "jpg", 90).unwrap();
    assert!(image::open(&jpg)
        .unwrap()
        .into_rgb8()
        .get_pixel(5, 5)
        .0
        .iter()
        .all(|&v| v > 245));
}

#[tokio::test]
async fn recovery_keeps_animated_suffix_and_checks_unmodified_bytes() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "none".into();
    task.rules.image_format = "jpg".into();
    task.rules.filename_mode = "template".into();
    task.rules.filename_template = "clip.{index}".into();
    let mut batch = [
        file_record(&dir, 81, "image"),
        file_record(&dir, 82, "image"),
    ];
    let source = PathBuf::from(batch[1].local_path.as_deref().unwrap());
    image::RgbImage::from_pixel(12, 12, image::Rgb([4, 8, 12]))
        .save_with_format(&source, ImageFormat::Gif)
        .unwrap();
    let media = prepare_media(&task, &batch).await.unwrap();
    record_prepared(&mut batch, &media, &task.rules).unwrap();
    assert_eq!(media[0].file_name, "clip.1.jpg");
    assert_eq!(media[1].file_name, "clip.2.gif");
    for record in &batch {
        let original = Path::new(record.local_path.as_deref().unwrap());
        assert!(valid_local_copy(&task, record, &batch, original, true).unwrap());
    }
    std::fs::write(&media[1].processed_path, b"cut").unwrap();
    assert!(!valid_local_copy(&task, &batch[1], &batch, &source, false).unwrap());
    assert_ne!(std::fs::read(source).unwrap(), b"cut");
}

#[tokio::test]
async fn image_limits_and_document_groups_preserve_bytes_order_and_receipts() {
    assert!(photo::fits(5000, 5000, 10 * 1024 * 1024));
    assert!(!photo::fits(5001, 5000, 1));
    assert!(photo::fits(20, 1, 1));
    assert!(!photo::fits(21, 1, 1));
    assert!(!photo::fits(1, 1, 10 * 1024 * 1024 + 1));
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    let mut batch = (1..5)
        .map(|id| file_record(&dir, id, "image"))
        .collect::<Vec<_>>();
    let path = Path::new(batch[1].local_path.as_deref().unwrap());
    image::RgbImage::from_pixel(640, 16, image::Rgb([10, 20, 30]))
        .save_with_format(path, ImageFormat::Png)
        .unwrap();
    let gif_path = Path::new(batch[2].local_path.as_deref().unwrap());
    {
        let mut encoder =
            image::codecs::gif::GifEncoder::new(std::fs::File::create(gif_path).unwrap());
        for color in [[240u8, 10, 20, 255], [30, 40, 240, 255]] {
            encoder
                .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                    32,
                    32,
                    image::Rgba(color),
                )))
                .unwrap();
        }
    }
    let gif = std::fs::read(gif_path).unwrap();
    task.rules.image_format = "jpg".into();
    let converted = prepare_media(&task, &batch).await.unwrap();
    assert_eq!(converted[2].file_name, "3.gif");
    assert_eq!(std::fs::read(&converted[2].processed_path).unwrap(), gif);
    let mut generated = vec![];
    let cover = layout_cover(
        converted[2].processed_path.clone(),
        "landscape",
        1,
        &mut generated,
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(cover).unwrap(), gif);
    assert!(generated.is_empty());
    task.rules.image_format = "original".into();
    let media = prepare_media(&task, &batch).await.unwrap();
    assert_eq!(std::fs::read(&media[2].processed_path).unwrap(), gif);
    let journal = Checkpoints::default();
    let (publisher, requests, handle) =
        mock_publisher(vec![reply(201), album(202..204), reply(204)]).await;
    assert!(
        publish_prepared(&task, &publisher, &mut batch, &media, &journal)
            .await
            .unwrap()
    );
    assert_eq!(
        batch
            .iter()
            .map(|r| r.published_message_ids[0])
            .collect::<Vec<_>>(),
        [201, 202, 203, 204]
    );
    let log = requests.lock().unwrap();
    assert_eq!(
        log.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["sendPhoto", "sendMediaGroup", "sendPhoto"]
    );
    assert_eq!(log[1].1.matches("\"type\":\"document\"").count(), 2);
    assert_eq!(
        log[1]
            .1
            .matches("\"disable_content_type_detection\":true")
            .count(),
        2
    );
    assert!(log[1].1.contains("filename=\"2.png\"") && log[1].1.contains("filename=\"3.gif\""));
    handle.abort();
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_embedded_artwork_never_becomes_a_video_track_and_survives_transcode() {
    let dir = TempDir::new();
    let src = fixture_video(&dir, "blue.mp4", "color=c=blue:s=320x240:r=8:d=1", &[]).await;
    let art = dir.0.join("green.jpg");
    image::RgbImage::from_pixel(128, 128, image::Rgb([5, 240, 5]))
        .save(&art)
        .unwrap();
    let override_file = dir.0.join("red.jpg");
    image::RgbImage::from_pixel(160, 120, image::Rgb([240, 5, 5]))
        .save(&override_file)
        .unwrap();
    let muxed = dir.0.join("with-audio-and-art.mp4");
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&src)
        .arg("-i")
        .arg(&art)
        .args([
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=mono:d=1",
            "-map",
            "0:v:0",
            "-map",
            "2:a:0",
            "-map",
            "1:v:0",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-disposition:v:1",
            "attached_pic",
            "-movflags",
            "+faststart",
        ])
        .arg(&muxed)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut task = filter_task();
    task.rules.video_mode = "transcode".into();
    task.rules.video_width = 160;
    let target = dir.0.join("transcoded.mp4");
    process_video(&muxed, &target, &task, "transcode")
        .await
        .unwrap();
    for (file, w, h) in [(&muxed, 320, 240), (&target, 160, 120)] {
        let info = Video::probe(file).await.unwrap();
        assert!(info.streaming && !info.silent);
        assert_eq!((info.width, info.height), (w, h));
        assert!(info.artwork_mapping().is_some());
        let frames = info.posters(file, None).await.unwrap();
        let full = check_poster_jpeg(&frames, (w, h), (w, h));
        assert!(
            full.get_pixel(w / 2, h / 2).0[1] > 210 && full.get_pixel(4, h / 2).0[1] < 50,
            "embedded artwork should be centered with padding"
        );
        let frames = info.posters(file, Some(&override_file)).await.unwrap();
        let full = check_poster_jpeg(&frames, (w, h), (w, h));
        assert!(
            full.get_pixel(w / 2, h / 2).0[0] > 210,
            "the message's explicit photo has priority"
        );
        let actual = file.with_extension("frame.jpg");
        extract_cover_at(file, &info, &actual, 0.5, 0)
            .await
            .unwrap();
        assert!(
            image::open(actual)
                .unwrap()
                .into_rgb8()
                .get_pixel(w / 2, h / 2)
                .0[2]
                > 210,
            "a screenshot must still show the real clip"
        );
    }
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_invalid_video_never_publishes_its_standalone_photo_or_title() {
    let dir = TempDir::new();
    for mode in ["cover_reply", "text_reply"] {
        let mut task = filter_task();
        task.rules.publish_mode = mode.into();
        task.rules.cover_layout = "original".into();
        let mut batch = vec![file_record(&dir, 1, "image"), file_record(&dir, 2, "video")];
        batch[0].caption = "caption".into();
        let media = prepare_media(&task, &batch).await.unwrap();
        let journal = Checkpoints::default();
        let (publisher, requests, handle) = mock_publisher(vec![reply(82)]).await;
        let err = publish_prepared(&task, &publisher, &mut batch, &media, &journal)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("视频"));
        assert!(requests.lock().unwrap().is_empty());
        assert!(journal.saved.lock().unwrap().is_empty());
        assert!(batch
            .iter()
            .all(|r| r.published_message_ids.is_empty() && !r.cover_published));
        assert!(batch
            .iter()
            .all(|r| Path::new(r.local_path.as_ref().unwrap()).is_file()));
        handle.abort();
    }
}

#[test]
fn extension_correction_preserves_template_episode_numbers_and_filename_bounds() {
    assert_eq!(
        photo::with_extension("旅行.2026.12.26", "mp4"),
        "旅行.2026.12.26.mp4"
    );
    assert_eq!(photo::with_extension("video.MOV", "mp4"), "video.mp4");
    assert_eq!(
        photo::with_extension("original.JPEG", "jpg"),
        "original.JPEG"
    );
    assert_eq!(photo::with_extension("movie.m4v", "mp4"), "movie.mp4");
    let corrected = photo::with_extension(&"第十集".repeat(90), "mp4");
    assert!(corrected.ends_with(".mp4") && corrected.len() <= 255);
}

#[tokio::test]
async fn transparent_webp_splits_even_between_two_documents_and_resumes_in_order() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.filename_mode = "template".into();
    task.rules.filename_template = "第{index}集.txt".into();
    task.rules.checksum_mode = "sha256".into();
    let mut batch = (1..=4)
        .map(|i| file_record(&dir, i, if i == 1 || i == 4 { "file" } else { "image" }))
        .collect::<Vec<_>>();
    for r in &batch[1..3] {
        let path = r.local_path.as_ref().unwrap();
        image::RgbaImage::from_pixel(48, 32, image::Rgba([225, 0, 255, 90]))
            .save_with_format(path, ImageFormat::WebP)
            .unwrap();
    }
    let prepared = prepare_media(&task, &batch).await.unwrap();
    for i in 1..=2 {
        assert_eq!(prepared[i].file_name, format!("第{}集.webp", i + 1));
        assert_eq!(
            std::fs::read(&prepared[i].processed_path).unwrap(),
            std::fs::read(batch[i].local_path.as_ref().unwrap()).unwrap()
        );
    }
    let (publisher, requests, handle) =
        mock_publisher(vec![reply(31), reply(32), reply(33), reply(34)]).await;
    let pause = Checkpoints {
        pause_after: Some(2),
        ..Default::default()
    };
    assert!(
        !publish_prepared(&task, &publisher, &mut batch, &prepared, &pause)
            .await
            .unwrap()
    );
    let mut restored = pause.saved.lock().unwrap().last().unwrap().clone();
    let remaining = prepare_media(&task, &restored).await.unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(publish_prepared(
        &task,
        &publisher,
        &mut restored,
        &remaining,
        &Checkpoints::default()
    )
    .await
    .unwrap());
    let ids = restored
        .iter()
        .flat_map(|r| r.published_message_ids.iter().copied())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec![31, 32, 33, 34]);
    let log = requests.lock().unwrap();
    assert_eq!(log.len(), 4);
    assert!(log.iter().all(|(method, _)| method == "sendDocument"));
    assert!(log[1].1.contains("image/webp") && log[2].1.contains("第3集.webp"));
    handle.abort();
}

#[tokio::test]
async fn static_webp_photo_converts_but_document_and_transparent_cover_keep_originals() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "individual".into();
    let record = file_record(&dir, 1, "image");
    let src = record.local_path.as_ref().unwrap();
    image::RgbImage::from_pixel(48, 32, image::Rgb([50, 180, 220]))
        .save_with_format(src, ImageFormat::WebP)
        .unwrap();
    let original = std::fs::read(src).unwrap();
    let mut media = prepare_media(&task, std::slice::from_ref(&record))
        .await
        .unwrap();
    assert_eq!(media[0].file_name, "1.jpg");
    assert_eq!(
        image::guess_format(&std::fs::read(&media[0].processed_path).unwrap()).unwrap(),
        ImageFormat::Jpeg
    );
    preflight(&mut media[0], &task.rules, false).await.unwrap();
    assert_eq!(media[0].media_type, "image");
    task.rules.image_send_mode = "document".into();
    let doc = prepare_media(&task, std::slice::from_ref(&record))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&doc[0].processed_path).unwrap(), original);
    assert_eq!(std::fs::read(src).unwrap(), original);
    image::RgbaImage::from_pixel(40, 30, image::Rgba([100, 0, 200, 127]))
        .save_with_format(src, ImageFormat::Png)
        .unwrap();
    let mut generated = vec![];
    assert_eq!(
        layout_cover(PathBuf::from(src), "landscape", 1, &mut generated)
            .await
            .unwrap(),
        PathBuf::from(src)
    );
    assert!(generated.is_empty());
}

#[tokio::test]
async fn damaged_pixels_and_post_prepare_tampering_block_the_entire_batch_before_journal() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "text_reply".into();
    task.rules.checksum_mode = "sha256".into();
    let mut batch = vec![file_record(&dir, 1, "file"), file_record(&dir, 2, "image")];
    batch[0].caption = "标题".into();
    let (publisher, requests, handle) = mock_publisher(vec![reply(10)]).await;
    let journal = Checkpoints::default();
    let source = batch[1].local_path.clone().unwrap();
    let original = std::fs::read(&source).unwrap();
    for fault in ["jpeg", "png", "sha256"] {
        if fault == "jpeg" {
            std::fs::write(&source, &original[..original.len() - 2]).unwrap();
        }
        if fault == "png" {
            image::RgbImage::from_pixel(128, 80, image::Rgb([1, 2, 3]))
                .save_with_format(&source, ImageFormat::Png)
                .unwrap();
            let mut bytes = std::fs::read(&source).unwrap();
            let idat = bytes.windows(4).position(|s| s == b"IDAT").unwrap();
            bytes[idat + 4] ^= 0xff;
            std::fs::write(&source, bytes).unwrap();
        }
        if fault == "sha256" {
            std::fs::write(&source, &original).unwrap();
        }
        batch[1].size = Some(std::fs::metadata(&source).unwrap().len());
        let media = prepare_media(&task, &batch).await.unwrap();
        if fault == "sha256" {
            std::fs::write(&media[0].processed_path, b"changed").unwrap();
        }
        let err = publish_prepared(&task, &publisher, &mut batch, &media, &journal)
            .await
            .unwrap_err();
        if fault == "sha256" {
            assert!(err.to_string().contains("校验和"));
        }
        assert!(requests.lock().unwrap().is_empty());
        assert!(journal.saved.lock().unwrap().is_empty());
        assert!(batch.iter().all(|r| r.published_message_ids.is_empty()
            && Path::new(r.local_path.as_ref().unwrap()).is_file()));
    }
    handle.abort();
}

#[tokio::test]
async fn template_suffix_and_digest_survive_restart_with_a_misnamed_document() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.filename_mode = "template".into();
    task.rules.filename_template = "资料.{index}".into();
    task.rules.checksum_mode = "sha256".into();
    let mut batch = [file_record(&dir, 7, "file")];
    let path = PathBuf::from(batch[0].local_path.as_ref().unwrap());
    std::fs::write(&path, b"%PDF-1.4\n%%EOF\n").unwrap();
    batch[0].original_file_name = "document.bin".into();
    let prepared = prepare_media(&task, &batch).await.unwrap();
    assert_eq!(prepared[0].file_name, "资料.1.pdf");
    record_prepared(&mut batch, &prepared, &task.rules).unwrap();
    assert!(valid_local_copy(&task, &batch[0], &batch, &path, true).unwrap());
    assert_eq!(attachment_mime(&prepared[0].file_name), "application/pdf");
    assert_eq!(attachment_mime("配乐.M4A"), "audio/mp4");
    assert_eq!(attachment_mime("动画.tgs"), "application/x-tgsticker");
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; no Telegram account needed"]
async fn real_compatibility_keeps_fast_mp4_and_rejects_a_truncated_stream_with_a_valid_header() {
    let dir = TempDir::new();
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.video_mode = "compatible".into();
    task.rules.checksum_mode = "sha256".into();
    let video = fixture_video(
        &dir,
        "good.mp4",
        "testsrc2=s=192x108:r=12:d=2",
        &["-movflags", "+faststart"],
    )
    .await;
    let mut r = file_record(&dir, 25, "video");
    r.local_path = Some(video.to_string_lossy().into_owned());
    let original = std::fs::read(&video).unwrap();
    let batch = std::slice::from_ref(&r);
    let prepared = prepare_media(&task, batch).await.unwrap();
    assert_eq!(
        std::fs::read(&prepared[0].processed_path).unwrap(),
        original
    );
    let cut = &original[..original.len() * 2 / 3];
    std::fs::write(&video, cut).unwrap();
    r.size = Some(cut.len() as u64);
    assert!(Video::probe(&video).await.is_ok());
    for mode in ["original", "transcode", "remux", "compatible"] {
        task.rules.video_mode = mode.into();
        let mut records = vec![r.clone()];
        let result = prepare_media(&task, &records).await;
        if let Ok(media) = result {
            let (publisher, requests, handle) = mock_publisher(vec![reply(17)]).await;
            assert!(publish_prepared(
                &task,
                &publisher,
                &mut records,
                &media,
                &Checkpoints::default()
            )
            .await
            .is_err());
            assert!(requests.lock().unwrap().is_empty());
            handle.abort();
        }
        assert_eq!(std::fs::read(&video).unwrap(), cut);
    }
}
