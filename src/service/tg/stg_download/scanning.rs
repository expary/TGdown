//! Read a bounded source window. Never persist a cursor or admit a transfer here.

use super::forward;
use super::source::{ensure_message_peer, media_info, peer_ref};
use super::state::{needs_monitor_seed, seed_cursor};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadTask, TgMediaItem, TgMediaScan};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::model::tg::download_persistence::HistoryScan;
use crate::model::tg::model::mtg_account::TgAccountModel;
use crate::service::tg::{formatted_text, login_pool, task_chat};
use validator::Validate;

// `limit` is the number of media items requested by the UI. Telegram history
// also contains text and service messages, so the iterator must be allowed to
// inspect more messages before deciding that the requested media is unavailable.
pub(super) const MAX_SCAN_MESSAGES: usize = 5000;
// Allow the rest of the last Telegram album and one lookahead message. The
// lookahead must never be included in the cursor of the completed batch.
const SCAN_ALBUM_LOOKAHEAD: usize = 10;
const MONITOR_SCAN_MEDIA_LIMIT: u16 = 200;

pub(super) fn monitor_batch_size(configured: Option<std::num::NonZeroU16>) -> u16 {
    configured.map_or(MONITOR_SCAN_MEDIA_LIMIT, |n| {
        n.get().min(MONITOR_SCAN_MEDIA_LIMIT)
    })
}

fn contains_keyword(text: &str, keywords: &[String]) -> bool {
    keywords.iter().any(|keyword| {
        !keyword.trim().is_empty() && text.to_lowercase().contains(&keyword.trim().to_lowercase())
    })
}

fn media_type_matches(media_types: &[String], item: &TgMediaItem) -> bool {
    media_types.is_empty() || media_types.iter().any(|value| value == &item.media_type)
}

fn size_matches(rules: &TgTemplateRules, item: &TgMediaItem) -> bool {
    let min = u64::from(rules.min_size_mb).saturating_mul(1024 * 1024);
    let max = u64::from(rules.max_size_mb).saturating_mul(1024 * 1024);
    if min == 0 && max == 0 {
        return true;
    }
    let Some(size) = item.size else {
        return false;
    };
    (min == 0 || size >= min) && (max == 0 || size <= max)
}

fn item_excluded(rules: &TgTemplateRules, item: &TgMediaItem) -> bool {
    contains_keyword(&item.caption, &rules.exclude_keywords)
}

fn item_keyword_matches(keywords: &[String], item: &TgMediaItem) -> bool {
    keywords.is_empty() || contains_keyword(&item.caption, keywords)
}

pub(super) fn task_media_matches(
    task: &TgDownloadTask,
    item: &TgMediaItem,
    _group_caption: &str,
    group_has_keyword: bool,
) -> bool {
    let rules = &task.rules;
    if !media_type_matches(&task.media_types, item) || !size_matches(rules, item) {
        return false;
    }
    if item_excluded(rules, item) {
        return false;
    }
    if task.caption_keywords.is_empty() {
        return true;
    }
    let item_has_keyword = item_keyword_matches(&task.caption_keywords, item);
    let group_matches = match rules.keyword_scope.as_str() {
        "group" => group_has_keyword,
        _ if rules.include_album_siblings => group_has_keyword,
        _ => item_has_keyword,
    };
    group_matches && (rules.include_album_siblings || item_has_keyword)
}

