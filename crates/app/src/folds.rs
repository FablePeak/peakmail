//! Date groups of the message list that are folded to their heading.
//!
//! A folded group stays in the list as one row, its first, drawn as the
//! heading alone; the rest of its rows are left out of what the virtual list
//! counts. Everything else in the app goes on naming a message by its place
//! in the whole list, and [`Folds`] translates between the two.

use std::ops::Range;

use crate::{
    clock::{local_offset, now_seconds},
    dates,
    ui::{Context, ScrollStrategy, panes},
    workspace::Workspace,
};

/// The folded groups as they lie in the list, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Folds {
    groups: Vec<Range<usize>>,
}

impl Folds {
    /// The runs of `labels` that `folded` names.
    fn new<'a>(labels: impl Iterator<Item = &'a str>, folded: impl Fn(&str) -> bool) -> Self {
        let mut groups: Vec<Range<usize>> = Vec::new();
        let mut last = None;
        for (index, label) in labels.enumerate() {
            if last == Some(label) {
                if let Some(group) = groups.last_mut().filter(|group| group.end == index) {
                    group.end += 1;
                }
            } else if folded(label) {
                groups.push(index..index + 1);
            }
            last = Some(label);
        }
        Self { groups }
    }

    /// How many of `len` rows the list shows.
    pub fn shown(&self, len: usize) -> usize {
        len - self.groups.iter().map(|group| group.len() - 1).sum::<usize>()
    }

    /// The message the list's row `row` is for.
    pub fn message(&self, row: usize) -> usize {
        let mut index = row;
        for group in &self.groups {
            if index <= group.start {
                break;
            }
            index += group.len() - 1;
        }
        index
    }

    /// The list's row for the message at `index`: its group's heading when
    /// that is folded.
    pub fn row(&self, index: usize) -> usize {
        let hidden: usize = self
            .groups
            .iter()
            .take_while(|group| group.start < index)
            .map(|group| index.min(group.end - 1) - group.start)
            .sum();
        index - hidden
    }

    /// The folded group the message at `index` is in.
    pub fn group(&self, index: usize) -> Option<&Range<usize>> {
        self.groups.iter().find(|group| group.contains(&index))
    }

    /// The nearest message from `index` on, going `down` or up, that is not
    /// folded away.
    fn next_open(&self, index: usize, len: usize, down: bool) -> Option<usize> {
        let mut index = index;
        while let Some(group) = self.group(index) {
            index = if down { group.end } else { group.start.checked_sub(1)? };
        }
        (index < len).then_some(index)
    }
}

/// The heading the message dated `date` is under.
pub(crate) fn heading(date: i64, now: i64) -> &'static str {
    dates::group(date, now, local_offset(date))
}

impl Workspace {
    /// Where the folded groups lie now. Worked out only when one is folded.
    pub(crate) fn folds(&self) -> Folds {
        if self.folded.is_empty() {
            return Folds::default();
        }
        let now = now_seconds();
        let key = (self.row_revision, now.div_euclid(3_600));
        if let Some((at, folds)) = &*self.fold_cache.borrow()
            && *at == key
        {
            return folds.clone();
        }
        let folds = Folds::new(self.envelopes.iter().map(|e| heading(e.date, now)), |label| {
            self.folded.contains(label)
        });
        *self.fold_cache.borrow_mut() = Some((key, folds.clone()));
        folds
    }

    /// Folds the group under `label` away, or brings it back.
    pub(crate) fn toggle_fold(&mut self, label: &'static str, cx: &mut Context<Self>) {
        if !self.folded.remove(label) {
            self.folded.insert(label);
        }
        self.row_revision += 1;
        cx.notify_panes(panes::LIST);
    }

    /// Brings back the group the message at `index` is in, so that it can be
    /// seen.
    pub(crate) fn unfold(&mut self, index: usize) {
        if self.folds().group(index).is_none() {
            return;
        }
        if let Some(envelope) = self.envelopes.get(index) {
            self.folded.remove(heading(envelope.date, now_seconds()));
            self.row_revision += 1;
        }
    }

    /// The message a step down or up from the cursor, past what is folded.
    pub(crate) fn step(&self, down: bool) -> usize {
        let next = if down { self.selected + 1 } else { self.selected.saturating_sub(1) };
        self.folds().next_open(next, self.envelopes.len(), down).unwrap_or(self.selected)
    }

    /// Scrolls the list to the message at `index`, bringing its group back.
    pub(crate) fn scroll_to_message(&mut self, index: usize, strategy: ScrollStrategy) {
        self.unfold(index);
        self.list_scroll.scroll_to_item(self.folds().row(index), strategy);
    }
}

#[cfg(test)]
mod tests {
    use super::Folds;

    /// Two of today, three of yesterday, two older.
    fn folds(folded: &[&str]) -> Folds {
        let labels = ["t", "t", "y", "y", "y", "o", "o"];
        Folds::new(labels.into_iter(), |label| folded.contains(&label))
    }

    #[test]
    fn nothing_folded_changes_nothing() {
        let folds = folds(&[]);
        assert_eq!(folds.shown(7), 7);
        assert!((0..7).all(|i| folds.message(i) == i && folds.row(i) == i));
    }

    #[test]
    fn a_folded_group_is_one_row() {
        let folds = folds(&["y"]);
        assert_eq!(folds.shown(7), 5);
        let shown: Vec<_> = (0..5).map(|row| folds.message(row)).collect();
        assert_eq!(shown, [0, 1, 2, 5, 6]);
        let rows: Vec<_> = (0..7).map(|index| folds.row(index)).collect();
        assert_eq!(rows, [0, 1, 2, 2, 2, 3, 4]);
    }

    #[test]
    fn neighbouring_groups_fold_apart() {
        let folds = folds(&["t", "y", "o"]);
        assert_eq!(folds.shown(7), 3);
        let shown: Vec<_> = (0..3).map(|row| folds.message(row)).collect();
        assert_eq!(shown, [0, 2, 5]);
        assert_eq!(folds.row(6), 2);
    }

    #[test]
    fn the_cursor_steps_over_what_is_folded() {
        let one = folds(&["y"]);
        assert_eq!(one.next_open(2, 7, true), Some(5));
        assert_eq!(one.next_open(4, 7, false), Some(1));
        let ends = folds(&["t", "o"]);
        assert_eq!(ends.next_open(5, 7, true), None);
        assert_eq!(ends.next_open(1, 7, false), None);
    }
}
