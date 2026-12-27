//! A flat sequence on the wire, copy-on-write in bounded blocks in memory.
//! A task snapshot or a slow detail reader may outlive the next downloaded file.
//! Cloning only the block directory and edited blocks keeps that write local.
use super::args::atg_download::TgDownloadRecord as Record;
use serde::{
    de::{SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize, Serializer,
};
use std::{
    fmt,
    ops::{Index, IndexMut},
    sync::{Arc, OnceLock},
};

// Both persistent group sizes (32 and 128) divide this block exactly.
const BLOCK: usize = 128;
pub(super) const SQLITE_GROUP: usize = 32;

#[derive(Debug, Default, Clone)]
struct Block {
    rows: Vec<Record>,
    // These digests describe canonical JSON bytes, never database state.
    digests: [OnceLock<[u8; 32]>; BLOCK / SQLITE_GROUP],
}

impl Block {
    fn edit(block: &mut Arc<Self>) -> &mut Vec<Record> {
        let block = Arc::make_mut(block);
        for digest in &mut block.digests {
            digest.take();
        }
        &mut block.rows
    }
}

impl PartialEq for Block {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
    }
}
impl Eq for Block {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordHistory {
    blocks: Vec<Arc<Block>>,
    len: usize,
}

impl RecordHistory {
    pub(crate) fn with_capacity(len: usize) -> Self {
        Self {
            blocks: Vec::with_capacity(len.div_ceil(BLOCK)),
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Record> {
        self.blocks.iter().flat_map(|b| b.rows.iter())
    }

    pub(crate) fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Record> {
        self.blocks
            .iter_mut()
            .flat_map(|b| Block::edit(b).iter_mut())
    }

    pub fn get(&self, i: usize) -> Option<&Record> {
        self.blocks.get(i / BLOCK)?.rows.get(i % BLOCK)
    }

    pub(crate) fn get_mut(&mut self, i: usize) -> Option<&mut Record> {
        if i >= self.len {
            return None;
        }
        Some(&mut Block::edit(&mut self.blocks[i / BLOCK])[i % BLOCK])
    }

    pub(crate) fn push(&mut self, record: Record) {
        if self.len.is_multiple_of(BLOCK) {
            self.blocks.push(Arc::default());
        }
        Block::edit(self.blocks.last_mut().unwrap()).push(record);
        self.len += 1;
    }

    #[cfg(test)]
    pub(crate) fn truncate(&mut self, len: usize) {
        if len >= self.len {
            return;
        }
        self.blocks.truncate(len.div_ceil(BLOCK));
        if !len.is_multiple_of(BLOCK) {
            Block::edit(self.blocks.last_mut().unwrap()).truncate(len % BLOCK);
        }
        self.len = len;
    }

    pub(crate) fn reverse_from(&mut self, start: usize) {
        // Only the final page of an ascending history scan reverses its selection.
        for (left, right) in (start..self.len)
            .zip((start..self.len).rev())
            .take((self.len - start) / 2)
        {
            if left / BLOCK == right / BLOCK {
                Block::edit(&mut self.blocks[left / BLOCK]).swap(left % BLOCK, right % BLOCK);
            } else {
                let (before, after) = self.blocks.split_at_mut(right / BLOCK);
                std::mem::swap(
                    &mut Block::edit(&mut before[left / BLOCK])[left % BLOCK],
                    &mut Block::edit(&mut after[0])[right % BLOCK],
                );
            }
        }
    }

    pub(crate) fn chunks(&self, size: usize) -> impl Iterator<Item = &[Record]> {
        assert!(BLOCK.is_multiple_of(size));
        self.blocks
            .iter()
            .flat_map(move |block| block.rows.chunks(size))
    }

    pub(super) fn sqlite_groups(&self) -> impl Iterator<Item = (&[Record], &OnceLock<[u8; 32]>)> {
        self.blocks
            .iter()
            .flat_map(|block| block.rows.chunks(SQLITE_GROUP).zip(&block.digests))
    }

    pub(crate) fn chunk(&self, index: usize, size: usize) -> &[Record] {
        assert!(BLOCK.is_multiple_of(size));
        let offset = index * size;
        let block = &self.blocks[offset / BLOCK].rows;
        let start = offset % BLOCK;
        &block[start..(start + size).min(block.len())]
    }
}

impl Index<usize> for RecordHistory {
    type Output = Record;
    fn index(&self, i: usize) -> &Self::Output {
        self.get(i).expect("record index out of bounds")
    }
}
impl IndexMut<usize> for RecordHistory {
    fn index_mut(&mut self, i: usize) -> &mut Self::Output {
        self.get_mut(i).expect("record index out of bounds")
    }
}
impl Extend<Record> for RecordHistory {
    fn extend<I: IntoIterator<Item = Record>>(&mut self, records: I) {
        for record in records {
            self.push(record);
        }
    }
}
impl FromIterator<Record> for RecordHistory {
    fn from_iter<I: IntoIterator<Item = Record>>(records: I) -> Self {
        let iter = records.into_iter();
        let mut result = Self::with_capacity(iter.size_hint().0);
        result.extend(iter);
        result
    }
}
impl From<Vec<Record>> for RecordHistory {
    fn from(records: Vec<Record>) -> Self {
        records.into_iter().collect()
    }
}

impl Serialize for RecordHistory {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}
impl<'de> Deserialize<'de> for RecordHistory {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HistoryVisitor;
        impl<'de> Visitor<'de> for HistoryVisitor {
            type Value = RecordHistory;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an array of task records")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<RecordHistory, A::Error> {
                let mut records = RecordHistory::default();
                while let Some(record) = seq.next_element()? {
                    records.push(record);
                }
                Ok(records)
            }
        }
        deserializer.deserialize_seq(HistoryVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tg::download_persistence::tests::monitor_snapshot;

    #[test]
    fn edits_clone_only_the_touched_block_and_leave_old_digests_intact() {
        let mut history = Arc::unwrap_or_clone(monitor_snapshot(300).records);
        for (index, (_, hash)) in history.sqlite_groups().enumerate() {
            hash.set([index as u8; 32]).unwrap();
        }
        let snapshot = history.clone();
        history[129].caption = "new".into();
        assert!(Arc::ptr_eq(&snapshot.blocks[0], &history.blocks[0]));
        assert!(!Arc::ptr_eq(&snapshot.blocks[1], &history.blocks[1]));
        assert!(Arc::ptr_eq(&snapshot.blocks[2], &history.blocks[2]));
        assert_ne!(snapshot[129].caption, history[129].caption);
        assert!(snapshot.sqlite_groups().all(|(_, d)| d.get().is_some()));
        for (i, (_, d)) in history.sqlite_groups().enumerate() {
            assert_eq!(d.get().is_none(), (4..8).contains(&i));
        }
        history.reverse_from(18);
        assert!(history.sqlite_groups().all(|(_, d)| d.get().is_none()));
        let mut expected = snapshot.iter().cloned().collect::<Vec<_>>();
        expected[129].caption = "new".into();
        expected[18..].reverse();
        assert_eq!(
            serde_json::to_vec(&history).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        history.truncate(128);
        history.push(snapshot[253].clone());
        assert_eq!(history[128].message_id, snapshot[253].message_id);
        assert_eq!(snapshot.len(), 300);
    }
}
