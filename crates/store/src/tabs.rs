//! The tabs Gmail sorts an inbox into: Primary, Promotions, Social, Updates
//! and Forums.
//!
//! IMAP says nothing of them. No folder stands for one, and none is among a
//! message's labels; all there is is a search that takes Gmail's own words,
//! `category:promotions` among them. So the sync asks which messages each tab
//! holds, and it is kept here in `messages.category`: the tab's number, or
//! NULL for a message nobody has asked about yet. Until then it is in Primary,
//! where it will not be overlooked.

use anyhow::Result;
use peakmail_core::{Flags, InboxTab, MailboxId, MessageId, TabCount};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::{Inner, Store};

/// The column, and the indexes over it.
///
/// `IFNULL(category, 0)` is spelled the same here and in [`only`]: SQLite
/// uses an index over an expression for that very expression.
pub(crate) fn migrate(inner: &Inner) -> Result<()> {
    if !inner.has_column("messages", "category")? {
        inner.conn.execute("ALTER TABLE messages ADD COLUMN category INTEGER", [])?;
    }
    inner.conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_tab
             ON messages(mailbox_id, IFNULL(category, 0), date_ts DESC);
         CREATE INDEX IF NOT EXISTS idx_messages_untabbed
             ON messages(mailbox_id, uid) WHERE category IS NULL AND uid IS NOT NULL;

         -- With the tab, so that the counts of every folder and every tab are
         -- read from this alone.
         DROP INDEX IF EXISTS idx_messages_mailbox_flags;
         CREATE INDEX idx_messages_mailbox_flags ON messages(mailbox_id, category, flags);

         -- With the date, by which a reply without reply headers is matched
         -- to what it answers, so that starting to thread reads only this.
         DROP INDEX IF EXISTS idx_messages_threading;
         CREATE INDEX idx_messages_threading
             ON messages(rfc_message_id, norm_subject, thread_id, date_ts);

         PRAGMA user_version = 28;",
    )?;
    Ok(())
}

/// The clause that keeps a query to one tab. `alias` is the table's, with its
/// dot, or empty.
///
/// What has a star is in the first as well as in its own, wherever Gmail sorted
/// it. That can be turned off there, which IMAP says nothing of; it is on unless
/// somebody did.
pub(crate) fn only(tab: InboxTab, alias: &str) -> String {
    match tab {
        InboxTab::Primary => format!(" AND {}", in_primary(alias)),
        _ => format!(" AND IFNULL({alias}category, 0) = {}", tab.index()),
    }
}

/// Spelled the same as in `idx_messages_primary`, which is used for that.
pub(crate) fn in_primary(alias: &str) -> String {
    format!("(IFNULL({alias}category, 0) = 0 OR {alias}flags & {} != 0)", Flags::FLAGGED)
}

/// What each tab of an inbox holds. None for one that is not sorted into any.
pub(crate) fn counts(
    conn: &Connection,
    mailbox: MailboxId,
) -> Result<Option<[TabCount; InboxTab::ALL.len()]>> {
    let mut stmt = conn.prepare_cached(
        "SELECT category, COUNT(*), SUM(flags & ?2 = 0), SUM(flags & ?3 != 0), SUM(flags & (?2 | ?3) = ?3)
         FROM messages WHERE mailbox_id = ?1 GROUP BY category",
    )?;
    let mut rows = stmt.query(params![mailbox.0, Flags::SEEN, Flags::FLAGGED])?;
    let mut tabs = [TabCount::default(); InboxTab::ALL.len()];
    let mut sorted = false;
    while let Some(row) = rows.next()? {
        let category: Option<u8> = row.get(0)?;
        sorted |= category.is_some();
        let Some(tab) = tabs.get_mut(usize::from(category.unwrap_or(0))) else { continue };
        tab.total += row.get::<_, u32>(1)?;
        tab.unread += row.get::<_, u32>(2)?;
        if category.unwrap_or(0) != 0 {
            tabs[InboxTab::Primary.index()].arrive(row.get(3)?, row.get(4)?);
        }
    }
    Ok(sorted.then_some(tabs))
}

