//! Render only the template once and keep the source text between links intact.
use super::{sanitized_name, TgDownloadRecord, TgDownloadTask, TELEGRAM_CAPTION_LIMIT};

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

fn is_hashtag_token(token: &str) -> bool {
    let mut chars = token.chars();
    if chars.next() != Some('#') {
        return false;
    }
    chars.any(|character| character.is_alphanumeric() || character == '_')
}

pub(super) fn process_hashtags(caption: &str, mode: &str) -> String {
    match mode {
        "remove" => caption
            .split_whitespace()
            .filter(|token| !is_hashtag_token(token))
            .collect::<Vec<_>>()
            .join(" "),
        "only" => caption
            .split_whitespace()
            .filter(|token| is_hashtag_token(token))
            .collect::<Vec<_>>()
            .join(" "),
        "normalize" => caption
            .split_whitespace()
            .map(|token| {
                if is_hashtag_token(token) {
                    format!("#{}", token.trim_start_matches('#'))
                } else {
                    token.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => caption.to_string(),
    }
}

pub(super) fn render_caption(
    task: &TgDownloadTask,
    record: &TgDownloadRecord,
    batch: &[TgDownloadRecord],
) -> String {
    let rules = &task.rules;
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
    caption = process_hashtags(&caption, &rules.hashtag_mode);
    caption.chars().take(TELEGRAM_CAPTION_LIMIT).collect()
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
    use crate::service::tg::stg_download::tests::{download_record, filter_task};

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
