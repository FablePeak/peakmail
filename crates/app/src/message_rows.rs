//! The list query builds both lookups on its worker. A redraw shares the
//! key vector with NSH. Bulk actions look up the selected messages by id.
use std::collections::HashMap;
use std::ops::Index;
use std::sync::Arc;

use peakmail_core::{Envelope, MessageId, ThreadId};

/// A selection uses the same key set as the index. Only the index reads
/// positions. Select All shares it until either side is edited.
pub(crate) type Marks = Arc<HashMap<MessageId, usize>>;

#[derive(Clone, Copy, Default)]
pub(crate) struct SelectionSummary {
    pub rows: usize,
    pub messages: usize,
    pub oldest: i64,
    pub newest: i64,
}

impl SelectionSummary {
    pub fn include(&mut self, e: &Envelope) {
        if self.rows == 0 || e.date < self.oldest {
            self.oldest = e.date;
        }
        if self.rows == 0 || e.date > self.newest {
            self.newest = e.date;
        }
        self.rows += 1;
        self.messages += e.message_count();
    }
}

#[derive(Default)]
pub(crate) struct MessageRows {
    rows: Vec<Envelope>,
    keys: Arc<Vec<MessageId>>,
    positions: Marks,
    summary: Option<SelectionSummary>,
    reversed: bool,
}

impl From<Vec<Envelope>> for MessageRows {
    fn from(rows: Vec<Envelope>) -> Self {
        let mut positions = HashMap::with_capacity(rows.len());
        let mut keys = Vec::with_capacity(rows.len());
        let mut summary = SelectionSummary::default();
        for (i, row) in rows.iter().enumerate() {
            keys.push(row.id);
            summary.include(row);
            positions.insert(row.id, i);
        }
        Self {
            rows,
            keys: Arc::new(keys),
            positions: Arc::new(positions),
            summary: Some(summary),
            reversed: false,
        }
    }
}

// A reversal is its own inverse. Use the same translation for both
// display -> storage and storage -> display. The caller checks bounds.
fn translate(i: usize, len: usize, reversed: bool) -> usize {
    if reversed { len - 1 - i } else { i }
}

impl Index<usize> for MessageRows {
    type Output = Envelope;
    fn index(&self, i: usize) -> &Envelope {
        self.get(i).expect("message row index out of bounds")
    }
}

impl MessageRows {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<&Envelope> {
        (i < self.len()).then(|| &self.rows[translate(i, self.len(), self.reversed)])
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Envelope> {
        (0..self.len()).map(|i| &self[i])
    }

    /// Order does not matter for marking many rows read.
    pub fn mark_read(&mut self, included: impl Fn(&Envelope) -> bool) {
        for e in self.rows.iter_mut().filter(|e| included(e)) {
            e.flags = e.flags.with(peakmail_core::Flags::SEEN, true);
            if let Some(group) = &mut e.group {
                group.unread = 0;
            }
        }
    }

    /// Each NSH binding sees an immutable snapshot, even if the live list
    /// was sorted or shortened while the previous cells are being recycled.
    pub fn key_at(&self) -> impl Fn(usize) -> u64 + use<> {
        let keys = self.keys.clone();
        let reversed = self.reversed;
        move |i| {
            if i >= keys.len() {
                return i as u64;
            }
            keys[translate(i, keys.len(), reversed)].0 as u64
        }
    }

    pub fn position_of(&self, id: MessageId) -> Option<usize> {
        self.positions.get(&id).map(|&i| translate(i, self.len(), self.reversed))
    }

    pub fn by_id(&self, id: MessageId) -> Option<&Envelope> {
        self.positions.get(&id).map(|&i| &self.rows[i])
    }

    pub fn by_id_mut(&mut self, id: MessageId) -> Option<&mut Envelope> {
        self.positions.get(&id).map(|&i| &mut self.rows[i])
    }

    pub fn set_mailbox(&mut self, index: usize, mailbox: peakmail_core::MailboxId) {
        let i = translate(index, self.len(), self.reversed);
        self.rows[i].mailbox_id = mailbox;
    }

    pub fn reverse(&mut self) {
        self.reversed = !self.reversed;
    }

