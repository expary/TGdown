//! Filters find matches at UTF-8 byte boundaries. Convert the disjoint edits
//! to UTF-16 once, then map each original entity's two boundaries together.
use super::Caption;
use std::ops::Range;

struct Change {
    before: Range<i32>,
    after: Range<i32>,
}

pub(super) fn apply(caption: &mut Caption, edits: Vec<(Range<usize>, &str)>) {
    if edits.is_empty() {
        return;
    }
    let mut output = String::with_capacity(caption.text.len());
    let mut changes = Vec::new();
    let (mut cursor, mut old, mut new) = (0, 0, 0);
    for (range, replacement) in edits {
        let prefix = &caption.text[cursor..range.start];
        output.push_str(prefix);
        output.push_str(replacement);
        cursor = range.end;
        if !caption.entities.is_empty() {
            let keep = prefix.encode_utf16().count() as i32;
            let start = old + keep;
            let dest = new + keep;
            old = start + caption.text[range].encode_utf16().count() as i32;
            new = dest + replacement.encode_utf16().count() as i32;
            changes.push(Change {
                before: start..old,
                after: dest..new,
            });
        }
    }
    output.push_str(&caption.text[cursor..]);
    caption.text = output;

    // A replacement entirely inside a style inherits it. A style ending or
    // starting inside a replaced region only keeps its untouched portion.
    let map = |p: i32, start: bool| {
        let n = changes.partition_point(|edit| edit.before.start < p);
        if n == 0 {
            return p;
        }
        let last = &changes[n - 1];
        if p >= last.before.end {
            last.after.end + (p - last.before.end)
        } else if start {
            last.after.end
        } else {
            last.after.start
        }
    };
    caption.entities.retain_mut(|e| {
        let end = map(e.offset + e.length, false);
        e.offset = map(e.offset, true);
        e.length = end - e.offset;
        e.length > 0
    });
}
