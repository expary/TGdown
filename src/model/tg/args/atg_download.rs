use super::atg_caption::TgCaptionEntity;
use super::atg_download_template::TgTemplateRules;
use crate::model::prelude::*;
use crate::model::tg::record_history::RecordHistory;
use serde::{Deserialize, Serialize};
use validator::Validate;

pub fn default_download_threads() -> u8 {
    4
}

#[derive(Debug, Clone, Deserialize, Validate)]
pub struct TgMediaScan {
    #[serde(with = "i64_to_string")]
    pub account_id: i64,
    #[serde(with = "i64_to_string")]
    pub peer_id: i64,
    #[validate(length(min = 1, max = 16))]
    pub chat_type: String,
    #[validate(range(min = 1, max = 5000))]
    pub limit: Option<u16>,
    /// Message order for the scan. `desc` (newest to oldest) is the default.
    #[validate(length(max = 4))]
    pub order: Option<String>,
    /// Compatibility alias for clients that express ascending order as `reverse: true`.
    pub reverse: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Validate)]
pub struct TgMediaDownload {
    #[serde(with = "i64_to_string")]
    pub account_id: i64,
    #[serde(with = "i64_to_string")]
    pub peer_id: i64,
    #[validate(length(min = 1, max = 16))]
    pub chat_type: String,
    pub message_id: i32,
    #[validate(length(max = 255))]
    pub file_name: Option<String>,
    /// Accepted for task payload compatibility; selecting an order does not change a
    /// single-message download.
    #[validate(length(max = 4))]
    pub order: Option<String>,
    pub reverse: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Validate)]
pub struct TgDownloadTaskCreate {
    #[serde(with = "i64_to_string")]
    pub account_id: i64,
    #[serde(with = "i64_to_string")]
    pub peer_id: i64,
    #[validate(length(min = 1, max = 16))]
    pub chat_type: String,
    #[validate(range(min = 1, max = 5000))]
    pub limit: Option<u16>,
    /// Parallel chunks for one file, independent of simultaneous file count.
    #[serde(default = "default_download_threads")]
    #[validate(range(min = 1, max = 16))]
    pub download_threads: u8,
    #[validate(length(max = 4))]
    pub order: Option<String>,
    pub reverse: Option<bool>,
    #[serde(default)]
    pub monitor: bool,
    #[serde(default, with = "option_string_or_i64")]
    pub template_id: Option<i64>,
    #[serde(default)]
    pub template_revision: Option<String>,
    #[serde(default, with = "option_string_or_i64")]
    pub bot_id: Option<i64>,
    #[serde(default)]
    pub target_chat_id: Option<String>,
    #[serde(default)]
    pub target_chat_type: Option<String>,
    #[serde(default)]
    pub upload_mode: Option<String>,
    #[serde(default, with = "option_string_or_i64")]
    pub upload_account_id: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, Validate)]
pub struct TgDownloadTaskId {
    #[serde(with = "i64_to_string")]
    pub task_id: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TgTemplateUpdate {
    pub blocked: bool,
    pub message: String,
}

/// The queue is the contiguous tail of the segmented record history. Only
/// counters and the intake high-water mark live in the header.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgDailyQueue {
    pub day: chrono::NaiveDate,
    pub used: usize,
    pub queued: usize,
    pub next_group: usize,
    pub cursor: Option<i32>,
    pub admitted: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TgDownloadTask {
    /// A current profile projection, never a persisted task setting.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    #[serde(with = "i64_to_string")]
    pub task_id: i64,
    #[serde(with = "i64_to_string")]
    pub account_id: i64,
    #[serde(with = "i64_to_string")]
    pub peer_id: i64,
    pub chat_type: String,
    pub limit: u16,
    /// Per-task chunk concurrency survives checkpoints and process restarts.
    #[serde(default = "default_download_threads")]
    pub download_threads: u8,
    pub order: String,
    pub monitor: bool,
    #[serde(with = "option_string_or_i64")]
    pub template_id: Option<i64>,
    pub template_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub template_history: Vec<TgDeliveryWindow>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub template_update: Option<TgTemplateUpdate>,
    pub rules: TgTemplateRules,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily: Option<TgDailyQueue>,
    #[serde(with = "option_string_or_i64")]
    pub bot_id: Option<i64>,
    pub target_chat_id: Option<String>,
    pub target_chat_type: Option<String>,
    #[serde(default)]
    pub upload_mode: String,
    #[serde(default, with = "option_string_or_i64")]
    pub upload_account_id: Option<i64>,
    pub media_types: Vec<String>,
    pub caption_keywords: Vec<String>,
    pub target_count: u32,
    pub downloaded_count: u32,
    pub deduplicated_count: u32,
    pub status: String,
    pub error: Option<String>,
    pub current_message_id: Option<i32>,
    pub current_file_name: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub transfer_progress: Option<TgTransferProgress>,
    // A view token, never a durable cursor or a JavaScript number.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub record_version: Option<String>,
    pub created_at: String,
}

/// Only delivery settings that affect interpretation of committed receipts.
/// Each window ends at a committed scan cursor, in strictly increasing order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgDeliveryWindow {
    pub through: i32,
    pub publish_mode: String,
    pub preview_enabled: bool,
    pub preview_target_chat_id: Option<String>,
}

