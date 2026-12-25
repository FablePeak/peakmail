//! Which messages of the conversation in the reader are open, and which are
//! folded to a line.
//!
//! A conversation opens with what there is to read: its last message, the
//! ones not read yet, and the one it was opened for. The rest has been read,
//! and is a line each until it is pressed.

use std::collections::HashSet;

use peakmail_core::MessageId;

#[derive(Default)]
pub(crate) struct ThreadFolds {
    /// Every message of the conversation these are the folds of.
    known: HashSet<MessageId>,
    open: HashSet<MessageId>,
}

impl ThreadFolds {
    /// Takes the messages of a conversation, oldest first, each with whether
    /// it is unread. One that is shown already keeps its folds, and only what
    /// came to it since is opened. Returns whether it is another one.
    pub(crate) fn show(
        &mut self,
        messages: impl Iterator<Item = (MessageId, bool)>,
        wanted: Option<MessageId>,
    ) -> bool {
        let messages: Vec<_> = messages.collect();
        let same = messages.iter().any(|(id, _)| self.known.contains(id));
        if !same {
            self.known.clear();
            self.open.clear();
        }
        let last = messages.last().map(|(id, _)| *id);
        for (id, unread) in messages {
            let new = self.known.insert(id);
            if wanted == Some(id) || new && (unread || same || last == Some(id)) {
                self.open.insert(id);
            }
        }
        !same
    }

    pub(crate) fn is_open(&self, id: MessageId) -> bool {
        // One it has not been told of is not one that was folded.
        self.open.contains(&id) || !self.known.contains(&id)
    }

    pub(crate) fn toggle(&mut self, id: MessageId) {
        if !self.open.remove(&id) {
            self.open.insert(id);
        }
    }

    pub(crate) fn all_open(&self) -> bool {
        self.open.len() >= self.known.len()
    }

    /// Opens every message, or folds all but `last`.
    pub(crate) fn set_all(&mut self, open: bool, last: Option<MessageId>) {
        self.open = if open { self.known.clone() } else { last.into_iter().collect() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(messages: &[(i64, bool)]) -> impl Iterator<Item = (MessageId, bool)> {
        messages.iter().map(|(id, unread)| (MessageId(*id), *unread))
    }

    fn open(folds: &ThreadFolds, ids: std::ops::RangeInclusive<i64>) -> Vec<i64> {
        ids.filter(|id| folds.is_open(MessageId(*id))).collect()
    }

    #[test]
    fn a_conversation_opens_on_its_last_and_its_unread() {
        let mut folds = ThreadFolds::default();
        assert!(folds.show(of(&[(1, false), (2, true), (3, false), (4, false)]), None));
        assert_eq!(open(&folds, 1..=4), [2, 4]);
    }

    #[test]
    fn the_message_it_was_opened_for_is_open() {
        let mut folds = ThreadFolds::default();
        folds.show(of(&[(1, false), (2, false), (3, false)]), Some(MessageId(1)));
        assert_eq!(open(&folds, 1..=3), [1, 3]);
        // Also where the conversation was up already.
        folds.show(of(&[(1, false), (2, false), (3, false)]), Some(MessageId(2)));
        assert_eq!(open(&folds, 1..=3), [1, 2, 3]);
    }

    #[test]
    fn a_reply_that_comes_in_leaves_the_folds_as_they_were() {
        let mut folds = ThreadFolds::default();
        folds.show(of(&[(1, false), (2, false)]), None);
        folds.toggle(MessageId(1));
        folds.toggle(MessageId(2));
        assert!(!folds.show(of(&[(1, false), (2, false), (3, false)]), None));
        assert_eq!(open(&folds, 1..=3), [1, 3]);
    }

    #[test]
    fn another_conversation_starts_over() {
        let mut folds = ThreadFolds::default();
        folds.show(of(&[(1, false), (2, false)]), None);
        folds.toggle(MessageId(1));
        assert!(folds.show(of(&[(8, false), (9, false)]), None));
        assert!(folds.show(of(&[(1, false), (2, false)]), None));
        assert_eq!(open(&folds, 1..=2), [2]);
    }

    #[test]
    fn all_of_them_open_and_fold() {
        let mut folds = ThreadFolds::default();
        folds.show(of(&[(1, false), (2, false), (3, false)]), None);
        assert!(!folds.all_open());
        folds.set_all(true, Some(MessageId(3)));
        assert!(folds.all_open());
        folds.set_all(false, Some(MessageId(3)));
        assert_eq!(open(&folds, 1..=3), [3]);
    }
}