/// Apply task rules to one message or one complete Telegram album.
pub(super) fn filter_task_group(
    task: &TgDownloadTask,
    group: Vec<TgMediaItem>,
) -> Vec<TgMediaItem> {
    let group_caption = group
        .iter()
        .map(|item| item.caption.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if task.rules.keyword_scope == "group"
        && contains_keyword(&group_caption, &task.rules.exclude_keywords)
    {
        return Vec::new();
    }
    let group_has_keyword = task.caption_keywords.is_empty()
        || if task.rules.keyword_scope == "group" {
            contains_keyword(&group_caption, &task.caption_keywords)
        } else {
            group
                .iter()
                .any(|item| item_keyword_matches(&task.caption_keywords, item))
        };
    group
        .into_iter()
        .filter(|item| task_media_matches(task, item, &group_caption, group_has_keyword))
        .collect()
}

/// Resolve the requested scan order while keeping old requests newest-first.
/// The reverse field is retained as a compatibility alias where true means oldest-first.
pub(super) fn scan_ascending(arg: &TgMediaScan) -> Result<bool> {
    match arg.order.as_deref() {
        Some("asc") => Ok(true),
        Some("desc") => Ok(false),
        Some(_) => Err(Error::bad_request("下载顺序必须为 asc 或 desc")),
        None => Ok(arg.reverse.unwrap_or(false)),
    }
}

pub(super) fn normalized_order(order: Option<&str>, reverse: Option<bool>) -> Result<String> {
    match order {
        Some("asc") => Ok("asc".into()),
        Some("desc") => Ok("desc".into()),
        Some(_) => Err(Error::bad_request("下载顺序必须为 asc 或 desc")),
        None if reverse.unwrap_or(false) => Ok("asc".into()),
        None => Ok("desc".into()),
    }
}

pub(super) fn task_order(
    requested_order: Option<&str>,
    requested_reverse: Option<bool>,
    template_order: Option<&str>,
) -> Result<String> {
    normalized_order(template_order.or(requested_order), requested_reverse)
}

pub(super) async fn scan_impl(arg: TgMediaScan) -> Result<Vec<TgMediaItem>> {
    scan_batch(arg, None, None, None)
        .await
        .map(|page| page.items)
}

pub(super) fn backfill_timestamp(rules: &TgTemplateRules) -> Result<Option<i64>> {
    if rules.backfill_mode != "date" || rules.download_mode == "monitor" {
        return Ok(None);
    }
    let value = rules.backfill_date.as_deref().unwrap_or_default().trim();
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|date| Some(date.and_utc().timestamp()))
        .ok_or_else(|| Error::bad_request("回溯起始日期格式无效"))
}

// A truncated initial result would advance the monitor past undownloaded history.
// Reject the whole scan before it can return a cursor or a partial album.
pub(super) fn append_scan_group(
    task: &TgDownloadTask,
    selected: &mut Vec<TgMediaItem>,
    group: Vec<TgMediaItem>,
    backfill_limit: Option<std::num::NonZeroU16>,
) -> Result<()> {
    let mut matched = filter_task_group(task, group);
    if task.rules.publish_mode == "forward" {
        forward::group_transport(&mut matched);
    }
    if let Some(limit) = backfill_limit {
        if selected.len() + matched.len() > usize::from(limit.get()) {
            return Err(Error::bad_request(format!(
                "首次回溯匹配超过 {limit} 条，本轮未下载。请缩小回溯范围或调整首次回溯上限。"
            )));
        }
    }
    selected.extend(matched);
    Ok(())
}

pub(super) fn within_scan_window(
    scanned: usize,
    pending_group_id: Option<i64>,
    next_group_id: Option<i64>,
) -> Result<bool> {
    if scanned < MAX_SCAN_MESSAGES {
        return Ok(true);
    }
    if pending_group_id.is_none() || pending_group_id != next_group_id {
        return Ok(false);
    }
    if scanned >= MAX_SCAN_MESSAGES + SCAN_ALBUM_LOOKAHEAD - 1 {
        return Err(Error::bad_request("相册超出预期大小，已保留本轮扫描游标"));
    }
    Ok(true)
}

pub(super) struct ScanPage {
    pub(super) items: Vec<TgMediaItem>,
    pub(super) through: Option<i32>,
    pub(super) before: Option<i32>,
}

impl ScanPage {
    pub(super) fn empty(through: Option<i32>) -> Self {
        Self {
            items: Vec::new(),
            through,
            before: None,
        }
    }
}

/// One source window. A boundary lookahead is never consumed as a new page's
/// first item; the next request uses the last consumed ID as an exclusive offset.
pub(super) struct ScanWindow<'a> {
    task: Option<&'a TgDownloadTask>,
    after: Option<i32>,
    previous: Option<HistoryScan>,
    requested: usize,
    backfill_limit: Option<std::num::NonZeroU16>,
    date: Option<i64>,
    unlimited: bool,
    scanned: usize,
    last: Option<i32>,
    highest: Option<i32>,
    selected: Vec<TgMediaItem>,
    group: Vec<TgMediaItem>,
    group_id: Option<i64>,
}

