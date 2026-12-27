//! Synthetic inputs shared by transfer and publication tests. No account or database needed.
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask, TgMediaItem};

pub(super) fn download_record(
    message_id: i32,
    grouped_id: Option<i64>,
    media_type: &str,
    published_message_ids: Vec<i32>,
) -> TgDownloadRecord {
    TgDownloadRecord {
        record_id: message_id as u64,
        forward_via_upload: false,
        message_id,
        source_media: None,
        source_cover_cached: false,
        file_name: format!("{message_id}.bin"),
        original_file_name: format!("{message_id}.bin"),
        local_path: Some(format!("/tmp/{message_id}.bin")),
        processed_path: None,
        processed_size: None,
        checksum: None,
        checksum_algorithm: None,
        published_message_ids,
        cover_message_ids: Vec::new(),
        preview_frame_message_ids: Vec::new(),
        publish_root_message_id: None,
        cover_published: false,
        without_cover: false,
        cover_image_confirmed: false,
        cover_frames_sent: 0,
        publish_in_progress: false,
        preview_published: false,
        preview_root_message_id: None,
        preview_frames_sent: 0,
        media_type: media_type.into(),
        caption: String::new(),
        size: None,
        grouped_id,
        reply_to_message_id: None,
        date: String::new(),
        status: "downloaded".into(),
        error: None,
        deduplicated: false,
        created_at: String::new(),
    }
}

pub(super) fn filter_task() -> TgDownloadTask {
    TgDownloadTask {
        task_id: 1,
        account_id: 2,
        peer_id: -1000000000001,
        chat_type: "channel".into(),
        limit: 50,
        order: "desc".into(),
        monitor: true,
        template_id: Some(3),
        template_name: Some("filter-test".into()),
        rules: Default::default(),
        bot_id: None,
        target_chat_id: None,
        target_chat_type: None,
        upload_mode: "account".into(),
        upload_account_id: None,
        media_types: Vec::new(),
        caption_keywords: Vec::new(),
        target_count: 0,
        downloaded_count: 0,
        deduplicated_count: 0,
        status: "pending".into(),
        error: None,
        current_message_id: None,
        current_file_name: None,
        transfer_progress: None,
        record_version: None,
        created_at: "now".into(),
    }
}

pub(super) fn media_item(message_id: i32, caption: &str) -> TgMediaItem {
    TgMediaItem {
        direct_forward_restricted: false,
        message_id,
        source_media: None,
        file_name: format!("{message_id}.mp4"),
        media_type: "video".into(),
        size: None,
        grouped_id: None,
        reply_to_message_id: None,
        caption: caption.into(),
        date: String::new(),
        downloaded: false,
    }
}
