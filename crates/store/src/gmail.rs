//! Conversations as Gmail has them.
//!
//! Gmail puts messages together by rules of its own, and not only replies: a
//! service that sends the same notice twice in a day has them in one row, and
//! the one it sends next week in another. It says which conversation a message
//! is in (`X-GM-THRID`), so for a Gmail account that is asked and kept in
//! `messages.gm_thrid`, and [`peakmail_core::thread`] decides only until the
//! answer is here.
//!
//! What is unread is counted in conversations as well, as Gmail does it.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use peakmail_core::{Envelope, Flags, Group, InboxTab, Mailbox, MailboxId, ThreadId};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::{Inner, Store, display_name, drafts, previews, tabs};

/// A message as Gmail knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GmailMessage {
    pub uid: u32,
    /// `X-GM-MSGID`.
    pub message: u64,
    /// `X-GM-THRID`.
    pub thread: u64,
    /// When Gmail received it, in seconds since 1970. This is the date that it
    /// shows and sorts by, not the one the sender wrote.
    pub received: Option<i64>,
}

pub(crate) fn migrate(inner: &Inner) -> Result<()> {
    if !inner.has_column("messages", "gm_thrid")? {
        inner.conn.execute("ALTER TABLE messages ADD COLUMN gm_thrid INTEGER", [])?;
    }
    inner.conn.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS idx_messages_gm_thrid
             ON messages(account_id, gm_thrid) WHERE gm_thrid IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_messages_unthreaded
             ON messages(mailbox_id, uid) WHERE gm_thrid IS NULL AND uid IS NOT NULL;

         -- What the counts beside Gmail's folders are read from.
         CREATE INDEX IF NOT EXISTS idx_messages_waiting
             ON messages(mailbox_id, thread_id, IFNULL(category, 0), {primary})
             WHERE flags & {seen} = 0 AND gm_msgid IS NOT NULL;

         -- The first tab, which has more in it than what is sorted there.
         CREATE INDEX IF NOT EXISTS idx_messages_primary
             ON messages(mailbox_id, date_ts DESC) WHERE {primary};

         -- With what tells one message from a copy of it, so that the size of
         -- a conversation is read from this alone.
         DROP INDEX IF EXISTS idx_messages_thread;
         CREATE INDEX idx_messages_thread ON messages(thread_id, gm_msgid, mailbox_id, flags);",
        seen = Flags::SEEN,
        primary = tabs::in_primary(""),
    ))?;
    previews::start_over(&inner.conn)?;
    inner.conn.execute_batch("PRAGMA user_version = 29;")?;
    Ok(())
}

/// Says of each folder of a Gmail account, and of each tab, how many of its
/// conversations have something unread.
pub(crate) fn count_threads(conn: &Connection, mailboxes: &mut [Mailbox]) -> Result<()> {
    let mut on_gmail = conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE account_id = ?1 AND gm_msgid IS NOT NULL)",
    )?;
    let mut accounts: HashMap<i64, bool> = HashMap::new();
    let mut at: HashMap<i64, usize> = HashMap::new();
    for (index, mailbox) in mailboxes.iter_mut().enumerate() {
        let gmail = match accounts.get(&mailbox.account_id.0) {
            Some(&gmail) => gmail,
            None => {
                let gmail = on_gmail.query_row([mailbox.account_id.0], |r| r.get(0))?;
                accounts.insert(mailbox.account_id.0, gmail);
                gmail
            }
        };
        if gmail {
            mailbox.unread_threads = Some(0);
            at.insert(mailbox.id.0, index);
        }
    }
    if at.is_empty() {
        return Ok(());
    }

    // In the order of the index, so that a conversation's rows are together.
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT DISTINCT mailbox_id, thread_id, IFNULL(category, 0), {primary} FROM messages
         WHERE flags & {} = 0 AND gm_msgid IS NOT NULL
         ORDER BY mailbox_id, thread_id, IFNULL(category, 0), {primary}",
        Flags::SEEN,
        primary = tabs::in_primary(""),
    ))?;
    let mut rows = stmt.query([])?;
    let mut last = None;
    // The tabs the conversation at hand was counted in.
    let mut counted = [false; InboxTab::ALL.len()];
    while let Some(row) = rows.next()? {
        let (folder, thread, category) = (row.get(0)?, row.get::<_, i64>(1)?, usize::from(row.get::<_, u8>(2)?));
        let Some(mailbox) = at.get(&folder).map(|&index| &mut mailboxes[index]) else { continue };
        if last.replace((folder, thread)) != Some((folder, thread)) {
            *mailbox.unread_threads.get_or_insert(0) += 1;
            counted = Default::default();
        }
        let Some(tabs) = &mut mailbox.tabs else { continue };
        let first = row.get::<_, bool>(3)?.then_some(InboxTab::Primary.index());
        for tab in first.into_iter().chain([category]) {
            if let Some(counted) = counted.get_mut(tab)
                && !std::mem::replace(counted, true)
            {
                tabs[tab].unread_threads += 1;
            }
        }
    }
    Ok(())
}

