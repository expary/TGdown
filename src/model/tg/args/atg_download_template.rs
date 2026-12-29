use crate::model::prelude::*;
use serde::{Deserialize, Serialize};
use validator::Validate;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgCaptionReplacement {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TgTemplateRules {
    pub version: u8,
    pub download_mode: String,
    pub group_mode: String,
    pub keyword_scope: String,
    pub include_album_siblings: bool,
    pub exclude_keywords: Vec<String>,
    pub min_size_mb: u32,
    pub max_size_mb: u32,
    pub filename_mode: String,
    pub filename_template: String,
    pub video_mode: String,
    pub video_width: u32,
    pub video_crf: u8,
    pub image_format: String,
    pub image_quality: u8,
    pub image_max_width: u32,
    pub checksum: String,
    pub caption_mode: String,
    pub caption_template: String,
    pub caption_replacements: Vec<TgCaptionReplacement>,
    /// How hashtags in rendered captions are handled. `preserve` keeps source text unchanged.
    pub hashtag_mode: String,
    /// Upload through the logged-in Telegram user account or the Bot API.
    pub upload_mode: String,
    pub cover_source: String,
    /// Cover canvas layout. Non-original layouts letterbox media without cropping.
    pub cover_layout: String,
    pub cover_count: u8,
    /// Only for video_reply. Absence keeps all original images as replies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_reply_image_limit: Option<u8>,
    pub publish_mode: String,
    pub video_send_mode: String,
    pub image_send_mode: String,
    /// Generate preview clips and optional sampled frames in the preview chat.
    pub preview_enabled: bool,
    pub preview_duration_secs: u16,
    pub preview_frame_count: u8,
    #[serde(default, with = "option_string_or_i64")]
    pub preview_account_id: Option<i64>,
    pub preview_target_chat_id: Option<String>,
    pub preview_target_chat_type: Option<String>,
    /// original keeps the source caption, none sends no caption.
    pub preview_caption_mode: String,
    pub preview_send_interval_secs: u16,
    /// Frame sampling compatibility: count uses preview_frame_count;
    /// interval samples one frame every frame_interval_secs.
    pub frame_mode: String,
    pub frame_interval_secs: u16,
    pub bot_api_url: String,
    pub send_interval_secs: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vaultdash_enabled: bool,
    #[serde(
        default,
        with = "option_string_or_i64",
        skip_serializing_if = "Option::is_none"
    )]
    pub vaultdash_api_id: Option<i64>,
    pub retry_limit: u8,
    /// Separate from the first history selection. Keep pre-upgrade revisions stable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_forward_limit: Option<u16>,
    pub backfill_mode: String,
    pub backfill_date: Option<String>,
    pub checksum_mode: String,
    /// Read legacy templates without ever appending bytes to the attachment.
    #[serde(skip_serializing)]
    pub checksum_rewrite: bool,
    pub cleanup_local_files: bool,
    #[serde(default, with = "option_string_or_i64")]
    pub keyword_library_id: Option<i64>,
    pub block_links: bool,
}

impl Default for TgTemplateRules {
    fn default() -> Self {
        Self {
            version: 1,
            download_mode: "both".into(),
            group_mode: "auto".into(),
            keyword_scope: "group".into(),
            include_album_siblings: true,
            exclude_keywords: Vec::new(),
            min_size_mb: 0,
            max_size_mb: 0,
            filename_mode: "original".into(),
            filename_template: "{date}_{index}_{original_filename}".into(),
            video_mode: "original".into(),
            video_width: 0,
            video_crf: 23,
            image_format: "original".into(),
            image_quality: 90,
            image_max_width: 0,
            checksum: "sha256".into(),
            caption_mode: "original".into(),
            caption_template: "{original_caption}".into(),
            caption_replacements: Vec::new(),
            hashtag_mode: "preserve".into(),
            upload_mode: "account".into(),
            cover_source: "auto".into(),
            cover_layout: "landscape".into(),
            cover_count: 4,
            cover_reply_image_limit: None,
            publish_mode: "none".into(),
            video_send_mode: "video".into(),
            image_send_mode: "photo".into(),
            preview_enabled: false,
            preview_duration_secs: 10,
            preview_frame_count: 9,
            preview_account_id: None,
            preview_target_chat_id: None,
            preview_target_chat_type: None,
            preview_caption_mode: "original".into(),
            preview_send_interval_secs: 2,
            frame_mode: "count".into(),
            frame_interval_secs: 60,
            bot_api_url: "https://api.telegram.org".into(),
            send_interval_secs: 1,
            vaultdash_enabled: false,
            vaultdash_api_id: None,
            retry_limit: 3,
            daily_forward_limit: None,
            backfill_mode: "count".into(),
            backfill_date: None,
            checksum_mode: "none".into(),
            checksum_rewrite: false,
            cleanup_local_files: false,
            keyword_library_id: None,
            block_links: false,
        }
    }
}

