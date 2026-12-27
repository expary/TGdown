//! Telegram sends plain text and a separate set of UTF-16 ranges. Never parse
//! the text itself as markup: filenames, underscores and backticks are literal.
use crate::model::tg::args::atg_caption::{TgCaptionEntity as Entity, TgCaptionKind as Kind};
use crate::model::tg::args::atg_download::TgDownloadRecord;
use grammers_client::message::Message;
use grammers_tl_types::{enums::MessageEntity as Tl, types};

pub(super) fn capture(message: &Message) -> Vec<Entity> {
    message
        .fmt_entities()
        .into_iter()
        .flatten()
        .filter_map(from_tl)
        .collect()
}

// Telegram detects URLs, commands, mentions and tags from the final text.
// Do not copy account-specific input users or premium emoji into a different
// sender's request. Their visible text is already present in the caption.
fn from_tl(entity: &Tl) -> Option<Entity> {
    let kind = match entity {
        Tl::Bold(_) => Kind::Bold,
        Tl::Italic(_) => Kind::Italic,
        Tl::Underline(_) => Kind::Underline,
        Tl::Strike(_) => Kind::Strikethrough,
        Tl::Spoiler(_) => Kind::Spoiler,
        Tl::Code(_) => Kind::Code,
        Tl::Pre(e) => Kind::Pre {
            language: e.language.clone(),
        },
        Tl::TextUrl(e) => Kind::TextLink { url: e.url.clone() },
        Tl::Blockquote(e) if e.collapsed => Kind::ExpandableBlockquote,
        Tl::Blockquote(_) => Kind::Blockquote,
        _ => return None,
    };
    Some(Entity {
        offset: entity.offset(),
        length: entity.length(),
        kind,
    })
}

fn to_tl(entity: &Entity) -> Tl {
    let Entity {
        offset,
        length,
        ref kind,
    } = *entity;
    match kind {
        Kind::Bold => types::MessageEntityBold { offset, length }.into(),
        Kind::Italic => types::MessageEntityItalic { offset, length }.into(),
        Kind::Underline => types::MessageEntityUnderline { offset, length }.into(),
        Kind::Strikethrough => types::MessageEntityStrike { offset, length }.into(),
        Kind::Spoiler => types::MessageEntitySpoiler { offset, length }.into(),
        Kind::Code => types::MessageEntityCode { offset, length }.into(),
        Kind::Pre { language } => types::MessageEntityPre {
            offset,
            length,
            language: language.clone(),
        }
        .into(),
        Kind::TextLink { url } => types::MessageEntityTextUrl {
            offset,
            length,
            url: url.clone(),
        }
        .into(),
        Kind::Blockquote | Kind::ExpandableBlockquote => types::MessageEntityBlockquote {
            offset,
            length,
            collapsed: matches!(kind, Kind::ExpandableBlockquote),
        }
        .into(),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Caption {
    pub text: String,
    pub entities: Vec<Entity>,
}

impl Caption {
    #[cfg(test)]
    pub(super) fn plain(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            entities: vec![],
        }
    }

    pub(super) fn empty() -> &'static Self {
        static EMPTY: Caption = Caption {
            text: String::new(),
            entities: Vec::new(),
        };
        &EMPTY
    }

    pub(super) fn source(record: &TgDownloadRecord) -> Self {
        let mut source = Self {
            text: record.caption.clone(),
            entities: record.caption_entities.clone(),
        };
        if !source.entities.is_empty() {
            // A damaged snapshot must not split a surrogate pair or make the
            // whole album fail with ENTITY_BOUNDS_INVALID.
            let units: Vec<_> = source.text.encode_utf16().collect();
            let boundary = |p: i32| {
                let i = p as usize;
                i == units.len() || units.get(i).is_some_and(|u| !(0xdc00..=0xdfff).contains(u))
            };
            source.entities.retain(|e| {
                e.length > 0
                    && boundary(e.offset)
                    && e.offset.checked_add(e.length).is_some_and(boundary)
            });
        }
        source
    }

    pub(super) fn account_entities(&self) -> impl Iterator<Item = Tl> + '_ {
        self.entities.iter().map(to_tl)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tg::test_fixtures::download_record;

    #[test]
    fn caption_formats_roundtrip_between_mtproto_and_bot_json() {
        for (kind, expected) in [
            (Kind::Bold, "bold"),
            (Kind::Italic, "italic"),
            (Kind::Underline, "underline"),
            (Kind::Strikethrough, "strikethrough"),
            (Kind::Spoiler, "spoiler"),
            (Kind::Code, "code"),
            (
                Kind::Pre {
                    language: "markdown".into(),
                },
                "pre",
            ),
            (
                Kind::TextLink {
                    url: "https://example.org/path?a=b".into(),
                },
                "text_link",
            ),
            (Kind::Blockquote, "blockquote"),
            (Kind::ExpandableBlockquote, "expandable_blockquote"),
        ] {
            let entity = Entity {
                offset: 3,
                length: 4,
                kind,
            };
            let raw = to_tl(&entity);
            assert_eq!(from_tl(&raw).unwrap(), entity);
            let wire = serde_json::to_value(&entity).unwrap();
            assert_eq!(wire["type"], expected);
            assert_eq!(wire["offset"], 3);
            assert_eq!(wire["length"], 4);
            assert_eq!(serde_json::from_value::<Entity>(wire).unwrap(), entity);
        }
    }

    #[test]
    fn caption_rejects_malformed_utf16_ranges_and_loads_old_plain_records() {
        let mut row = download_record(7, None, "image", vec![]);
        row.caption = "🌍中文".into();
        let plain = serde_json::to_value(&row).unwrap();
        assert!(plain.get("caption_entities").is_none());
        assert_eq!(
            serde_json::from_value::<TgDownloadRecord>(plain).unwrap(),
            row
        );
        for (offset, length) in [
            (-1, 1),
            (0, 1),
            (1, 2),
            (0, 0),
            (2, 3),
            (2, i32::MAX),
            (2, 2),
        ] {
            row.caption_entities.push(Entity {
                offset,
                length,
                kind: Kind::Code,
            });
        }
        let restored = Caption::source(&row);
        assert_eq!(restored.text, row.caption);
        assert_eq!(restored.entities, row.caption_entities[6..]);
    }
}