/// Says of each conversation in a list how many messages it has in all, as far
/// as Gmail's messages go: the row stands for those the list is of.
pub(crate) fn count_whole(conn: &Connection, rows: &mut [Envelope]) -> Result<()> {
    /// From here on, reading of all conversations at once is the shorter way.
    const MANY: usize = 1_000;

    let gmail: bool = conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM messages WHERE gm_msgid IS NOT NULL)")?
        .query_row([], |r| r.get(0))?;
    if rows.is_empty() || !gmail {
        return Ok(());
    }
    // What `Store::thread` shows: each message once, and no drafts nor what was
    // thrown away.
    let from = format!(
        "FROM messages INDEXED BY idx_messages_thread
         WHERE gm_msgid IS NOT NULL AND flags & {draft} = 0
           AND mailbox_id NOT IN (SELECT id FROM mailboxes WHERE role IN ('trash', 'junk'))",
        draft = Flags::DRAFT,
    );
    let select =
        |only: &str| format!("SELECT thread_id, COUNT(DISTINCT gm_msgid) {from} {only} GROUP BY thread_id");
    // The few conversations with something half written in them, which its copy
    // in All Mail does not say it is.
    let mut being_written: HashMap<i64, u32> = HashMap::new();
    {
        let mut stmt = conn.prepare_cached(&format!("SELECT DISTINCT gm_msgid {from} AND thread_id = ?1"))?;
        for (thread, unsent) in drafts::unsent(conn)? {
            let all = stmt.query_map([thread], |r| r.get(0))?.collect::<Result<HashSet<i64>, _>>()?;
            being_written.insert(thread, all.intersection(&unsent).count() as u32);
        }
    }
    let say_whole = |row: &mut Envelope, whole: u32| {
        let unsent = being_written.get(&row.thread_id.0).copied().unwrap_or(0);
        say_whole(row, whole.saturating_sub(unsent));
    };
    if rows.len() < MANY {
        let mut stmt = conn.prepare_cached(&select("AND thread_id = ?1"))?;
        for row in rows {
            let whole = stmt.query_row([row.thread_id.0], |r| r.get(1)).optional()?;
            say_whole(row, whole.unwrap_or(0));
        }
        return Ok(());
    }
    let at: HashMap<i64, usize> = rows.iter().enumerate().map(|(index, row)| (row.thread_id.0, index)).collect();
    let mut stmt = conn.prepare_cached(&select(""))?;
    let mut counted = stmt.query([])?;
    while let Some(row) = counted.next()? {
        if let Some(&index) = at.get(&row.get(0)?) {
            say_whole(&mut rows[index], row.get(1)?);
        }
    }
    Ok(())
}

fn say_whole(row: &mut Envelope, whole: u32) {
    match &mut row.group {
        Some(group) => group.whole = whole,
        // The rest of it is somewhere else.
        None if whole > 1 => {
            row.group = Some(Group {
                ids: vec![row.id],
                unread: u32::from(!row.flags.is_seen()),
                whole,
                participants: vec![display_name(&row.from)],
            });
        }
        None => {}
    }
}

