//! Only the visible task cards and, when necessary, the open detail header.
//! Never clone caption templates, replacement tables or record histories here.
use super::*;
use std::collections::HashSet;

const SIZE: usize = 20;

#[derive(Serialize)]
struct Mode {
    publish_mode: String,
    preview_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    daily_forward_limit: Option<usize>,
}

#[derive(Serialize)]
struct Card {
    task_id: String,
    #[serde(with = "crate::common::ser::i64_to_string")]
    account_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_name: Option<String>,
    peer_id: String,
    chat_type: String,
    limit: u16,
    download_threads: u8,
    order: String,
    monitor: bool,
    template_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    template_update: Option<TgTemplateUpdate>,
    rules: Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    daily: Option<TgDailyQueue>,
    target_chat_id: Option<String>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    created_at: String,
    target_count: u32,
    downloaded_count: u32,
    deduplicated_count: u32,
    record_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transfer_progress: Option<TgTransferProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    forwarded_count: Option<usize>,
}

impl Card {
    fn capture(s: &DownloadTaskState) -> (Self, i64, Option<Receipts>) {
        let t = &s.task;
        let forward = t.rules.publish_mode == "forward";
        (
            Self {
                task_id: t.task_id.to_string(),
                account_id: t.account_id,
                account_name: None,
                peer_id: t.peer_id.to_string(),
                chat_type: t.chat_type.clone(),
                limit: t.limit,
                download_threads: t.download_threads,
                order: t.order.clone(),
                monitor: t.monitor,
                template_name: t.template_name.clone(),
                template_update: s.template_update(),
                target_chat_id: t.target_chat_id.clone(),
                rules: Mode {
                    publish_mode: t.rules.publish_mode.clone(),
                    preview_enabled: t.rules.preview_enabled,
                    daily_forward_limit: t.rules.daily_limit(),
                },
                daily: super::super::daily::view(t, super::super::daily::today()),
                status: s.visible_status().to_owned(),
                error: s.visible_error(),
                created_at: t.created_at.clone(),
                target_count: t.target_count,
                downloaded_count: t.downloaded_count,
                deduplicated_count: t.deduplicated_count,
                record_version: s.record_version.token.to_string(),
                current_file_name: (!forward).then(|| t.current_file_name.clone()).flatten(),
                transfer_progress: None,
                forwarded_count: None,
            },
            t.task_id,
            forward.then(|| Receipts::capture(s)),
        )
    }
    fn finish((mut card, id, receipts): (Self, i64, Option<Receipts>)) -> Self {
        if card.status == "running" {
            card.transfer_progress = transfer::progress(id);
        }
        card.forwarded_count = receipts.map(|r| r.read().confirmed);
        card
    }
}

#[derive(Serialize)]
pub(in crate::service::tg::stg_download) struct DownloadPage {
    total: usize,
    page: usize,
    list: Vec<Card>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected: Option<Card>,
}

fn matches(state: &DownloadTaskState, keyword: &str, accounts: &HashSet<i64>) -> bool {
    let task = &state.task;
    if keyword.is_empty() || accounts.contains(&task.account_id) {
        return true;
    }
    let status = match state.visible_status() {
        "pending" => "等待中",
        "running" => "执行中",
        "monitoring" => "监听中",
        "pausing" => "暂停中",
        "paused" => "已暂停",
        "completed" => "已完成",
        "error" => "失败",
        _ => "",
    };
    let mode = match (task.rules.publish_mode.as_str(), task.rules.preview_enabled) {
        ("forward", _) => "原样转发",
        ("none", false) => "只下载",
        ("none", true) => "仅发布视频预览",
        (_, true) => "下载后发布 · 含预览",
        _ => "下载后发布",
    };
    [
        task.task_id.to_string().as_str(),
        task.account_id.to_string().as_str(),
        task.peer_id.to_string().as_str(),
        task.target_chat_id.as_deref().unwrap_or_default(),
        task.chat_type.as_str(),
        state.visible_status(),
        status,
        state.pending_control.as_ref().map_or("", |op| op.message()),
        task.template_name.as_deref().unwrap_or_default(),
        mode,
        if task.rules.publish_mode == "forward" {
            ""
        } else {
            task.current_file_name.as_deref().unwrap_or_default()
        },
    ]
    .into_iter()
    .any(|field| field.to_lowercase().contains(keyword))
}

pub(in crate::service::tg::stg_download) async fn download_page(
    query: TgTaskListQuery,
) -> DownloadPage {
    let keyword = query
        .keyword
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let mut accounts: HashSet<i64> = query
        .account_ids
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.parse().ok())
        .collect();
    let searched = if keyword.is_empty() {
        None
    } else {
        let ids =
            registry::read_all(|tasks| tasks.values().map(|s| s.task.account_id).collect()).await;
        let names = account_names(ids).await;
        accounts.extend(
            names
                .iter()
                .filter(|(_, name)| name.to_lowercase().contains(&keyword))
                .map(|(id, _)| *id),
        );
        Some(names)
    };
    let (total, page, rows, selected) = registry::read_all(|tasks| {
        let mut matched = tasks
            .values()
            .filter(|s| matches(s, &keyword, &accounts))
            .collect::<Vec<_>>();
        let total = matched.len();
        let page = query
            .page
            .unwrap_or(1)
            .clamp(1, total.div_ceil(SIZE).max(1));
        newest_first(&mut matched);
        let visible = &matched[(page - 1) * SIZE..total.min(page * SIZE)];
        let selected = query
            .selected_task_id
            .filter(|id| !visible.iter().any(|s| s.task.task_id == *id))
            .and_then(|id| tasks.get(&id))
            .map(Card::capture);
        let rows = visible.iter().map(|s| Card::capture(s)).collect::<Vec<_>>();
        (total, page, rows, selected)
    })
    .await;
    let mut result = DownloadPage {
        total,
        page,
        list: rows.into_iter().map(Card::finish).collect(),
        selected: selected.map(Card::finish),
    };
    let names = match searched {
        Some(names) => names,
        None => {
            account_names(
                result
                    .list
                    .iter()
                    .chain(&result.selected)
                    .map(|r| r.account_id)
                    .collect(),
            )
            .await
        }
    };
    for row in result.list.iter_mut().chain(&mut result.selected) {
        row.account_name = names.get(&row.account_id).cloned();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tg::test_fixtures::filter_task;

    #[test]
    fn search_and_cards_agree_while_a_control_reply_is_unresolved() {
        let mut state = DownloadTaskState::new(filter_task());
        let accounts = HashSet::new();
        assert!(matches(&state, "等待中", &accounts));
        state.pending_control = Some(registry::PendingControl::Delete);
        let card = Card::capture(&state).0;
        assert_eq!(card.status, "error");
        assert_eq!(card.error, state.task_view().error);
        assert!(!matches(&state, "等待中", &accounts));
        for keyword in ["error", "失败", "待核对"] {
            assert!(matches(&state, keyword, &accounts));
        }
    }
}
