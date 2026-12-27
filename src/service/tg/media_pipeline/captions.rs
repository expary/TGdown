//! Render only the template once and keep the source text between links intact.
use super::{
    pipeline_error, sanitized_name, DeliveryFailure, DeliveryResult, PreparedMedia,
    TgDownloadRecord, TgDownloadTask, TgTemplateRules,
};

use std::borrow::Cow;

const MEDIA_LIMIT: usize = 1024;
const TEXT_LIMIT: usize = 4096;

pub(super) fn check_length(id: i32, caption: &str, standalone: bool) -> DeliveryResult<()> {
    let (kind, limit) = if standalone {
        ("独立文字", TEXT_LIMIT)
    } else {
        ("媒体说明", MEDIA_LIMIT)
    };
    let n = caption.chars().count();
    if n > limit {
        return Err(DeliveryFailure::preparing(id,pipeline_error(format!("来源消息 {id} 的{kind}展开后为 {n} 字，超过 {limit} 字上限。请缩短文案或替换内容后再发送"))));
    }
    Ok(())
}

fn render_template(
    template: &str,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
) -> String {
    let videos = batch
        .iter()
        .filter(|item| item.media_type == "video")
        .count();
    let images = batch
        .iter()
        .filter(|item| item.media_type == "image")
        .count();
    let total_size = batch.iter().filter_map(|item| item.size).sum::<u64>();
    let variables = [
        ("{original_caption}", record.caption.clone()),
        ("{original_filename}", record.original_file_name.clone()),
        ("{video_count}", videos.to_string()),
        ("{image_count}", images.to_string()),
        ("{total_size}", total_size.to_string()),
        ("{date}", record.date.clone()),
        (
            "{index}",
            batch
                .iter()
                .position(|item| item.message_id == record.message_id)
                .map(|index| (index + 1).to_string())
                .unwrap_or_else(|| "1".into()),
        ),
    ];
    // Only the template is syntax. Substitution values are literal text, even
    // when a Telegram caption or filename contains another variable name.
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        output.push_str(&rest[..open]);
        rest = &rest[open..];
        if let Some((key, value)) = variables.iter().find(|(key, _)| rest.starts_with(key)) {
            output.push_str(value);
            rest = &rest[key.len()..];
        } else {
            output.push('{');
            rest = &rest[1..];
        }
    }
    output.push_str(rest);
    output
}

fn tag_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

// Transform only tag spans. Separators (including CJK punctuation, newlines
// and repeated spaces) belong to the original text, not to the tag.
pub(super) fn process_hashtags(caption: &str, mode: &str) -> String {
    if !matches!(mode, "remove" | "only" | "normalize") {
        return caption.to_owned();
    }
    let mut output = String::with_capacity(caption.len());
    let mut start = 0;
    for (offset, _) in caption.match_indices('#') {
        if offset < start || caption[..offset].ends_with(|ch| tag_char(ch) || ch == '#') {
            continue;
        }
        let tail = caption[offset..].trim_start_matches('#');
        let len = tail.find(|ch| !tag_char(ch)).unwrap_or(tail.len());
        if len == 0 {
            continue;
        }
        let end = caption.len() - tail.len() + len;
        if mode == "only" {
            if !output.is_empty() {
                output.push(' ');
            }
            output.push_str(&caption[offset..end]);
        } else {
            output.push_str(&caption[start..offset]);
            if mode == "normalize" {
                output.push('#');
                output.push_str(&tail[..len]);
            }
        }
        start = end;
    }
    if mode != "only" {
        output.push_str(&caption[start..]);
    }
    output
}

// A Telegram album may have just one caption on any member. A preview is
// sent as an independent video, so an otherwise blank member can reuse the
// album's unambiguous caption. Use frozen sources for retry after cleanup.
pub(super) fn preview_caption<'a>(
    rules: &TgTemplateRules,
    record: &TgDownloadRecord,
    own: &'a str,
    batch: &[TgDownloadRecord],
) -> Cow<'a, str> {
    if rules.preview_caption_mode != "original" {
        return Cow::Borrowed("");
    }
    if rules.publish_mode != "album"
        || rules.group_mode == "message"
        || rules.caption_mode != "original"
        || record.grouped_id.is_none()
        || !record.caption.trim().is_empty()
        || !own.trim().is_empty()
    {
        return Cow::Borrowed(own);
    }
    // Never reintroduce a caption removed by the template's filters or
    // assign another video's description when the group has multiple titles.
    let mut shared: Option<String> = None;
    for source in batch.iter().filter(|source| {
        source.grouped_id == record.grouped_id && !source.caption.trim().is_empty()
    }) {
        let text = render(rules, source, batch);
        if text.trim().is_empty() {
            continue;
        }
        if shared.as_ref().is_some_and(|title| title != &text) {
            return Cow::Borrowed(own);
        }
        shared = Some(text);
    }
    shared.map(Cow::Owned).unwrap_or(Cow::Borrowed(own))
}