impl Store {
    /// The tab a message of an inbox is in, as far as it is known.
    pub fn tab_of(&self, message: MessageId) -> Result<Option<InboxTab>> {
        let this = self.lock();
        let category: Option<Option<usize>> = this
            .conn
            .prepare_cached("SELECT category FROM messages WHERE id = ?1")?
            .query_row([message.0], |row| Ok(row.get::<_, Option<u8>>(0)?.map(usize::from)))
            .optional()?;
        Ok(category.map(|category| {
            InboxTab::ALL.get(category.unwrap_or(0)).copied().unwrap_or(InboxTab::Primary)
        }))
    }

    /// The lowest and highest UID among the messages of an inbox that nobody
    /// has asked the tab of. None when there are none, or it is no inbox.
    pub fn untabbed(&self, mailbox: MailboxId) -> Result<Option<(u32, u32)>> {
        let this = self.lock();
        let span: (Option<u32>, Option<u32>) = this
            .conn
            .prepare_cached(
                "SELECT MIN(uid), MAX(uid) FROM messages
                 WHERE mailbox_id = ?1 AND category IS NULL AND uid IS NOT NULL
                   AND EXISTS (SELECT 1 FROM mailboxes WHERE id = ?1 AND role = 'inbox')",
            )?
            .query_row([mailbox.0], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(span.0.zip(span.1))
    }

    /// Takes the server's word for which tab the messages between two UIDs are
    /// in. `found` has the UIDs of every tab but Primary, which is where the
    /// rest are.
    ///
    /// Returns how many messages show in another tab than before.
    pub fn put_in_tabs(
        &self,
        mailbox: MailboxId,
        (low, high): (u32, u32),
        found: &[(InboxTab, Vec<u32>)],
    ) -> Result<usize> {
        let mut tab_of = std::collections::HashMap::new();
        for (tab, uids) in found {
            tab_of.extend(uids.iter().map(|&uid| (uid, tab.index() as i64)));
        }
        let mut this = self.lock();
        let tx = this.conn.transaction()?;
        let held: Vec<(i64, u32, Option<i64>)> = tx
            .prepare_cached(
                "SELECT id, uid, category FROM messages WHERE mailbox_id = ?1 AND uid BETWEEN ?2 AND ?3",
            )?
            .query_map(params![mailbox.0, low, high], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let mut moved = 0;
        {
            let mut update = tx.prepare_cached("UPDATE messages SET category = ?2 WHERE id = ?1")?;
            for (id, uid, was) in held {
                let now = tab_of.get(&uid).copied().unwrap_or(0);
                if was != Some(now) {
                    update.execute(params![id, now])?;
                    moved += usize::from(was.unwrap_or(0) != now);
                }
            }
        }
        tx.commit()?;
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::*;
    use crate::{MailboxRole, Query, Scope};

    fn listed(store: &Store, inbox: MailboxId, tab: InboxTab, only: Query) -> Vec<String> {
        let query = Query::In(tab, Box::new(only));
        let rows = store.conversations(Scope::Mailbox(inbox), &query, 100).unwrap();
        let page = store.conversations_page(Scope::Mailbox(inbox), &query, 100).unwrap();
        assert_eq!(page.iter().map(|m| m.id).collect::<Vec<_>>(), rows.iter().map(|m| m.id).collect::<Vec<_>>());
        rows.into_iter().map(|m| m.subject).collect()
    }

    #[test]
    fn an_inbox_is_sorted_once_the_server_was_asked() {
        let (store, inbox, account) = store_with_mailbox();
        let mail = [1, 2, 3].map(|uid| {
            let mut mail = message(inbox, account, uid, &format!("Letter {uid}"));
            mail.gm_msgid = Some(uid.into());
            mail
        });
        store.ingest(&mail).unwrap();
        assert_eq!(store.mailboxes().unwrap()[0].tabs, None);
        assert_eq!(store.untabbed(inbox).unwrap(), Some((1, 3)));
        assert_eq!(listed(&store, inbox, InboxTab::Primary, Query::All).len(), 3, "nothing is hidden meanwhile");

        let found = [(InboxTab::Promotions, vec![2]), (InboxTab::Updates, vec![3, 99])];
        assert_eq!(store.put_in_tabs(inbox, (1, 3), &found).unwrap(), 2);
        assert_eq!(store.untabbed(inbox).unwrap(), None);
        assert_eq!(listed(&store, inbox, InboxTab::Primary, Query::All), ["Letter 1"]);
        assert_eq!(listed(&store, inbox, InboxTab::Promotions, Query::Unread), ["Letter 2"]);
        assert!(listed(&store, inbox, InboxTab::Forums, Query::All).is_empty());

        let folder = &store.mailboxes().unwrap()[0];
        assert_eq!((folder.unread, folder.waiting()), (3, 1));
        assert_eq!(folder.tabs.unwrap().map(|tab| tab.total), [1, 1, 0, 1, 0]);

        // The same answer again changes nothing, and another moves one back.
        assert_eq!(store.put_in_tabs(inbox, (1, 3), &found).unwrap(), 0);
        assert_eq!(store.put_in_tabs(inbox, (1, 3), &found[..1]).unwrap(), 1);
        assert_eq!(listed(&store, inbox, InboxTab::Primary, Query::All).len(), 2);
    }

    #[test]
    fn what_has_a_star_is_in_the_first_tab_as_well() {
        let (store, inbox, account) = store_with_mailbox();
        let mail = [1, 2, 3].map(|uid| {
            let mut mail = message(inbox, account, uid, &format!("Letter {uid}"));
            mail.gm_msgid = Some(uid.into());
            mail
        });
        store.ingest(&mail).unwrap();
        store.put_in_tabs(inbox, (1, 3), &[(InboxTab::Updates, vec![2, 3])]).unwrap();
        let updates = Query::In(InboxTab::Updates, Box::new(Query::All));
        let row = store.envelopes(Scope::Mailbox(inbox), &updates, 9).unwrap().remove(0);
        store.set_flags(row.id, row.flags.with(Flags::FLAGGED, true)).unwrap();

        assert_eq!(listed(&store, inbox, InboxTab::Primary, Query::All).len(), 2);
        assert_eq!(listed(&store, inbox, InboxTab::Updates, Query::All).len(), 2);
        let tabs = store.mailboxes().unwrap()[0].tabs.unwrap();
        let count = |tab: InboxTab| (tabs[tab.index()].total, tabs[tab.index()].unread, tabs[tab.index()].unread_threads);
        assert_eq!((count(InboxTab::Primary), count(InboxTab::Updates)), ((2, 2, 2), (2, 2, 2)));
    }

    #[test]
    fn only_what_was_asked_about_is_taken_for_sorted() {
        let (store, inbox, account) = store_with_mailbox();
        let archive = store.upsert_mailbox(account, "Archive", MailboxRole::Archive).unwrap();
        let mail = [1, 2, 3].map(|uid| message(inbox, account, uid, &format!("Letter {uid}")));
        store.ingest(&mail).unwrap();
        store.ingest(&[message(archive, account, 1, "Filed")]).unwrap();
        store.put_in_tabs(inbox, (3, 3), &[]).unwrap();
        assert_eq!(store.untabbed(inbox).unwrap(), Some((1, 2)));
        assert_eq!(store.untabbed(archive).unwrap(), None, "only an inbox has tabs");
    }

    #[test]
    fn a_tab_marked_read_leaves_the_others_as_they_are() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[1, 2].map(|uid| message(inbox, account, uid, &format!("Letter {uid}")))).unwrap();
        store.put_in_tabs(inbox, (1, 2), &[(InboxTab::Social, vec![2])]).unwrap();
        assert_eq!(store.mark_all_read(Scope::Mailbox(inbox), Some(InboxTab::Social)).unwrap(), 1);
        let tabs = store.mailboxes().unwrap()[0].tabs.unwrap();
        assert_eq!(tabs[InboxTab::Primary.index()].unread, 1);
        assert_eq!(tabs[InboxTab::Social.index()].unread, 0);
        let owed: i64 = store.lock().conn.query_row("SELECT count(*) FROM outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(owed, 1, "and the server is told of no other");
    }

    #[test]
    fn a_message_that_changes_tabs_is_a_change_to_the_list() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[message(inbox, account, 1, "Letter")]).unwrap();
        store.put_in_tabs(inbox, (1, 1), &[]).unwrap();
        let query = Query::In(InboxTab::Primary, Box::new(Query::All));
        let scope = Scope::Mailbox(inbox);
        let mark = store.mark_list().unwrap();
        store.put_in_tabs(inbox, (1, 1), &[(InboxTab::Forums, vec![1])]).unwrap();
        let changes = store.list_changes(scope, &query, true, mark, &Default::default()).unwrap().unwrap();
        assert_eq!((changes.threads.len(), changes.rows.len()), (1, 0), "gone from this one");
    }
}