impl<'a> ScanWindow<'a> {
    pub(super) fn new(
        task: Option<&'a TgDownloadTask>,
        after: Option<i32>,
        previous: Option<HistoryScan>,
        limit: u16,
        backfill_limit: Option<std::num::NonZeroU16>,
    ) -> Result<Self> {
        let unlimited = task
            .is_some_and(|t| matches!(t.rules.backfill_mode.as_str(), "all" | "date"))
            && after.is_none();
        let daily = task.is_some_and(|t| t.rules.daily_limit().is_some());
        let date = task
            .map(|t| backfill_timestamp(&t.rules))
            .transpose()?
            .flatten();
        Ok(Self {
            task,
            after,
            previous,
            date,
            // Publishing an entire channel can span thousands of daily runs.
            // Persist bounded metadata windows even for an unbounded scope.
            unlimited: unlimited && !daily,
            // A daily queue admits only its budgeted prefix to file transfer.
            // Its history scope must not be cut off by the immediate-download
            // match cap; count mode still stops at the explicit requested count.
            backfill_limit: backfill_limit.filter(|_| !daily),
            requested: if unlimited {
                usize::MAX
            } else {
                usize::from(limit)
            },
            scanned: 0,
            last: None,
            highest: previous.map(|page| page.newest),
            selected: Vec::new(),
            group: Vec::new(),
            group_id: None,
        })
    }

    fn matched(&self) -> usize {
        self.previous.map_or(0, |page| page.selected) + self.selected.len()
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(task) = self.task.filter(|_| !self.group.is_empty()) {
            append_scan_group(
                task,
                &mut self.selected,
                std::mem::take(&mut self.group),
                self.backfill_limit,
            )?;
            self.group_id = None;
            if let Some(limit) = self.backfill_limit {
                if self.matched() > usize::from(limit.get()) {
                    return Err(Error::bad_request(format!("首次回溯匹配超过 {limit} 条，本轮未下载。请缩小回溯范围或调整首次回溯上限。")));
                }
            }
        }
        Ok(())
    }

    pub(super) fn wants_more(&self) -> bool {
        self.matched() < self.requested
            && (self.unlimited || self.scanned < MAX_SCAN_MESSAGES || self.group_id.is_some())
    }

    pub(super) fn push(
        &mut self,
        id: i32,
        date: i64,
        group: Option<i64>,
        item: Option<TgMediaItem>,
    ) -> Result<bool> {
        if !self.unlimited && !within_scan_window(self.scanned, self.group_id, group)? {
            return Ok(false);
        }
        if self.previous.is_some_and(|previous| id >= previous.before) {
            return Err(Error::Message(
                "历史分页返回了重复消息，已保留上次位置".into(),
            ));
        }
        if self.date.is_some_and(|start| date < start) {
            if self.after.is_none() {
                self.highest.get_or_insert(id);
                return Ok(false);
            }
            self.scanned += 1;
            self.last = Some(id);
            return Ok(true);
        }
        if !self.group.is_empty() && self.group_id != group {
            self.flush()?;
            if self.matched() >= self.requested {
                return Ok(false);
            }
        }
        self.scanned += 1;
        self.last = Some(id);
        self.highest = Some(self.highest.map_or(id, |current| current.max(id)));
        let Some(item) = item else {
            return Ok(true);
        };
        if let Some(task) = self.task {
            self.group.push(item);
            if matches!(task.rules.group_mode.as_str(), "album" | "auto") && group.is_some() {
                self.group_id = group;
            } else {
                self.flush()?;
            }
        } else {
            self.selected.push(item);
        }
        Ok(true)
    }

    pub(super) fn finish(mut self, ascending: bool, exhausted: bool) -> Result<ScanPage> {
        self.flush()?;
        let incremental = self.after.is_some();
        let before = if !exhausted
            && self.task.is_some()
            && !incremental
            && !self.unlimited
            && self.scanned >= MAX_SCAN_MESSAGES
            && self.matched() < self.requested
        {
            self.last.filter(|&id| id > 1)
        } else {
            None
        };
        if self.previous.is_none() && before.is_none() && incremental != ascending {
            self.selected.reverse();
        }
        Ok(ScanPage {
            items: self.selected,
            through: if incremental { self.last } else { self.highest },
            before,
        })
    }
}

