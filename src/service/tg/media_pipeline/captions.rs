//! Render only the template once and keep the source text between links intact.
use super::{
    pipeline_error, sanitized_name, DeliveryFailure, DeliveryResult, PreparedMedia,
    TgDownloadRecord, TgDownloadTask, TgTemplateRules,
};

use crate::model::tg::args::atg_caption::TgCaptionKind;
use crate::service::tg::formatted_text::Caption;
use std::borrow::Cow;

mod edits;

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
    source: &Caption,
) -> Caption {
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
        ("{original_caption}", source.text.clone()),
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
    let mut output = Caption {
        text: String::with_capacity(template.len()),
        entities: vec![],
    };
    let mut previous = 0;
    let mut units = 0;
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        output.text.push_str(&rest[..open]);
        rest = &rest[open..];
        if let Some((key, value)) = variables.iter().find(|(key, _)| rest.starts_with(key)) {
            if *key == "{original_caption}" && !source.entities.is_empty() {
                units += output.text[previous..].encode_utf16().count() as i32;
                previous = output.text.len();
                output
                    .entities
                    .extend(source.entities.iter().cloned().map(|mut entity| {
                        entity.offset += units;
                        entity
                    }));
            }
            output.text.push_str(value);
            rest = &rest[key.len()..];
        } else {
            output.text.push('{');
            rest = &rest[1..];
        }
    }
    output.text.push_str(rest);
    output
}

fn tag_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

// Transform only tag spans. Separators (including CJK punctuation, newlines
// and repeated spaces) belong to the original text, not to the tag.
fn filter_hashtags(value: &mut Caption, mode: &str) {
    if !matches!(mode, "remove" | "only" | "normalize") {
        return;
    }
    let caption = &value.text;
    let mut changes = Vec::new();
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
        match mode {
            "only" => {
                if offset > start {
                    changes.push((start..offset, if start == 0 { "" } else { " " }));
                }
            }
            "normalize" => {
                let last_hash = caption.len() - tail.len() - 1;
                if last_hash > offset {
                    changes.push((offset..last_hash, ""));
                }
            }
            _ => changes.push((offset..end, "")),
        }
        start = end;
    }
    if mode == "only" && start < caption.len() {
        changes.push((start..caption.len(), ""));
    }
    edits::apply(value, changes);
}

#[cfg(test)]
pub(super) fn process_hashtags(text: &str, mode: &str) -> String {
    let mut caption = Caption::plain(text);
    filter_hashtags(&mut caption, mode);
    caption.text
}

// A Telegram album may have just one caption on any member. A preview is
// sent as an independent video, so an otherwise blank member can reuse the
// album's unambiguous caption. Use frozen sources for retry after cleanup.
pub(super) fn preview_caption<'a>(
    rules: &TgTemplateRules,
    record: &TgDownloadRecord,
    own: &'a Caption,
    batch: &[TgDownloadRecord],
) -> Cow<'a, Caption> {
    if rules.preview_caption_mode != "original" {
        return Cow::Borrowed(Caption::empty());
    }
    if rules.publish_mode != "album"
        || rules.group_mode == "message"
        || rules.caption_mode != "original"
        || record.grouped_id.is_none()
        || !record.caption.trim().is_empty()
        || !own.text.trim().is_empty()
    {
        return Cow::Borrowed(own);
    }
    // Never reintroduce a caption removed by the template's filters or
    // assign another video's description when the group has multiple titles.
    let mut shared: Option<Caption> = None;
    for source in batch.iter().filter(|source| {
        source.grouped_id == record.grouped_id && !source.caption.trim().is_empty()
    }) {
        let text = render(rules, source, batch);
        if text.text.trim().is_empty() {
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
) -> Option<(i32, Caption)> {
    batch.iter().find_map(|record| {
        let caption = if let Some(item) = media.iter().find(|m| m.message_id == record.message_id) {
            item.caption.clone()
        } else if record.cover_published || !record.published_message_ids.is_empty() {
            render(rules, record, batch)
        } else {
            return None;
        };
        (!caption.text.trim().is_empty()).then_some((record.message_id, caption))
    })
}

pub(super) fn render_caption(
    task: &TgDownloadTask,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
) -> Caption {
    render(&task.rules, record, batch)
}

fn render(
    rules: &TgTemplateRules,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
) -> Caption {
    let source = Caption::source(record);
    let mut caption = if rules.caption_mode == "template" {
        render_template(&rules.caption_template, record, batch, &source)
    } else {
        source
    };
    for replacement in &rules.caption_replacements {
        if replacement.from.is_empty() || replacement.from == replacement.to {
            continue;
        }
        if caption.entities.is_empty() {
            caption.text = caption.text.replace(&replacement.from, &replacement.to);
        } else {
            let changes = caption
                .text
                .match_indices(&replacement.from)
                .map(|(offset, s)| (offset..offset + s.len(), replacement.to.as_str()))
                .collect();
            edits::apply(&mut caption, changes);
        }
    }
    if rules.block_links {
        block_links(&mut caption);
    }
    filter_hashtags(&mut caption, &rules.hashtag_mode);
    caption
}

pub(super) fn rendered_file_name(
    task: &TgDownloadTask,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
) -> String {
    let name = if task.rules.filename_mode == "template" {
        render_template(
            &task.rules.filename_template,
            record,
            batch,
            &Caption::source(record),
        )
        .text
    } else {
        record.original_file_name.clone()
    };
    sanitized_name(&name)
}

fn block_links(value: &mut Caption) {
    // An inline link can have a harmless-looking label and no URL in the text.
    value
        .entities
        .retain(|e| !matches!(e.kind, TgCaptionKind::TextLink { .. }));
    let caption = &value.text;
    let mut changes = Vec::new();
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
        start = offset + link.len();
        changes.push((offset..start, "[链接已屏蔽]"));
    }
    edits::apply(value, changes);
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
                render_caption(&task, &record, std::slice::from_ref(&record)).text,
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
            render_caption(&task, &record, &batch).text,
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
