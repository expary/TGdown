mod rich_captions {
    use super::*;
    use crate::model::tg::args::atg_caption::{TgCaptionEntity as Entity, TgCaptionKind as Kind};
    use crate::model::tg::args::atg_download_template::TgCaptionReplacement;

    fn span(text: &str, part: &str, kind: Kind) -> Entity {
        let start = text.find(part).unwrap();
        Entity {
            offset: text[..start].encode_utf16().count() as i32,
            length: part.encode_utf16().count() as i32,
            kind,
        }
    }

    fn marked_text(caption: &Caption) -> Vec<String> {
        let units: Vec<_> = caption.text.encode_utf16().collect();
        caption
            .entities
            .iter()
            .map(|e| {
                String::from_utf16(&units[e.offset as usize..(e.offset + e.length) as usize])
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn original_and_repeated_placeholders_keep_code_and_nested_styles_through_filters() {
        let mut task = filter_task();
        let mut row = download_record(1, None, "video", vec![]);
        row.caption = "🌊 标题链接 #删除 https://example.org/a\nAB🌱CD\n行一\n行二".into();
        row.caption_entities = vec![
            span(&row.caption, "标题链接", Kind::Bold),
            span(
                &row.caption,
                "链接",
                Kind::TextLink {
                    url: "https://example.org/hidden".into(),
                },
            ),
            span(&row.caption, "#删除", Kind::Italic),
            span(&row.caption, "AB🌱CD", Kind::Code),
            span(
                &row.caption,
                "行一\n行二",
                Kind::Pre {
                    language: "markdown".into(),
                },
            ),
        ];
        let batch = std::slice::from_ref(&row);
        assert_eq!(render_caption(&task, &row, batch), Caption::source(&row));
        let rules = &mut task.rules;
        rules.caption_mode = "template".into();
        rules.caption_template = "🌟【{index}】{original_caption} / {original_caption}".into();
        rules.hashtag_mode = "remove".into();
        rules.block_links = true;
        rules.caption_replacements = vec![
            TgCaptionReplacement {
                from: "标题".into(),
                to: "新标题🚀".into(),
            },
            TgCaptionReplacement {
                from: "🌱".into(),
                to: "128".into(),
            },
        ];
        let rendered = render_caption(&task, &row, batch);
        let part = "🌊 新标题🚀链接  [链接已屏蔽]\nAB128CD\n行一\n行二";
        assert_eq!(rendered.text, format!("🌟【1】{part} / {part}"));
        assert_eq!(
            marked_text(&rendered),
            [
                "新标题🚀链接",
                "AB128CD",
                "行一\n行二",
                "新标题🚀链接",
                "AB128CD",
                "行一\n行二"
            ]
        );
        assert!(!serde_json::to_string(&rendered.entities)
            .unwrap()
            .contains("hidden"));
        for copy in rendered.entities.chunks_exact(3) {
            assert_eq!(copy[0].kind, Kind::Bold);
            assert_eq!(copy[1].kind, Kind::Code);
            assert_eq!(
                copy[2].kind,
                Kind::Pre {
                    language: "markdown".into()
                }
            );
        }
    }

    #[test]
    fn tag_only_and_normalization_keep_ranges_on_retained_text() {
        let mut task = filter_task();
        let mut row = download_record(2, None, "image", vec![]);
        row.caption = "标题🌍 ##hello. 消息 #夏天!".into();
        row.caption_entities = vec![
            span(&row.caption, "标题🌍", Kind::Bold),
            span(&row.caption, "##hello", Kind::Underline),
            span(&row.caption, "#夏天", Kind::Italic),
        ];
        let batch = std::slice::from_ref(&row);
        task.rules.hashtag_mode = "only".into();
        let only = render_caption(&task, &row, batch);
        assert_eq!(only.text, "##hello #夏天");
        assert_eq!(marked_text(&only), ["##hello", "#夏天"]);
        task.rules.hashtag_mode = "normalize".into();
        assert_eq!(
            marked_text(&render_caption(&task, &row, batch)),
            ["标题🌍", "#hello", "#夏天"]
        );
    }

    #[tokio::test]
    async fn bot_keeps_caption_entities_on_text_single_attachment_and_first_album_item_only() {
        let dir = TempDir::new();
        let mut task = filter_task();
        task.rules.publish_mode = "album".into();
        task.rules.image_send_mode = "photo".into();
        let mut batch = [
            file_record(&dir, 11, "image"),
            file_record(&dir, 12, "image"),
        ];
        let text = "🗂 点击 TG_01 **原样**";
        let code = span(text, "TG_01", Kind::Code);
        batch[1].caption = text.into();
        batch[1].caption_entities = vec![code];
        let expected = json!([{"type":"code","offset":6,"length":5}]);
        let (publisher, requests, server) =
            mock_publisher(vec![reply(41), reply(42), album(43..45)]).await;
        let media = prepare_media(&task, &batch).await.unwrap();
        publish_text(&publisher, 2, "-123", "group", &media[1].caption, None)
            .await
            .unwrap();
        publish_prepared(
            &task,
            &publisher,
            &mut [batch[1].clone()],
            &media[1..],
            &Checkpoints::default(),
        )
        .await
        .unwrap();
        publish_prepared(
            &task,
            &publisher,
            &mut batch,
            &media,
            &Checkpoints::default(),
        )
        .await
        .unwrap();
        let log = requests.lock().unwrap();
        assert_eq!(
            log.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            ["sendMessage", "sendPhoto", "sendMediaGroup"]
        );
        let body: Value = serde_json::from_str(&log[0].1).unwrap();
        assert_eq!(body["text"], text);
        assert_eq!(body["entities"], expected);
        assert!(log[1].1.contains("name=\"caption_entities\"\r\n\r\n"));
        assert!(log[1].1.contains(&expected.to_string()));
        let group: Vec<Value> =
            serde_json::from_str(log[2].1.lines().find(|l| l.starts_with("[{")).unwrap()).unwrap();
        assert_eq!(group[0]["caption"], text);
        assert_eq!(group[0]["caption_entities"], expected);
        assert!(group[1].get("caption_entities").is_none());
        assert!(log.iter().all(|(_, body)| !body.contains("parse_mode")));
        server.abort();
    }
}