    pub fn all_marks(&self) -> Marks {
        self.positions.clone()
    }

    pub fn summary_for(&self, marks: &Marks) -> Option<SelectionSummary> {
        if Arc::ptr_eq(marks, &self.positions) { self.summary } else { None }
    }

    /// The old display position of the first removed row, regardless of id order.
    pub fn remove(&mut self, ids: &[MessageId]) -> Option<(usize, Vec<Envelope>)> {
        let len = self.len();
        let mut first = len;
        let mut cursor = None;
        let positions = Arc::make_mut(&mut self.positions);
        for id in ids {
            if let Some(i) = positions.remove(id) {
                first = first.min(i);
                cursor = Some(cursor.unwrap_or(len).min(translate(i, len, self.reversed)));
            }
        }
        let cursor = cursor?;
        self.summary = None;
        if positions.is_empty() {
            return Some((cursor, std::mem::take(self).rows));
        }
        // Copy just the unchanged prefix if NSH still has the previous
        // snapshot. The suffix is written once as the rows are compacted.
        let mut keys = Vec::with_capacity(positions.len());
        keys.extend_from_slice(&self.keys[..first]);
        let mut removed = Vec::with_capacity(len - positions.len());
        removed.extend(self.rows.extract_if(first.., |row| {
            let Some(position) = positions.get_mut(&row.id) else { return true };
            *position = keys.len();
            keys.push(row.id);
            false
        }));
        self.keys = Arc::new(keys);
        Some((cursor, removed))
    }

    /// Puts rows back among the others by their date, newest first as stored.
    /// Those already here are left as they are.
    pub fn put_back(&mut self, rows: Vec<Envelope>) {
        let reversed = self.reversed;
        let mut all = std::mem::take(&mut self.rows);
        for row in rows {
            if !self.positions.contains_key(&row.id) {
                all.insert(all.partition_point(|other| other.date > row.date), row);
            }
        }
        *self = Self::from(all);
        self.reversed = reversed;
    }

    /// Brings the rows up to date: those of `threads` go, and `fresh` come,
    /// which are newest first. Only for a list that runs that way.
    pub fn patch(&mut self, threads: &[ThreadId], fresh: Vec<Envelope>) {
        debug_assert!(!self.reversed);
        if threads.is_empty() {
            return;
        }
        let mut threads = threads.to_vec();
        threads.sort_unstable();
        let goes = |row: &Envelope| threads.binary_search(&row.thread_id).is_ok();
        // Read, or flagged: the same rows in the same places.
        let going = self.rows.iter().filter(|row| goes(row)).count();
        let stays = |row: &Envelope| self.by_id(row.id).is_some_and(|old| old.date == row.date);
        if going == fresh.len() && fresh.iter().all(stays) {
            for row in fresh {
                let at = self.positions[&row.id];
                self.rows[at] = row;
            }
            self.summary = None;
            return;
        }
        let old = std::mem::take(&mut self.rows);
        let mut all = Vec::with_capacity(old.len() - going + fresh.len());
        let mut fresh = fresh.into_iter().peekable();
        for row in old {
            if goes(&row) {
                continue;
            }
            while let Some(new) = fresh.next_if(|new| new.date >= row.date) {
                all.push(new);
            }
            all.push(row);
        }
        all.extend(fresh);
        *self = Self::from(all);
    }

    /// Keep list order, including when stale marks are outside the filter.
    pub fn ordered_marks(&self, marks: &Marks) -> Arc<Vec<MessageId>> {
        if Arc::ptr_eq(marks, &self.positions) {
            if !self.reversed {
                return self.keys.clone();
            }
            return Arc::new(self.keys.iter().rev().copied().collect());
        }
        if marks.len().saturating_mul(16) < self.len() {
            let mut indices: Vec<_> = marks.keys().filter_map(|&id| self.position_of(id)).collect();
            indices.sort_unstable();
            return Arc::new(indices.into_iter().map(|i| self[i].id).collect());
        }
        Arc::new(self.iter().map(|row| row.id).filter(|id| marks.contains_key(id)).collect())
    }
}