pub(super) async fn scan_batch(
    arg: TgMediaScan,
    after_message_id: Option<i32>,
    scheduled: Option<(&TgDownloadTask, &tokio_util::sync::CancellationToken)>,
    previous: Option<HistoryScan>,
) -> Result<ScanPage> {
    let task = scheduled.map(|(task, _)| task);
    arg.validate()
        .map_err(|e| Error::bad_request(format!("参数校验失败: {e}")))?;
    let ascending = scan_ascending(&arg)?;
    let cfg = TgAccountModel::get_login_config(arg.account_id).await?;
    let entry = login_pool::get_or_create(arg.account_id, cfg.api_id, &cfg.session_path).await?;
    let (client, session) = {
        let sess = entry.lock().await;
        if !sess
            .client
            .is_authorized()
            .await
            .map_err(|e| Error::Message(format!("检查登录状态失败: {e}")))?
        {
            return Err(Error::bad_request("该账号尚未登录"));
        }
        (sess.client.clone(), sess.session.clone())
    };
    let peer_id = peer_ref(arg.peer_id, &arg.chat_type)?;
    let peer = task_chat::resolve(&client, &session, peer_id)
        .await
        .map_err(|e| Error::Message(format!("解析群组失败: {e}")))?;
    // noforwards concerns the direct forward RPC. The reader still needs an
    // accessible attachment and a successful file read for each upload.
    let forwarding = task.is_some_and(|t| t.rules.publish_mode == "forward");
    let source_restricted = forwarding
        && task_chat::Access::from_peer(&peer)
            .map_err(|e| Error::Message(e.into()))?
            .protected;
    let peer_ref = peer
        .to_ref()
        .await
        .map_err(|e| Error::Message(format!("读取群组失败: {e}")))?
        .ok_or_else(|| Error::Message("群组引用不可用".into()))?;
    if task.is_some_and(|task| needs_monitor_seed(task, after_message_id)) {
        // Only the newest message ID matters, even in a text-only group.
        let newest = client
            .iter_messages(peer_ref)
            .limit(1)
            .next()
            .await
            .map_err(|e| Error::Message(format!("读取最新消息失败: {e}")))?;
        if let Some(message) = &newest {
            ensure_message_peer(peer_id, message.peer_id())?;
        }
        return Ok(ScanPage::empty(seed_cursor(
            newest.map(|message| message.id()),
        )));
    }
    let backfill_limit = if task.is_some() && after_message_id.is_none() {
        crate::config::APPCOFIG.workers.tg_max_backfill_items
    } else {
        None
    };
    let mut window = ScanWindow::new(
        task,
        after_message_id,
        previous,
        arg.limit.unwrap_or(50),
        backfill_limit,
    )?;
    let mut iter = client.iter_messages(peer_ref);
    if let Some(after_message_id) = after_message_id {
        iter = iter.offset_id(after_message_id).reverse(true);
    } else if let Some(previous) = previous {
        iter = iter.offset_id(previous.before);
    }
    let mut iter = if window.unlimited {
        iter
    } else {
        iter.limit(MAX_SCAN_MESSAGES + SCAN_ALBUM_LOOKAHEAD)
    };
    let mut exhausted = false;
    while window.wants_more() {
        if scheduled.is_some_and(|(_, cancel)| cancel.is_cancelled()) {
            // A paused scan keeps the last completed page, never a partial album.
            return Ok(ScanPage::empty(None));
        }
        let Some(message) = iter
            .next()
            .await
            .map_err(|e| Error::Message(format!("读取消息失败: {e}")))?
        else {
            exhausted = true;
            break;
        };
        ensure_message_peer(peer_id, message.peer_id())?;
        let message_group_id = message.grouped_id();
        let item = (|| {
            let media = message.media();
            let (file_name, media_type, size, source_media) =
                match media.as_ref().and_then(media_info) {
                    Some((name, kind, size, identity)) => (name, kind, size, Some(identity)),
                    None if task.is_some_and(|task| task.rules.publish_mode == "forward")
                        && !message.text().is_empty() =>
                    {
                        ("message.txt".into(), "message".into(), None, None)
                    }
                    None => return None,
                };
            Some(TgMediaItem {
                direct_forward_restricted: source_restricted
                    || (forwarding && task_chat::message_protected(&message.raw)),
                message_id: message.id(),
                source_media,
                source_tg_video: media_type == "video"
                    && media.as_ref().is_some_and(super::source::telegram_video),
                file_name,
                media_type,
                size,
                grouped_id: message_group_id,
                reply_to_message_id: message.reply_to_message_id(),
                caption: message.text().to_string(),
                caption_entities: formatted_text::capture(&message),
                date: message.date().to_string(),
                downloaded: false,
            })
        })();
        if !window.push(
            message.id(),
            message.date().as_second(),
            message_group_id,
            item,
        )? {
            break;
        }
    }
    window.finish(ascending, exhausted)
}
