//! Conversation threading.
//!
//! A cut-down JWZ: messages are linked by `Message-ID` / `In-Reply-To` /
//! `References`, with a normalized-subject fallback for the very common case of
//! a client that replies without setting reply headers.
//!
//! The [`Threader`] is incremental — it is fed one message at a time in
//! whatever order they arrive and hands back the thread each belongs to,
//! merging two thread ids when a late-arriving message turns out to bridge
//! them. That matters because IMAP hands us messages newest-first, so a parent
//! routinely shows up after its children.

use crate::ThreadId;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

/// Strips reply and forward prefixes so `Re: Re: Fwd: Launch` and `Launch`
/// land in the same conversation.
pub fn normalize_subject(subject: &str) -> String {
    let mut s = subject.trim();

    loop {
        let lower = s.to_ascii_lowercase();
        let stripped = ["re:", "fwd:", "fw:", "aw:", "sv:", "vs:", "antw:"]
            .iter()
            .find_map(|p| lower.starts_with(p).then(|| s[p.len()..].trim_start()));

        // `Re[2]:` — Outlook and a few mailing list managers number their
        // replies rather than stacking prefixes.
        let stripped = stripped.or_else(|| {
            let rest = s.strip_prefix("Re[").or_else(|| s.strip_prefix("re["))?;
            let close = rest.find(']')?;
            rest[..close].parse::<u32>().ok()?;
            Some(rest[close + 1..].trim_start().strip_prefix(':')?.trim_start())
        });

        match stripped {
            Some(next) if next.len() < s.len() => s = next,
            _ => break,
        }
    }

    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Whether a subject says it is a reply or a forward, by one of the prefixes
/// `normalize_subject` strips.
fn is_reply_subject(subject: &str) -> bool {
    let lower = subject.trim().to_ascii_lowercase();
    ["re:", "re[", "fwd:", "fw:", "aw:", "sv:", "vs:", "antw:"].iter().any(|p| lower.starts_with(p))
}

fn short_date(date: i64) -> u32 {
    date.clamp(0, i64::from(u32::MAX)) as u32
}

/// Incrementally assigns messages to conversations.
///
/// Holds an entry for every message there is, for as long as mail is being
/// fetched, so the ids and subjects are kept as 64-bit hashes: spelled out,
/// a hundred thousand messages of them are 16 MB in 165,000 small pieces.
/// Two of a million different ones share a hash once in 37 million mailboxes,
/// and the hash is keyed anew each session, so nobody can write to one.
#[derive(Default)]
pub struct Threader {
    /// `Message-ID` -> thread. Also holds ids seen only as a reference, so a
    /// parent that has not arrived yet still anchors its children together.
    by_message_id: HashMap<u64, ThreadId>,
    /// Normalized subject -> the newest message that carries it.
    by_subject: HashMap<u64, Titled>,
    hasher: RandomState,
    /// Union-find parent pointers, so merging two threads stays O(~1) and we
    /// never have to rewrite ids we already handed out. Only of the threads
    /// that were merged into another: the rest are their own roots.
    parent: HashMap<i64, i64>,
    /// The threads merged into another since these were last asked for.
    merged: Vec<ThreadId>,
    next_id: i64,
}

/// The newest message with some subject, as far as matching by subject goes.
#[derive(Clone, Copy)]
struct Titled {
    thread: ThreadId,
    /// Seconds since 1970, in 32 bits to keep a hundred thousand of these small.
    date: u32,
    /// A reply without reply headers whose original has not been seen. Mail is
    /// fetched newest first, so the original usually comes after it.
    waiting: bool,
}

/// The headers threading needs. Borrowed, so callers can feed parsed messages
/// without allocating.
pub struct ThreadKeys<'a> {
    pub message_id: Option<&'a str>,
    pub in_reply_to: Option<&'a str>,
    pub references: &'a [&'a str],
    pub subject: &'a str,
    /// When it was sent, in seconds since 1970.
    pub date: i64,
}

