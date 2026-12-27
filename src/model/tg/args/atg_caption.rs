//! Portable formatting attached to the frozen source text. The same JSON
//! shape is used by Bot API entities and caption_entities.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgCaptionEntity {
    /// Offsets and lengths are UTF-16 code units, including for the Bot API.
    pub offset: i32,
    pub length: i32,
    #[serde(flatten)]
    pub kind: TgCaptionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TgCaptionKind {
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Spoiler,
    Code,
    Pre { language: String },
    TextLink { url: String },
    Blockquote,
    ExpandableBlockquote,
}
