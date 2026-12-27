//! Compute counts over one immutable task snapshot. Copy only the requested
//! record window and small relationship descriptors into the HTTP response.
use super::*;
use crate::service::tg::receipts;
use std::collections::HashSet;

const SIZE: usize = 10;

#[derive(Default, Serialize)]
struct Upload {
    total: usize,
    downloaded: usize,
    confirmed: usize,
}

#[derive(Serialize)]
struct Delivery {
    #[serde(flatten)]
    receipts: ReceiptCounts,
    failed: usize,
    uncertain: usize,
    upload: Upload,
}

#[derive(Serialize)]
struct Album {
    group_id: String,
    count: usize,
    total_size: u64,
}

#[derive(Serialize)]
struct Reply {
    message_id: i32,
    reply_to_message_id: i32,
    target_exists: bool,
}

#[derive(Serialize)]
pub(in crate::service::tg::stg_download) struct DetailPage {
    task: TgDownloadTask,
    records: Vec<TgDownloadRecord>,
    total: usize,
    matched: usize,
    page: usize,
    delivery: Delivery,
    albums: Vec<Album>,
    album_page: usize,
    album_total: usize,
    album_items: usize,
    album_sizes: HashMap<String, usize>,
    replies: Vec<Reply>,
    reply_page: usize,
    reply_total: usize,
    reply_targets: Vec<i32>,
}

fn window(page: Option<usize>, count: usize) -> (usize, usize) {
    let page = page.unwrap_or(1).clamp(1, count.div_ceil(SIZE).max(1));
    (page, (page - 1) * SIZE)
}

pub(in crate::service::tg::stg_download) fn detail_page(
    detail: TgDownloadTaskDetail,
    query: TgTaskDetailQuery,
) -> DetailPage {
    let TgDownloadTaskDetail {
        task,
        records: history,
    } = detail;
    let matches = |r: &TgDownloadRecord| {
        query.grouped_id.is_none_or(|id| r.grouped_id == Some(id))
            && query
                .reply_to_message_id
                .is_none_or(|id| r.message_id == id || r.reply_to_message_id == Some(id))
    };
    let mut delivery = Delivery {
        receipts: ReceiptCounts::read(&history, task.rules.publish_mode == "cover_reply"),
        failed: 0,
        uncertain: 0,
        upload: Upload::default(),
    };
    let mut matched = 0;
    let mut reply_total = 0;
    // Preserve the first occurrence for equal-sized albums, even after restart.
    let mut groups: HashMap<i64, (usize, usize, u64)> = HashMap::new();
    for (index, row) in history.iter().enumerate() {
        matched += usize::from(matches(row));
        reply_total += usize::from(row.reply_to_message_id.is_some());
        if let Some(id) = row.grouped_id {
            let (_, count, bytes) = groups.entry(id).or_insert((index, 0, 0));
            *count += 1;
            *bytes = bytes.saturating_add(row.size.unwrap_or(0));
        }
        let confirmed = receipts::confirmed(&row.published_message_ids);
        if row.forward_via_upload {
            delivery.upload.total += 1;
            delivery.upload.downloaded +=
                usize::from(confirmed || matches!(row.status.as_str(), "downloaded" | "skipped"));
            delivery.upload.confirmed += usize::from(confirmed);
        }
        if !confirmed {
            if row.publish_in_progress {
                delivery.uncertain += 1;
            } else if row.status == "failed" || row.error.as_deref().is_some_and(|e| !e.is_empty())
            {
                delivery.failed += 1;
            }
        }
    }
    let (page, start) = window(query.page, matched);
    let records: Vec<_> = history
        .iter()
        .filter(|r| matches(r))
        .skip(start)
        .take(SIZE)
        .cloned()
        .collect();
    let album_sizes = records
        .iter()
        .filter_map(|row| row.grouped_id)
        .map(|id| (id.to_string(), groups[&id].1))
        .collect();
    let mut groups = groups
        .into_iter()
        .filter(|(_, (_, count, _))| *count > 1)
        .collect::<Vec<_>>();
    let album_total = groups.len();
    let album_items = groups.iter().map(|(_, (_, count, _))| count).sum();
    let (album_page, offset) = window(query.album_page, album_total);
    // Partition before sorting so only the ten requested groups need sorting.
    let key =
        |(_, (index, count, _)): &(i64, (usize, usize, u64))| (std::cmp::Reverse(*count), *index);
    if offset > 0 {
        groups.select_nth_unstable_by_key(offset, key);
    }
    let slice = &mut groups[offset..];
    if slice.len() > SIZE {
        slice.select_nth_unstable_by_key(SIZE, key);
    }
    let len = slice.len().min(SIZE);
    let slice = &mut slice[..len];
    slice.sort_unstable_by_key(key);
    let albums = slice
        .iter()
        .map(|(id, (_, count, total_size))| Album {
            group_id: id.to_string(),
            count: *count,
            total_size: *total_size,
        })
        .collect();
    let (reply_page, offset) = window(query.reply_page, reply_total);
    let pairs = history
        .iter()
        .filter_map(|r| Some((r.message_id, r.reply_to_message_id?)))
        .skip(offset)
        .take(SIZE)
        .collect::<Vec<_>>();
    // Check off-page targets without retaining a full message-to-record index.
    let wanted: HashSet<_> = records
        .iter()
        .filter_map(|r| r.reply_to_message_id)
        .chain(pairs.iter().map(|(_, id)| *id))
        .collect();
    let mut reply_targets = Vec::new();
    if !wanted.is_empty() {
        let mut missing = wanted;
        for row in history.iter() {
            if missing.remove(&row.message_id) {
                reply_targets.push(row.message_id);
            }
            if missing.is_empty() {
                break;
            }
        }
    }
    let replies = pairs
        .into_iter()
        .map(|(message_id, reply_to_message_id)| Reply {
            message_id,
            reply_to_message_id,
            target_exists: reply_targets.contains(&reply_to_message_id),
        })
        .collect();
    DetailPage {
        task,
        records,
        total: history.len(),
        matched,
        page,
        delivery,
        albums,
        album_page,
        album_total,
        album_items,
        album_sizes,
        replies,
        reply_page,
        reply_total,
        reply_targets,
    }
}