impl TgDeliveryWindow {
    pub fn new(rules: &TgTemplateRules, through: i32) -> Self {
        Self {
            through,
            publish_mode: rules.publish_mode.clone(),
            preview_enabled: rules.preview_enabled,
            preview_target_chat_id: rules.preview_target_chat_id.clone(),
        }
    }

    pub fn find(windows: &[Self], id: i32) -> Option<&Self> {
        windows.get(windows.partition_point(|window| window.through < id))
    }
}

impl TgDownloadTask {
    pub fn settled(&self, id: i32) -> bool {
        self.template_history
            .last()
            .is_some_and(|window| id <= window.through)
    }

    pub fn delivery_window(&self, id: i32) -> Option<&TgDeliveryWindow> {
        TgDeliveryWindow::find(&self.template_history, id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TgFilePhase {
    Queued,
    Downloading,
    Uploading,
    Transcoding,
    AudioTranscoding,
    Remuxing,
    Probing,
    Cover,
    Preview,
    PreviewFrames,
    Converting,
    Preparing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TgFileProgress {
    pub message_id: i32,
    pub phase: TgFilePhase,
    /// Covers, preview clips and screenshots do not advance the main upload.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub primary_upload: bool,
    /// Only available when the active operation has a known denominator.
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TgTransferProgress {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<TgFileProgress>,
    pub phase: String,
    pub active_files: usize,
    pub transferred_bytes: u64,
    pub total_bytes: Option<u64>,
    pub bytes_per_second: u64,
    pub eta_seconds: Option<u64>,
}

/// No page arguments preserves the original full-detail API.
#[derive(Debug, Default, Deserialize, Validate)]
pub struct TgTaskDetailQuery {
    #[serde(with = "i64_to_string")]
    pub task_id: i64,
    #[validate(range(min = 1))]
    pub page: Option<usize>,
    #[validate(range(min = 1))]
    pub album_page: Option<usize>,
    #[validate(range(min = 1))]
    pub reply_page: Option<usize>,
    pub grouped_id: Option<i64>,
    pub reply_to_message_id: Option<i32>,
}

impl TgTaskDetailQuery {
    pub fn paged(&self) -> bool {
        self.page.is_some()
            || self.album_page.is_some()
            || self.reply_page.is_some()
            || self.grouped_id.is_some()
            || self.reply_to_message_id.is_some()
    }
}

#[derive(Default, Debug, Deserialize, Validate)]
pub struct TgTaskListQuery {
    #[serde(default)]
    pub view: TaskView,
    #[validate(range(min = 1))]
    pub page: Option<usize>,
    #[validate(length(max = 256))]
    pub keyword: Option<String>,
    // Older clients also pass matching account IDs for local aliases.
    pub account_ids: Option<String>,
    pub selected_task_id: Option<i64>,
}

#[derive(Default, Debug, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum TaskView {
    #[default]
    Full,
    Analysis,
    Workplace,
    Download,
}

#[derive(Debug, Clone, Serialize)]
pub struct TgDownloadTaskList {
    pub list: Vec<ListedDownloadTask>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListedDownloadTask {
    #[serde(flatten)]
    pub task: TgDownloadTask,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwarded_count: Option<usize>,
}

/// A message can be edited in place. Photo and document IDs are separate
/// namespaces, and may exceed the range of JavaScript integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TgMediaIdentity {
    Photo(#[serde(with = "i64_to_string")] i64),
    Document(#[serde(with = "i64_to_string")] i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgVaultDashImport {
    #[serde(with = "i64_to_string")]
    pub api_id: i64,
    pub key_digest: String,
    pub request_id: String,
    pub request: serde_json::Value,
    pub resource_id: Option<u64>,
    pub share_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgDownloadRecord {
    pub record_id: u64,
    /// Set at selection time so a restart cannot change how this attachment is sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forward_via_upload: bool,
    pub message_id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_media: Option<TgMediaIdentity>,
    /// Telegram marked the attachment as a video. Older snapshots rely on ffprobe.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_tg_video: bool,
    /// Only an atomic write during this attachment fetch may authorize the
    /// sidecar. Legacy files and a failed eviction do not prove ownership.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_cover_cached: bool,
    pub file_name: String,
    pub original_file_name: String,
    pub local_path: Option<String>,
    pub processed_path: Option<String>,
    /// Bytes of the final output. Source size is independent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_size: Option<u64>,
    pub checksum: Option<String>,
    pub checksum_algorithm: Option<String>,
    pub published_message_ids: Vec<i32>,
    /// Confirmed destination album, independent of the source grouped_id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_album_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vaultdash_import: Option<TgVaultDashImport>,
    /// Real album IDs for generated covers, keyed by their destination message ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub cover_media_groups: std::collections::BTreeMap<i32, String>,
    /// An image or video was submitted as a document and received a receipt.
    /// Legacy receipts do not establish which upload mode was used.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sent_as_document: bool,
    /// Actual sends only. Reply roots referenced by other records aren't deliveries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cover_message_ids: Vec<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preview_frame_message_ids: Vec<i32>,
    #[serde(default)]
    pub publish_root_message_id: Option<i32>,
    #[serde(default)]
    pub cover_published: bool,
    /// The publisher deliberately sent video without a cover or text root.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub without_cover: bool,
    /// Legacy snapshots associated every non-video with the cover root. Only
    /// an explicit per-image receipt proves that this file was uploaded.
    #[serde(default)]
    pub cover_image_confirmed: bool,
    /// Selected for a separate reply before submitting the cover. Only a
    /// published_message_ids receipt confirms delivery of this original.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cover_image_reply: bool,
    #[serde(default)]
    pub cover_frames_sent: usize,
    #[serde(default)]
    pub publish_in_progress: bool,
    /// Preview receipts are independent of the main destination's message IDs.
    #[serde(default)]
    pub preview_published: bool,
    #[serde(default)]
    pub preview_root_message_id: Option<i32>,
    /// A grouped preview still has its own video message ID. Its optional
    /// parent is the first screenshot in the preview chat, never a delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_reply_to_message_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_album_id: Option<String>,
    #[serde(default)]
    pub preview_frames_sent: usize,
    pub media_type: String,
    pub caption: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caption_entities: Vec<TgCaptionEntity>,
    pub size: Option<u64>,
    #[serde(with = "option_string_or_i64")]
    pub grouped_id: Option<i64>,
    pub reply_to_message_id: Option<i32>,
    pub date: String,
    pub status: String,
    pub error: Option<String>,
    pub deduplicated: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TgDownloadTaskDetail {
    pub task: TgDownloadTask,
    pub records: std::sync::Arc<RecordHistory>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TgMediaItem {
    /// Telegram may prohibit a direct forward for a single post or its chat.
    /// Only the selected transport, not this scan hint, goes into the snapshot.
    #[serde(skip)]
    pub(crate) direct_forward_restricted: bool,
    #[serde(skip)]
    pub(crate) source_tg_video: bool,
    pub message_id: i32,
    #[serde(skip)]
    pub source_media: Option<TgMediaIdentity>,
    pub file_name: String,
    pub media_type: String,
    pub size: Option<u64>,
    #[serde(with = "option_string_or_i64")]
    pub grouped_id: Option<i64>,
    pub reply_to_message_id: Option<i32>,
    pub caption: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub caption_entities: Vec<TgCaptionEntity>,
    pub date: String,
    pub downloaded: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn create_payload() -> Value {
        json!({
            "account_id": "2",
            "peer_id": "-1000000000001",
            "chat_type": "channel"
        })
    }

    #[test]
    fn create_download_threads_default_and_bounds() {
        let legacy: TgDownloadTaskCreate = serde_json::from_value(create_payload()).unwrap();
        assert_eq!(legacy.download_threads, 4);
        assert!(legacy.validate().is_ok());
        for value in [0, 1, 4, 16, 17, 255] {
            let mut payload = create_payload();
            payload["download_threads"] = json!(value);
            let request: TgDownloadTaskCreate = serde_json::from_value(payload).unwrap();
            assert_eq!(request.download_threads, value);
            assert_eq!(request.validate().is_ok(), (1..=16).contains(&value));
        }
        for invalid in [json!(-1), json!(256), json!(1.5), json!("4"), Value::Null] {
            let mut payload = create_payload();
            payload["download_threads"] = invalid;
            assert!(serde_json::from_value::<TgDownloadTaskCreate>(payload).is_err());
        }
    }
}