impl Store {
    /// The UIDs in a folder of a Gmail account whose conversation Gmail was
    /// not asked for yet. None of any other account.
    pub fn unthreaded(&self, mailbox: MailboxId) -> Result<Vec<u32>> {
        let this = self.lock();
        let mut stmt = this.conn.prepare_cached(
            "SELECT uid FROM messages
             WHERE mailbox_id = ?1 AND gm_thrid IS NULL AND uid IS NOT NULL
               AND EXISTS (SELECT 1 FROM messages WHERE gm_msgid IS NOT NULL
                           AND account_id = (SELECT account_id FROM mailboxes WHERE id = ?1))
             ORDER BY uid",
        )?;
        let uids = stmt.query_map([mailbox.0], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(uids)
    }

    /// Puts messages into the conversations Gmail says they are in, and at the
    /// time it received them. Returns how many were in another conversation.
    pub fn put_in_conversations(&self, mailbox: MailboxId, said: &[GmailMessage]) -> Result<usize> {
        let mut this = self.lock();
        let Inner { conn, threader, .. } = &mut *this;
        let tx = conn.unchecked_transaction()?;
        let mut moved = Vec::new();
        let last: i64 = tx.query_row("SELECT IFNULL(MAX(thread_id), 0) FROM messages", [], |r| r.get(0))?;
        let mut next = last + 1;
        if let Some(threader) = threader {
            threader.skip_to(ThreadId(last));
            next = threader.fresh().0;
        }
        {
            let mut find = tx.prepare_cached(
                "SELECT id, account_id, thread_id, rfc_message_id FROM messages WHERE mailbox_id = ?1 AND uid = ?2",
            )?;
            let mut held = tx.prepare_cached(
                "SELECT thread_id FROM messages WHERE account_id = ?1 AND gm_thrid = ?2 LIMIT 1",
            )?;
            // One of Gmail's conversations has the number already.
            let mut taken = tx.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE thread_id = ?1 AND gm_thrid IS NOT NULL)",
            )?;
            let mut update = tx.prepare_cached(
                "UPDATE messages SET gm_thrid = ?2, thread_id = ?3, gm_msgid = ?4,
                     date_ts = IFNULL(?5, date_ts) WHERE id = ?1",
            )?;
            for message in said {
                let row: Option<(i64, i64, i64, String)> = find
                    .query_row(params![mailbox.0, message.uid], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .optional()?;
                let Some((id, account, was, rfc_message_id)) = row else { continue };
                let theirs = message.thread as i64;
                let known: Option<i64> = held.query_row(params![account, theirs], |r| r.get(0)).optional()?;
                let thread = match known {
                    Some(thread) => thread,
                    None if !taken.query_row([was], |r| r.get(0))? => was,
                    None => {
                        next += 1;
                        next - 1
                    }
                };
                update.execute(params![id, theirs, thread, message.message as i64, message.received])?;
                if thread != was {
                    moved.push((rfc_message_id, ThreadId(thread)));
                }
            }
        }
        tx.commit()?;
        // So that an answer filed here before Gmail has it is put with what it
        // answers.
        if let Some(threader) = threader {
            threader.skip_to(ThreadId(next));
            for (id, thread) in &moved {
                threader.seed(id, *thread);
            }
        }
        Ok(moved.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::*;
    use crate::{IncomingMessage, MailboxRole, Query, Scope};
    use peakmail_core::{AccountId, InboxTab};

    fn mail(folder: MailboxId, account: AccountId, uid: u32, id: u64) -> IncomingMessage {
        let mut mail = message(folder, account, uid, "Your code");
        mail.rfc_message_id = format!("{id}@example.com");
        mail.gm_msgid = Some(id);
        mail.date = 1_000 + id as i64;
        mail
    }

    fn said(uid: u32, message: u64, thread: u64) -> GmailMessage {
        GmailMessage { uid, message, thread, received: None }
    }

    fn sizes(store: &Store, scope: Scope, query: &Query) -> Vec<(usize, usize)> {
        let rows = store.conversations(scope, query, 100).unwrap();
        rows.iter().map(|row| (row.message_count(), row.conversation_size())).collect()
    }

    #[test]
    fn messages_are_together_as_gmail_has_them() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[1, 2, 3, 4].map(|n| mail(inbox, account, n, n.into()))).unwrap();
        let scope = Scope::Mailbox(inbox);
        assert_eq!(sizes(&store, scope, &Query::All).len(), 4, "until it is asked");
        assert_eq!(store.unthreaded(inbox).unwrap(), [1, 2, 3, 4]);

        let answer = [said(1, 1, 70), said(2, 2, 70), said(3, 3, 80), said(4, 4, 80), said(9, 9, 80)];
        assert_eq!(store.put_in_conversations(inbox, &answer[..3]).unwrap(), 1);
        assert_eq!(store.put_in_conversations(inbox, &answer[3..]).unwrap(), 1, "over two answers");
        assert_eq!(sizes(&store, scope, &Query::All), [(2, 2), (2, 2)]);
        assert!(store.unthreaded(inbox).unwrap().is_empty());
        assert_eq!(store.put_in_conversations(inbox, &answer).unwrap(), 0, "and again changes nothing");
    }