// On recovery the first attachment may already have been sent and cleaned.
// Reconstruct its title from the frozen album, never from just the pending tail.
pub(super) fn reply_title(
    batch: &[TgDownloadRecord],
    media: &[PreparedMedia],
    rules: &TgTemplateRules,
) -> Option<(i32, String)> {
    batch.iter().find_map(|record| {
        let caption = if let Some(item) = media.iter().find(|m| m.message_id == record.message_id) {
            item.caption.clone()
        } else if record.cover_published || !record.published_message_ids.is_empty() {
            render(rules, record, batch)
        } else {
            return None;
        };
        (!caption.trim().is_empty()).then_some((record.message_id, caption))
    })
}

pub(super) fn render_caption(
    task: &TgDownloadTask,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
) -> String {
    render(&task.rules, record, batch)
}

fn render(
    rules: &TgTemplateRules,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
) -> String {
    let mut caption = if rules.caption_mode == "template" {
        render_template(&rules.caption_template, record, batch)
    } else {
        record.caption.clone()
    };
    for replacement in &rules.caption_replacements {
        if !replacement.from.is_empty() {
            caption = caption.replace(&replacement.from, &replacement.to);
        }
    }
    if rules.block_links {
        caption = block_links(&caption);
    }
    if rules.hashtag_mode == "preserve" {
        caption
    } else {
        process_hashtags(&caption, &rules.hashtag_mode)
    }
}

pub(super) fn rendered_file_name(
    task: &TgDownloadTask,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
) -> String {
    let name = if task.rules.filename_mode == "template" {
        render_template(&task.rules.filename_template, record, batch)
    } else {
        record.original_file_name.clone()
    };
    sanitized_name(&name)
}

fn block_links(caption: &str) -> String {
    let mut out = String::with_capacity(caption.len());
    let mut start = 0;
    for (offset, _) in caption.char_indices() {
        if offset < start {
            continue;
        }
        let tail = &caption[offset..];
        let Some(prefix) = ["https://", "http://", "www.", "t.me/"]
            .into_iter()
            .find(|p| {
                tail.get(..p.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(p))
            })
        else {
            continue;
        };
        if caption[..offset]
            .ends_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@' | '-'))
        {
            continue;
        }
        let link = tail
            .split(|c: char| {
                c.is_whitespace() || "，。！？；：、…“”‘’（）【】《》「」『』<>\"'[]()".contains(c)
            })
            .next()
            .unwrap_or_default()
            .trim_end_matches(['.', ',', ':', ';', '!', '?']);
        if link.len() <= prefix.len() {
            continue;
        }
        out.push_str(&caption[start..offset]);
        out.push_str("[链接已屏蔽]");
        start = offset + link.len();
    }
    out.push_str(&caption[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tg::test_fixtures::{download_record, filter_task};

    #[test]
    fn link_filter_preserves_spacing_and_punctuation() {
        let mut task = filter_task();
        task.rules.block_links = true;
        let mut record = download_record(1, None, "image", vec![]);
        for (source, expected) in [
            ("第一行\n第二行  正文", "第一行\n第二行  正文"),
            ("详情：https://example.org/tg", "详情：[链接已屏蔽]"),
            (
                "第一行\n详情：t.me/example\n第二行",
                "第一行\n详情：[链接已屏蔽]\n第二行",
            ),
            ("标题 HTTPS://example.org/tg 结尾", "标题 [链接已屏蔽] 结尾"),
            ("链接 https://example.org/tg 尾注", "链接 [链接已屏蔽] 尾注"),
            (
                "  （WWW.foo.org），T.ME/one。\n\t(https://x.io/a?b=1). ",
                "  （[链接已屏蔽]），[链接已屏蔽]。\n\t([链接已屏蔽]). ",
            ),
            ("not.me/other www. https://", "not.me/other www. https://"),
        ] {
            record.caption = source.into();
            assert_eq!(
                render_caption(&task, &record, std::slice::from_ref(&record)),
                expected
            );
        }
    }

    #[test]
    fn user_text_never_becomes_template_syntax() {
        let mut task = filter_task();
        let mut record = download_record(2, None, "video", vec![]);
        record.caption = "源 {original_caption} {index} {video_count}".into();
        record.original_file_name = "clip-{index}.mp4".into();
        let batch = [download_record(1, None, "image", vec![]), record.clone()];
        task.rules.caption_mode = "template".into();
        task.rules.caption_template =
            "{original_caption}/{index}{index}/{video_count}/{unknown}".into();
        assert_eq!(
            render_caption(&task, &record, &batch),
            "源 {original_caption} {index} {video_count}/22/1/{unknown}"
        );
        task.rules.filename_mode = "template".into();
        task.rules.filename_template = "{index}-{original_filename}".into();
        assert_eq!(
            rendered_file_name(&task, &record, &batch),
            "2-clip-{index}.mp4"
        );
    }
}