impl TgTemplateRules {
    pub fn can_sample_cover(&self) -> bool {
        matches!(self.cover_source.as_str(), "video" | "video_reply" | "auto")
    }

    pub fn reply_with_images(&self) -> bool {
        self.publish_mode == "cover_reply" && self.cover_source == "video_reply"
    }

    pub fn daily_limit(&self) -> Option<usize> {
        (self.publish_mode != "none" || self.preview_enabled)
            .then(|| usize::from(self.daily_forward_limit.unwrap_or(50)))
    }

    pub fn validate_rules(&self) -> std::result::Result<(), String> {
        if self.vaultdash_enabled {
            if matches!(self.publish_mode.as_str(), "none" | "forward") {
                return Err("发布后入库 API 仅支持下载后发布媒体".into());
            }
            if !self.vaultdash_api_id.is_some_and(|id| id > 0) {
                return Err("开启发布后入库 API 时必须选择一个接口配置".into());
            }
        }
        if self
            .daily_forward_limit
            .is_some_and(|n| !(1..=10000).contains(&n))
        {
            return Err("每日转发数量必须在 1 到 10000 条之间".into());
        }
        let choices: [(&str, &str, &[&str]); 15] = [
            (
                "download_mode",
                &self.download_mode,
                &["history", "monitor", "both"],
            ),
            (
                "group_mode",
                &self.group_mode,
                &["auto", "album", "message"],
            ),
            ("keyword_scope", &self.keyword_scope, &["group", "message"]),
            (
                "filename_mode",
                &self.filename_mode,
                &["original", "template"],
            ),
            (
                "video_mode",
                &self.video_mode,
                &["original", "compatible", "remux", "transcode"],
            ),
            (
                "image_format",
                &self.image_format,
                &["original", "jpg", "png", "webp"],
            ),
            ("checksum", &self.checksum, &["none", "md5", "sha256"]),
            (
                "caption_mode",
                &self.caption_mode,
                &["original", "template"],
            ),
            (
                "hashtag_mode",
                &self.hashtag_mode,
                &["preserve", "remove", "only", "normalize"],
            ),
            ("upload_mode", &self.upload_mode, &["account", "bot"]),
            (
                "cover_source",
                &self.cover_source,
                &["original", "video", "video_reply", "auto", "none"],
            ),
            (
                "cover_layout",
                &self.cover_layout,
                &["landscape", "square", "portrait", "original"],
            ),
            (
                "publish_mode",
                &self.publish_mode,
                &[
                    "none",
                    "album",
                    "individual",
                    "cover_reply",
                    "text_reply",
                    "forward",
                ],
            ),
            (
                "video_send_mode",
                &self.video_send_mode,
                &["video", "document"],
            ),
            (
                "image_send_mode",
                &self.image_send_mode,
                &["photo", "document"],
            ),
        ];
        for (field, value, allowed) in choices {
            if !allowed.contains(&value) {
                return Err(format!("模板设置 {field} 的值无效"));
            }
        }
        if self.version != 1 {
            return Err("暂不支持该模板规则版本".into());
        }
        if !["count", "all", "date"].contains(&self.backfill_mode.as_str()) {
            return Err("模板回溯模式无效".into());
        }
        if !["record", "none", "md5", "sha256"].contains(&self.checksum_mode.as_str()) {
            return Err("模板校验和模式无效".into());
        }
        if self.backfill_mode == "date"
            && self
                .backfill_date
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
        {
            return Err("按日期回溯时必须填写开始日期".into());
        }
        if self.backfill_mode == "date"
            && chrono::NaiveDate::parse_from_str(
                self.backfill_date.as_deref().unwrap_or_default().trim(),
                "%Y-%m-%d",
            )
            .is_err()
        {
            return Err("回溯起始日期格式无效，请使用 YYYY-MM-DD".into());
        }
        if self.min_size_mb > 102400 || self.max_size_mb > 102400 {
            return Err("文件大小范围最多为 102400 MB".into());
        }
        if self.max_size_mb > 0 && self.max_size_mb < self.min_size_mb {
            return Err("最大文件大小必须大于等于最小文件大小".into());
        }
        if self.video_width > 7680 || self.image_max_width > 7680 {
            return Err("媒体宽度最多为 7680 像素".into());
        }
        if self.publish_mode == "forward" && (self.preview_enabled || self.upload_mode != "account")
        {
            return Err("原样转发只支持已登录账号，不能同时生成视频预览".into());
        }
        if self.preview_enabled {
            if self.preview_duration_secs == 0 || self.preview_duration_secs > 3600 {
                return Err("预览视频时长必须在 1 到 3600 秒之间".into());
            }
            if self.preview_frame_count > 36 {
                return Err("预览取帧数量不能超过 36 张".into());
            }
            if !["count", "interval"].contains(&self.frame_mode.as_str()) {
                return Err("预览取帧模式无效".into());
            }
            if self.frame_mode == "interval" && self.frame_interval_secs == 0 {
                return Err("按间隔取帧时，间隔必须大于 0 秒".into());
            }
            if !["original", "none"].contains(&self.preview_caption_mode.as_str()) {
                return Err("预览文案模式无效".into());
            }
            if self
                .preview_target_chat_id
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
                || self
                    .preview_target_chat_type
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .is_empty()
            {
                return Err("启用预览发布时必须选择预览目标群组或频道".into());
            }
        }
        if self.video_crf > 51 || !(1..=100).contains(&self.image_quality) {
            return Err("视频质量或图片质量参数超出范围".into());
        }
        if !(1..=12).contains(&self.cover_count)
            || self
                .cover_reply_image_limit
                .is_some_and(|n| !(1..=12).contains(&n))
        {
            return Err("封面数量和回复原图上限必须在 1 到 12 张之间".into());
        }
        if self.send_interval_secs > 3600
            || self.retry_limit > 20
            || self.preview_send_interval_secs > 3600
        {
            return Err("发送间隔或重试次数超出范围".into());
        }
        if self.filename_mode == "template" && self.filename_template.trim().is_empty() {
            return Err("文件名模板不能为空".into());
        }
        if self.caption_mode == "template" && self.caption_template.trim().is_empty() {
            return Err("标题模板不能为空".into());
        }
        let api_url = reqwest::Url::parse(self.bot_api_url.trim());
        if !api_url.is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        }) {
            return Err("Bot API 地址无效，只能使用不含凭据和参数的 HTTP(S) 服务地址".into());
        }
        if self.exclude_keywords.len() > 100 || self.caption_replacements.len() > 100 {
            return Err("模板关键词或替换规则过多".into());
        }
        if self
            .exclude_keywords
            .iter()
            .any(|value| value.chars().count() > 100)
        {
            return Err("单个排除关键词最多 100 个字符".into());
        }
        if self
            .caption_replacements
            .iter()
            .any(|item| item.from.chars().count() > 256 || item.to.chars().count() > 256)
        {
            return Err("标题替换内容最多 256 个字符".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TgDownloadTemplate {
    /// Revision of the effective settings, including referenced keyword contents.
    #[serde(default)]
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    #[serde(with = "i64_to_string")]
    pub id: i64,
    pub name: String,
    pub remark: Option<String>,
    pub initial_limit: u16,
    pub order: String,
    pub media_types: Vec<String>,
    pub caption_keywords: Vec<String>,
    pub rules: TgTemplateRules,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize, Validate)]
pub struct TgDownloadTemplateSave {
    #[serde(default, with = "option_string_or_i64")]
    pub id: Option<i64>,
    #[validate(length(min = 1, max = 80))]
    pub name: String,
    #[validate(length(max = 255))]
    pub remark: Option<String>,
    #[validate(range(min = 1, max = 5000))]
    pub initial_limit: u16,
    #[validate(length(min = 3, max = 4))]
    pub order: String,
    pub media_types: Vec<String>,
    pub caption_keywords: Vec<String>,
    #[serde(default)]
    pub rules: TgTemplateRules,
}

#[derive(Debug, Clone, Deserialize, Validate)]
pub struct TgDownloadTemplateId {
    #[serde(with = "i64_to_string")]
    pub id: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TgDownloadTemplateList {
    pub list: Vec<TgDownloadTemplate>,
    pub invalid: Vec<InvalidTemplate>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InvalidTemplate {
    #[serde(with = "i64_to_string")]
    pub id: i64,
    pub name: String,
    pub reason: String,
}