impl Threader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds the threader from messages already in the store, so a second run
    /// against the same database keeps existing conversations intact.
    pub fn seed(&mut self, message_id: &str, thread: ThreadId) {
        self.next_id = self.next_id.max(thread.0 + 1);
        if !message_id.is_empty() {
            self.by_message_id.insert(self.key(message_id), thread);
        }
    }

    pub fn seed_subject(&mut self, normalized: &str, date: i64, thread: ThreadId) {
        if !normalized.is_empty() {
            let subject = self.key(normalized);
            self.note_subject(subject, Titled { thread, date: short_date(date), waiting: false });
        }
    }

    /// Keeps the newest message for each subject: a reply is to one of the
    /// last ones with that title, not to the first there ever was.
    fn note_subject(&mut self, subject: u64, new: Titled) {
        let held = self.by_subject.entry(subject).or_insert(new);
        if new.date > held.date {
            *held = new;
        }
    }

    /// What an id or a subject is filed under.
    fn key(&self, text: &str) -> u64 {
        self.hasher.hash_one(text)
    }

    /// Returns the conversation this message belongs to, creating or merging
    /// threads as needed.
    pub fn assign(&mut self, keys: ThreadKeys<'_>) -> ThreadId {
        // Every id this message links to should end up in one thread.
        let linked: Vec<u64> = (keys.in_reply_to.iter().chain(keys.references))
            .filter(|s| !s.is_empty())
            .map(|s| self.key(s))
            .collect();
        let own = keys.message_id.filter(|s| !s.is_empty()).map(|s| self.key(s));

        let known: Vec<ThreadId> = linked
            .iter()
            .filter_map(|id| self.by_message_id.get(id).copied())
            .collect();
        let mut thread = known.into_iter().reduce(|a, b| self.union(a, b));

        // A message we have already seen — as a real message or as a dangling
        // reference from one of its children — keeps its thread.
        if let Some(existing) = own.and_then(|own| self.by_message_id.get(&own).copied())
        {
            thread = Some(match thread {
                Some(t) => self.union(t, existing),
                None => existing,
            });
        }

        let normalized = normalize_subject(keys.subject);
        let subject = (!normalized.is_empty()).then(|| self.key(&normalized));

        // Subject fallback, but only between a reply that carries no reply
        // headers and what it can be a reply to: the last message before it
        // with that title. Two that merely share a title are two
        // conversations, such as the notices a service sends every day under
        // the same one.
        let date = short_date(keys.date);
        let bare_reply = linked.is_empty() && is_reply_subject(keys.subject);
        let mut waiting = false;
        if thread.is_none()
            && linked.is_empty()
            && let Some(subject) = subject
        {
            let titled = self.by_subject.get_mut(&subject);
            waiting = bare_reply && titled.as_ref().is_none_or(|titled| titled.waiting);
            thread = match titled {
                Some(titled) if bare_reply && (titled.date <= date || titled.waiting) => Some(titled.thread),
                // The original of a reply that came first. The next older one
                // with the title is not.
                Some(titled) if !bare_reply && titled.waiting && titled.date >= date => {
                    titled.waiting = false;
                    Some(titled.thread)
                }
                _ => None,
            };
        }

        let thread = match thread {
            Some(t) => self.find(t),
            None => self.fresh(),
        };

        if let Some(subject) = subject {
            self.note_subject(subject, Titled { thread, date, waiting });
        }
        for id in linked {
            self.by_message_id.entry(id).or_insert(thread);
        }
        if let Some(own) = own {
            self.by_message_id.insert(own, thread);
        }

        thread
    }

    /// A number no conversation has.
    pub fn fresh(&mut self) -> ThreadId {
        let id = self.next_id;
        self.next_id += 1;
        ThreadId(id)
    }

    /// Keeps [`Threader::fresh`] above every number up to `taken`, which
    /// something else gave out.
    pub fn skip_to(&mut self, taken: ThreadId) {
        self.next_id = self.next_id.max(taken.0 + 1);
    }

    /// Union-find root, with path compression.
    fn find(&mut self, thread: ThreadId) -> ThreadId {
        let mut root = thread.0;
        while let Some(&up) = self.parent.get(&root)
            && up != root
        {
            root = up;
        }
        let mut cursor = thread.0;
        while let Some(&up) = self.parent.get(&cursor)
            && up != cursor
        {
            self.parent.insert(cursor, root);
            cursor = up;
        }
        ThreadId(root)
    }

    fn union(&mut self, a: ThreadId, b: ThreadId) -> ThreadId {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return ra;
        }
        // Keep the lower id as the root: it is the older conversation, which
        // makes thread ids stable across re-syncs.
        let (keep, drop) = if ra.0 <= rb.0 { (ra, rb) } else { (rb, ra) };
        self.parent.insert(drop.0, keep.0);
        self.merged.push(drop);
        keep
    }

    /// The threads merged into others since the last call, each with the one
    /// it is part of now. Messages filed under the first belong to the second.
    pub fn take_merged(&mut self) -> Vec<(ThreadId, ThreadId)> {
        std::mem::take(&mut self.merged).into_iter().map(|gone| (gone, self.find(gone))).collect()
    }

    /// Resolves a thread id handed out earlier to its current root. Callers
    /// that retained ids across a merge need this before writing them back.
    pub fn resolve(&mut self, thread: ThreadId) -> ThreadId {
        self.find(thread)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys<'a>(
        message_id: &'a str,
        in_reply_to: Option<&'a str>,
        references: &'a [&'a str],
        subject: &'a str,
    ) -> ThreadKeys<'a> {
        ThreadKeys { message_id: Some(message_id), in_reply_to, references, subject, date: 100 }
    }

    /// A message without reply headers, sent at `date`.
    fn bare<'a>(message_id: &'a str, subject: &'a str, date: i64) -> ThreadKeys<'a> {
        ThreadKeys { date, ..keys(message_id, None, &[], subject) }
    }

    #[test]
    fn reply_prefixes_are_stripped() {
        assert_eq!(normalize_subject("Re: Re: Fwd: Launch plan"), "launch plan");
        assert_eq!(normalize_subject("RE: Launch  plan "), "launch plan");
        assert_eq!(normalize_subject("Re[2]: Launch plan"), "launch plan");
        assert_eq!(normalize_subject("Regarding launch"), "regarding launch");
    }

    #[test]
    fn replies_join_their_parent() {
        let mut t = Threader::new();
        let a = t.assign(keys("<a>", None, &[], "Launch plan"));
        let b = t.assign(keys("<b>", Some("<a>"), &["<a>"], "Re: Launch plan"));
        assert_eq!(a, b);
    }

    #[test]
    fn a_parent_arriving_late_merges_its_children() {
        let mut t = Threader::new();
        // Children first, as IMAP delivers them, each referencing an unseen parent.
        let b = t.assign(keys("<b>", Some("<a>"), &["<a>"], "Re: Launch"));
        let c = t.assign(keys("<c>", Some("<a>"), &["<a>"], "Re: Launch"));
        assert_eq!(b, c, "siblings share a thread via their common reference");

        let a = t.assign(keys("<a>", None, &[], "Launch"));
        assert_eq!(t.resolve(a), t.resolve(b));
    }

    #[test]
    fn two_threads_merge_when_a_message_bridges_them() {
        let mut t = Threader::new();
        let a = t.assign(keys("<a>", None, &[], "Alpha"));
        let b = t.assign(keys("<b>", None, &[], "Beta"));
        assert_ne!(a, b);

        // A message referencing both roots pulls the conversations together.
        let c = t.assign(keys("<c>", Some("<a>"), &["<a>", "<b>"], "Re: Alpha"));
        assert_eq!(t.resolve(a), t.resolve(b));
        assert_eq!(t.resolve(c), t.resolve(a));
    }

    #[test]
    fn subject_fallback_only_applies_without_reply_headers() {
        let mut t = Threader::new();
        let a = t.assign(keys("<a>", None, &[], "Standup notes"));
        let b = t.assign(keys("<b>", None, &[], "Re: Standup notes"));
        assert_eq!(a, b, "a bare reply still finds its thread by subject");

        // This one names a parent we have never seen, so it is its own thread
        // rather than being swept into the subject bucket.
        let c = t.assign(keys("<c>", Some("<zz>"), &["<zz>"], "Re: Standup notes"));
        assert_ne!(t.resolve(c), t.resolve(a));
    }

    #[test]
    fn same_titled_notices_without_reply_headers_stay_apart() {
        // A service sending one notice a day: none is a reply, so none joins
        // the earlier ones by title.
        let mut t = Threader::new();
        let a = t.assign(keys("<a>", None, &[], "Lời nhắc cuối: Quyền truy cập Plus"));
        let b = t.assign(keys("<b>", None, &[], "Lời nhắc cuối: Quyền truy cập Plus"));
        assert_ne!(a, b);
    }

    #[test]
    fn a_bare_reply_joins_the_last_message_before_it_with_that_title() {
        let mut t = Threader::new();
        let january = t.assign(bare("<a>", "Invoice", 10));
        let march = t.assign(bare("<b>", "Invoice", 30));
        let may = t.assign(bare("<c>", "Invoice", 50));
        assert_eq!(t.assign(bare("<r>", "Re: Invoice", 60)), may);
        assert!(january != march && march != may);

        // Before all of them, there is nothing it can be a reply to.
        let mut t = Threader::new();
        let later = t.assign(bare("<a>", "Invoice", 50));
        assert_ne!(t.assign(bare("<r>", "Re: Invoice", 10)), later);
    }

    #[test]
    fn a_bare_reply_that_comes_first_waits_for_its_original_and_only_that() {
        let mut t = Threader::new();
        let second = t.assign(bare("<r2>", "Re: Invoice", 45));
        let first = t.assign(bare("<r1>", "Re: Invoice", 40));
        assert_eq!(first, second, "two replies to the same");
        let original = t.assign(bare("<b>", "Invoice", 30));
        assert_eq!(original, first);
        let older = t.assign(bare("<a>", "Invoice", 10));
        assert_ne!(older, original);
    }

    #[test]
    fn a_new_message_does_not_join_an_older_reply_with_its_title() {
        let mut t = Threader::new();
        let reply = t.assign(bare("<r>", "Re: Invoice", 10));
        assert_ne!(t.assign(bare("<a>", "Invoice", 20)), reply);
    }

    #[test]
    fn merged_threads_are_told_of_once() {
        let mut t = Threader::new();
        let a = t.assign(keys("<a>", None, &[], "Alpha"));
        let b = t.assign(keys("<b>", None, &[], "Beta"));
        assert!(t.take_merged().is_empty());
        t.assign(keys("<c>", Some("<a>"), &["<a>", "<b>"], "Re: Alpha"));
        assert_eq!(t.take_merged(), [(b, a)]);
        assert!(t.take_merged().is_empty());
    }

    #[test]
    fn unrelated_messages_stay_apart() {
        let mut t = Threader::new();
        let a = t.assign(keys("<a>", None, &[], "Invoice 41"));
        let b = t.assign(keys("<b>", None, &[], "Invoice 42"));
        assert_ne!(a, b);
    }

    #[test]
    fn seeding_preserves_ids_across_restarts() {
        let mut t = Threader::new();
        t.seed("<a>", ThreadId(7));
        let b = t.assign(keys("<b>", Some("<a>"), &["<a>"], "Re: Launch"));
        assert_eq!(b, ThreadId(7));
        // Fresh threads must not collide with the seeded id.
        assert_ne!(t.assign(keys("<c>", None, &[], "Other")), ThreadId(7));
    }
}