    #[test]
    fn mail_is_in_the_order_gmail_received_it() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[mail(inbox, account, 1, 1), mail(inbox, account, 2, 2)]).unwrap();
        // The first was long on its way.
        let late = GmailMessage { received: Some(5_000), ..said(1, 1, 70) };
        store.put_in_conversations(inbox, &[late, said(2, 2, 80)]).unwrap();
        let rows = store.conversations(Scope::Mailbox(inbox), &Query::All, 9).unwrap();
        assert_eq!(rows.iter().map(|row| row.date).collect::<Vec<_>>(), [5_000, 1_002]);
    }

    #[test]
    fn what_was_one_conversation_here_can_be_two_there() {
        let (store, inbox, account) = store_with_mailbox();
        let mut reply = mail(inbox, account, 2, 2);
        reply.in_reply_to = "1@example.com".into();
        store.ingest(&[mail(inbox, account, 1, 1), reply]).unwrap();
        assert_eq!(sizes(&store, Scope::Mailbox(inbox), &Query::All), [(2, 2)]);
        store.put_in_conversations(inbox, &[said(1, 1, 70), said(2, 2, 80)]).unwrap();
        assert_eq!(sizes(&store, Scope::Mailbox(inbox), &Query::All), [(1, 1), (1, 1)]);

        // And a third that links the two leaves them so.
        let mut third = mail(inbox, account, 3, 3);
        third.references = vec!["1@example.com".into(), "2@example.com".into()];
        store.ingest(&[third]).unwrap();
        store.put_in_conversations(inbox, &[said(3, 3, 80)]).unwrap();
        assert_eq!(sizes(&store, Scope::Mailbox(inbox), &Query::All), [(2, 2), (1, 1)]);
    }

    #[test]
    fn a_row_says_how_many_messages_open_and_acts_on_those_listed() {
        let (store, inbox, account) = store_with_mailbox();
        let folder = |path: &str, role| store.upsert_mailbox(account, path, role).unwrap();
        let all = folder("All", MailboxRole::Archive);
        let trash = folder("Trash", MailboxRole::Trash);
        store.ingest(&[mail(inbox, account, 1, 1), mail(inbox, account, 2, 2)]).unwrap();
        store.ingest(&[mail(all, account, 5, 3), mail(trash, account, 6, 4)]).unwrap();
        store.put_in_conversations(inbox, &[said(1, 1, 7), said(2, 2, 7)]).unwrap();
        store.put_in_conversations(all, &[said(5, 3, 7)]).unwrap();
        store.put_in_conversations(trash, &[said(6, 4, 7)]).unwrap();
        // The same messages under another label count once, and are together.
        let copies = [(11, Flags::default(), 1), (12, Flags::default(), 2)];
        assert_eq!(store.copy_gmail(account, all, &copies).unwrap().0.len(), 2);
        assert!(store.unthreaded(all).unwrap().is_empty(), "known from the first");

        store.put_in_tabs(inbox, (1, 2), &[(InboxTab::Updates, vec![2])]).unwrap();
        let tab = Query::In(InboxTab::Primary, Box::new(Query::All));
        assert_eq!(sizes(&store, Scope::Mailbox(inbox), &tab), [(1, 3)]);
        assert_eq!(sizes(&store, Scope::Mailbox(inbox), &Query::All), [(2, 3)]);
        let row = store.conversations(Scope::Mailbox(inbox), &tab, 9).unwrap().remove(0);
        assert_eq!(store.thread(&row).unwrap().len(), 3, "as many as it says");
        let gone = store.conversations(Scope::Mailbox(trash), &Query::All, 9).unwrap().remove(0);
        assert_eq!(store.thread(&gone).unwrap().len(), 4, "but opened itself, it is shown");
    }

    #[test]
    fn an_answer_still_being_written_is_not_in_the_conversation() {
        let (store, inbox, account) = store_with_mailbox();
        let all = store.upsert_mailbox(account, "All", MailboxRole::Archive).unwrap();
        let written = store.upsert_mailbox(account, "Drafts", MailboxRole::Drafts).unwrap();
        // The draft as the folder has it, and as All Mail does: not marked.
        let mut draft = mail(written, account, 7, 2);
        draft.flags = Flags(Flags::DRAFT | Flags::SEEN);
        store.ingest(&[mail(inbox, account, 1, 1), draft]).unwrap();
        store.put_in_conversations(inbox, &[said(1, 1, 7)]).unwrap();
        store.put_in_conversations(written, &[said(7, 2, 7)]).unwrap();
        store.copy_gmail(account, all, &[(11, Flags::default(), 1), (12, Flags(Flags::SEEN), 2)]).unwrap();

        let open = |scope| store.conversations(Scope::Mailbox(scope), &Query::All, 9).unwrap().remove(0);
        let row = open(inbox);
        assert_eq!((row.conversation_size(), store.thread(&row).unwrap().len()), (1, 1));
        assert_eq!(store.thread(&open(written)).unwrap().len(), 2, "opened itself, it is shown");
        assert_eq!(store.thread(&open(all)).unwrap().len(), 2, "there as well");

        // Off the server, and so out of both.
        let copy = store.draft_copies_to_remove(account).unwrap();
        assert!(copy.is_empty());
        let mine = store.save_draft(None, &Default::default(), 1, crate::DraftFiles::Replace).unwrap();
        let push = crate::drafts::DraftToPush { id: mine, revision: 1 };
        store.draft_pushed(push, account, "2@example.com", Some(7)).unwrap();
        store.delete_draft(mine).unwrap();
        for copy in store.draft_copies_to_remove(account).unwrap() {
            store.draft_copy_removed(account, &copy).unwrap();
        }
        let left = |folder| store.envelopes(Scope::Mailbox(folder), &Query::All, 9).unwrap().len();
        assert_eq!((left(inbox), left(written), left(all)), (1, 0, 1));
    }

    #[test]
    fn unread_is_counted_in_conversations() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[1, 2, 3, 4].map(|n| mail(inbox, account, n, n.into()))).unwrap();
        store
            .put_in_conversations(inbox, &[said(1, 1, 7), said(2, 2, 7), said(3, 3, 7), said(4, 4, 8)])
            .unwrap();
        let folder = || store.mailboxes().unwrap().remove(0);
        assert_eq!((folder().unread, folder().waiting()), (4, 2));
        store.put_in_tabs(inbox, (1, 4), &[(InboxTab::Updates, vec![3, 4])]).unwrap();
        let folder = folder();
        assert_eq!((folder.waiting(), folder.unread_threads), (1, Some(2)));
        assert_eq!(folder.tabs.unwrap().map(|tab| (tab.unread, tab.unread_threads)), [
            (2, 1),
            (0, 0),
            (0, 0),
            (2, 2),
            (0, 0)
        ]);
    }

    #[test]
    fn other_accounts_are_as_they_were() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[message(inbox, account, 1, "A"), message(inbox, account, 2, "B")]).unwrap();
        assert!(store.unthreaded(inbox).unwrap().is_empty(), "nobody to ask");
        let folder = store.mailboxes().unwrap().remove(0);
        assert_eq!((folder.unread_threads, folder.waiting()), (None, 2));
    }
}
