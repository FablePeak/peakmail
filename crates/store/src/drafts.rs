//! Keeping the drafts here and the ones in the server's Drafts folder the same.
//!
//! A draft written here is the row in `drafts`, and that row stays the one
//! that counts: it holds things a message cannot, such as what it answers. A
//! copy of it is filed on the server each time it has changed, and the row
//! remembers which message that copy is. IMAP cannot change a message, so a
//! new copy goes up first and the one before it is removed after.
//!
//! What is owed to the server is written down before anything is sent. A copy
//! that is to go is a row in `draft_copies_gone`, and so is one on its way up
//! until it is known to have arrived: cut off half way, it is taken down the
//! next time instead of being left behind as a second draft.
//!
//! A draft begun elsewhere is an ordinary message in the Drafts folder until
//! it is opened here, and then becomes a row with that message as its copy.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use peakmail_core::{AccountId, Flags, MailboxId, MessageId, address, draft::Draft};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{DraftFiles, DraftId, DraftSummary, Store};

/// How often one version of a draft is offered to the server: it may be larger
/// than the server takes, and sending it again with every sync would not help.
const MAX_TRIES: i64 = 5;

/// How many of the drafts in the servers' folders are listed.
const MAX_LISTED: i64 = 500;

/// A draft that has changed since its last copy went up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DraftToPush {
    pub id: i64,
    /// Which version of it this is. See [`Store::draft_pushed`].
    pub revision: i64,
}

/// A copy on the server that is to be removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftCopy {
    id: i64,
    pub message_id: String,
    /// Which message with that id, once known. Another client may keep the id
    /// when it changes a draft, and what it wrote is not ours to remove.
    pub uid: Option<u32>,
}

/// The messages of Gmail's (`gm_msgid`) that are still being written, by the
/// conversation they are in.
///
/// Gmail has a draft in All Mail as well, and says nowhere but in the Drafts
/// folder that it is one: seen from All Mail it is a message like any other.
/// So one with a copy in that folder is a draft wherever it is, and so is a
/// copy that went up from here and is not in the folder's list yet, or is to
/// come down.
pub(crate) fn unsent(conn: &Connection) -> Result<HashMap<i64, HashSet<i64>>> {
    let mut stmt = conn.prepare_cached(
        "SELECT thread_id, gm_msgid FROM messages
         WHERE mailbox_id IN (SELECT id FROM mailboxes WHERE role = 'drafts') AND gm_msgid IS NOT NULL
         UNION
         SELECT thread_id, gm_msgid FROM messages
         WHERE rfc_message_id IN (SELECT copy_id FROM drafts WHERE copy_id != ''
                                  UNION SELECT message_id FROM draft_copies_gone)
           AND gm_msgid IS NOT NULL",
    )?;
    let mut rows = stmt.query([])?;
    let mut unsent: HashMap<i64, HashSet<i64>> = HashMap::new();
    while let Some(row) = rows.next()? {
        unsent.entry(row.get(0)?).or_default().insert(row.get(1)?);
    }
    Ok(unsent)
}

impl Store {
    /// The columns naming a draft's copy, and the table of copies to remove.
    pub(crate) fn migrate_draft_copies(inner: &crate::Inner) -> Result<()> {
        for (column, kind) in [
            ("revision", "INTEGER NOT NULL DEFAULT 1"),
            ("pushed", "INTEGER NOT NULL DEFAULT 0"),
            ("push_tries", "INTEGER NOT NULL DEFAULT 0"),
            ("copy_account", "INTEGER REFERENCES accounts(id) ON DELETE SET NULL"),
            ("copy_id", "TEXT NOT NULL DEFAULT ''"),
            ("copy_uid", "INTEGER"),
            ("copy_seen", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            if !inner.has_column("drafts", column)? {
                inner.conn.execute(&format!("ALTER TABLE drafts ADD COLUMN {column} {kind}"), [])?;
            }
        }
        inner.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS draft_copies_gone (
                 id         INTEGER PRIMARY KEY,
                 account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                 message_id TEXT NOT NULL,
                 uid        INTEGER
             );
             PRAGMA user_version = 25;",
        )?;
        Ok(())
    }

    /// Notes that a draft's copy on the server is to go, if it has one.
    pub(crate) fn owe_copy_removal(conn: &Connection, draft: i64) -> Result<()> {
        conn.execute(
            "INSERT INTO draft_copies_gone (account_id, message_id, uid)
             SELECT copy_account, copy_id, copy_uid FROM drafts
             WHERE id = ?1 AND copy_id != '' AND copy_account IS NOT NULL",
            [draft],
        )?;
        Ok(())
    }

    /// The account's drafts whose latest version the server does not have, and
    /// that were last changed at `until` or before: one being typed in is not
    /// worth sending after every sentence.
    pub fn drafts_to_push(&self, account: AccountId, until: i64) -> Result<Vec<DraftToPush>> {
        let this = self.lock();
        let email: Option<String> = this
            .conn
            .query_row("SELECT email FROM accounts WHERE id = ?1", [account.0], |r| r.get(0))
            .optional()?;
        let Some(email) = email else { return Ok(Vec::new()) };

        let mut stmt = this.conn.prepare_cached(
            "SELECT id, revision, from_addr FROM drafts
             WHERE revision != pushed AND updated_ts <= ?1 AND push_tries < ?2 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![until, MAX_TRIES], |r| {
            Ok((DraftToPush { id: r.get(0)?, revision: r.get(1)? }, r.get::<_, String>(2)?))
        })?;
        let mut owed = Vec::new();
        for row in rows {
            let (draft, from) = row?;
            if address::decode_list(&from).iter().any(|a| a.addr.trim().eq_ignore_ascii_case(&email)) {
                owed.push(draft);
            }
        }
        Ok(owed)
    }

    /// The copies that are to be removed from the account's Drafts folder.
    pub fn draft_copies_to_remove(&self, account: AccountId) -> Result<Vec<DraftCopy>> {
        let this = self.lock();
        let mut stmt = this.conn.prepare_cached(
            "SELECT id, message_id, uid FROM draft_copies_gone WHERE account_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([account.0], |r| {
            Ok(DraftCopy { id: r.get(0)?, message_id: r.get(1)?, uid: r.get(2)? })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Whether the account's Drafts folder is behind what is here.
    pub fn owes_drafts(&self, account: AccountId, until: i64) -> Result<bool> {
        Ok(!self.draft_copies_to_remove(account)?.is_empty()
            || !self.drafts_to_push(account, until)?.is_empty())
    }

    /// Says that a copy is about to go up. Until [`Store::draft_pushed`] says
    /// it arrived, it counts as one to remove.
    pub fn draft_push_begins(&self, draft: DraftToPush, account: AccountId, message_id: &str) -> Result<()> {
        let mut this = self.lock();
        let tx = this.conn.transaction()?;
        tx.execute(
            "INSERT INTO draft_copies_gone (account_id, message_id) VALUES (?1, ?2)",
            params![account.0, message_id],
        )?;
        tx.execute("UPDATE drafts SET push_tries = push_tries + 1 WHERE id = ?1", [draft.id])?;
        tx.commit()?;
        Ok(())
    }

    /// The copy is on the server: it is the draft's now, and the one before it
    /// is to go. Sent or discarded in the meantime, the draft wants no copy,
    /// and the new one stays marked for removal.
    pub fn draft_pushed(
        &self,
        draft: DraftToPush,
        account: AccountId,
        message_id: &str,
        uid: Option<u32>,
    ) -> Result<()> {
        let mut this = self.lock();
        let tx = this.conn.transaction()?;
        let here: bool =
            tx.query_row("SELECT EXISTS (SELECT 1 FROM drafts WHERE id = ?1)", [draft.id], |r| r.get(0))?;
        if here {
            Store::owe_copy_removal(&tx, draft.id)?;
            tx.execute(
                "DELETE FROM draft_copies_gone WHERE account_id = ?1 AND message_id = ?2",
                params![account.0, message_id],
            )?;
            tx.execute(
                "UPDATE drafts SET pushed = ?2, push_tries = 0, copy_account = ?3, copy_id = ?4,
                        copy_uid = ?5, copy_seen = 0
                 WHERE id = ?1",
                params![draft.id, draft.revision, account.0, message_id, uid],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The copy is off the server, so the message it was synced as goes too,
    /// and on Gmail the same message in All Mail.
    pub fn draft_copy_removed(&self, account: AccountId, copy: &DraftCopy) -> Result<()> {
        let mut this = self.lock();
        let tx = this.conn.transaction()?;
        tx.execute("DELETE FROM draft_copies_gone WHERE id = ?1", [copy.id])?;
        let ids: Vec<i64> = tx
            .prepare(
                "WITH filed AS (
                     SELECT m.id, m.gm_msgid FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
                     WHERE m.rfc_message_id = ?2 AND m.account_id = ?1 AND b.role = 'drafts'
                       AND (?3 IS NULL OR m.uid = ?3))
                 SELECT id FROM filed
                 UNION
                 SELECT m.id FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
                 WHERE m.account_id = ?1 AND b.role = 'archive'
                   AND m.gm_msgid IN (SELECT gm_msgid FROM filed)",
            )?
            .query_map(params![account.0, copy.message_id, copy.uid], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in ids {
            crate::settle::unindex(&tx, id);
            tx.execute("DELETE FROM bodies WHERE message_id = ?1", [id])?;
            tx.execute("DELETE FROM messages WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Compares the drafts with a Drafts folder that has just been synced.
    ///
    /// A copy that was in the folder and is not any more was sent, discarded
    /// or rewritten somewhere else. The draft here goes with it when it says
    /// nothing the copy did not. One changed here since is kept, and goes up
    /// again as a draft of its own. How many went.
    ///
    /// `uid_next` is what the server said it was when the folder was read: a
    /// copy numbered below it was there to be seen.
    pub fn settle_drafts(&self, mailbox: MailboxId, uid_next: Option<u32>) -> Result<usize> {
        let mut this = self.lock();
        let tx = this.conn.transaction()?;
        let drafts: Vec<(i64, String, Option<u32>, bool, bool)> = tx
            .prepare(
                "SELECT d.id, d.copy_id, d.copy_uid, d.copy_seen, d.revision = d.pushed
                 FROM drafts d JOIN mailboxes b ON b.account_id = d.copy_account
                 WHERE b.id = ?1 AND d.copy_id != ''",
            )?
            .query_map([mailbox.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<Result<_, _>>()?;

        let mut went = 0;
        for (id, copy, known, seen, unchanged) in drafts {
            let uids: Vec<u32> = tx
                .prepare_cached(
                    "SELECT uid FROM messages
                     WHERE rfc_message_id = ?1 AND mailbox_id = ?2 AND uid IS NOT NULL",
                )?
                .query_map(params![copy, mailbox.0], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let newest = uids.iter().copied().max();
            let there = match known {
                Some(uid) => uids.contains(&uid),
                None => newest.is_some(),
            };
            if there {
                tx.execute(
                    "UPDATE drafts SET copy_seen = 1, copy_uid = COALESCE(copy_uid, ?2) WHERE id = ?1",
                    params![id, newest],
                )?;
            } else if seen || newest > known || known.zip(uid_next).is_some_and(|(uid, next)| uid < next) {
                // Anything else is a copy that went up after this folder was
                // read, not one that has gone.
                match unchanged {
                    true => went += tx.execute("DELETE FROM drafts WHERE id = ?1", [id])?,
                    false => {
                        tx.execute(
                            "UPDATE drafts SET copy_id = '', copy_uid = NULL, copy_seen = 0 WHERE id = ?1",
                            [id],
                        )?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(went)
    }

    /// Takes a draft from the server's folder, to go on writing it here.
    ///
    /// `message` is the row it was synced as. Not a change: closed again as it
    /// was, nothing goes up.
    pub fn adopt_draft(&self, message: MessageId, draft: &Draft, now: i64) -> Result<i64> {
        let already: Option<i64> = self
            .lock()
            .conn
            .query_row(
                "SELECT d.id FROM drafts d JOIN messages m
                    ON m.rfc_message_id = d.copy_id AND m.account_id = d.copy_account AND m.uid = d.copy_uid
                 WHERE m.id = ?1 AND d.copy_id != ''",
                [message.0],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = already {
            return Ok(id);
        }

        let mut draft = draft.clone();
        if let Some(parent) = &draft.in_reply_to {
            // What it answers, to be marked answered once this is sent.
            draft.replying_to = self
                .lock()
                .conn
                .query_row(
                    "SELECT id FROM messages WHERE rfc_message_id = ?1 AND flags & ?2 = 0
                     ORDER BY id LIMIT 1",
                    params![parent, Flags::DRAFT],
                    |r| r.get(0),
                )
                .optional()?
                .map(MessageId);
        }
        let id = self.save_draft(None, &draft, now, DraftFiles::Replace)?;
        self.lock().conn.execute(
            "UPDATE drafts SET (pushed, copy_account, copy_id, copy_uid, copy_seen) =
                    (SELECT drafts.revision, m.account_id, m.rfc_message_id, m.uid, 1
                     FROM messages m WHERE m.id = ?2)
             WHERE id = ?1
               AND EXISTS (SELECT 1 FROM messages WHERE id = ?2 AND rfc_message_id != '' AND uid IS NOT NULL)",
            params![id, message.0],
        )?;
        Ok(id)
    }

    /// The drafts in the servers' folders that are not a copy of one here.
    pub(crate) fn server_drafts(conn: &Connection) -> Result<Vec<DraftSummary>> {
        let mut stmt = conn.prepare_cached(
            "SELECT m.id, m.to_addrs, m.cc_addrs, m.subject, m.snippet, m.date_ts, m.has_attachments
             FROM mailboxes b CROSS JOIN messages m ON m.mailbox_id = b.id
             WHERE b.role = 'drafts' AND m.uid IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM drafts d
                               WHERE d.copy_id = m.rfc_message_id AND d.copy_id != ''
                                 AND d.copy_account = m.account_id
                                 AND COALESCE(d.copy_uid, m.uid) = m.uid)
               AND NOT EXISTS (SELECT 1 FROM draft_copies_gone g
                               WHERE g.message_id = m.rfc_message_id AND g.account_id = m.account_id
                                 AND COALESCE(g.uid, m.uid) = m.uid)
             ORDER BY m.date_ts DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([MAX_LISTED], |r| {
            let mut to = address::decode_list(&r.get::<_, String>(1)?);
            to.extend(address::decode_list(&r.get::<_, String>(2)?));
            Ok(DraftSummary {
                id: DraftId::Server(MessageId(r.get(0)?)),
                to,
                subject: r.get(3)?,
                snippet: r.get(4)?,
                updated: r.get(5)?,
                files: r.get::<_, bool>(6)? as usize,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IncomingMessage, Scope};
    use peakmail_core::{Address, MailboxRole, draft::Attached};

    struct Fixture {
        store: Store,
        account: AccountId,
        folder: MailboxId,
    }

    fn fixture() -> Fixture {
        let store = Store::in_memory().unwrap();
        let account = store.add_account("Me", "me@example.com", 0).unwrap();
        let folder = store.upsert_mailbox(account, "Drafts", MailboxRole::Drafts).unwrap();
        Fixture { store, account, folder }
    }

    fn written(subject: &str) -> Draft {
        Draft { subject: subject.into(), body: "Hello".into(), ..Draft::new(Address::new("Me", "Me@example.com")) }
    }

    impl Fixture {
        fn save(&self, id: Option<i64>, draft: &Draft) -> i64 {
            self.store.save_draft(id, draft, 100, DraftFiles::Replace).unwrap()
        }

        fn owed(&self) -> Vec<DraftToPush> {
            self.store.drafts_to_push(self.account, i64::MAX).unwrap()
        }

        fn push(&self, message_id: &str, uid: u32) {
            let draft = self.owed()[0];
            self.store.draft_push_begins(draft, self.account, message_id).unwrap();
            self.store.draft_pushed(draft, self.account, message_id, Some(uid)).unwrap();
        }

        /// The message a sync finds in the folder.
        fn synced(&self, message_id: &str, uid: u32) {
            self.store
                .ingest(&[IncomingMessage {
                    account_id: self.account,
                    mailbox_id: self.folder,
                    uid: Some(uid),
                    rfc_message_id: message_id.into(),
                    subject: format!("Server {message_id}"),
                    flags: Flags(Flags::DRAFT | Flags::SEEN),
                    date: uid as i64,
                    ..Default::default()
                }])
                .unwrap();
        }

        fn folder_is(&self, uids: &[u32], uid_next: u32) {
            self.store.remove_expunged(self.folder, "Drafts", 0, u32::MAX, uids).unwrap();
            self.store.settle_drafts(self.folder, Some(uid_next)).unwrap();
        }

        fn gone(&self) -> Vec<(String, Option<u32>)> {
            let copies = self.store.draft_copies_to_remove(self.account).unwrap();
            copies.into_iter().map(|c| (c.message_id, c.uid)).collect()
        }

        fn listed(&self) -> Vec<DraftId> {
            self.store.draft_summaries().unwrap().into_iter().map(|d| d.id).collect()
        }
    }

    #[test]
    fn a_draft_goes_up_when_it_changed_and_not_when_it_was_only_opened() {
        let f = fixture();
        let id = f.save(None, &written("One"));
        assert_eq!(f.owed().len(), 1);
        assert!(f.store.drafts_to_push(f.account, 99).unwrap().is_empty(), "still being typed in");
        f.push("a@x", 1);
        assert!(f.owed().is_empty());

        f.store.save_draft(Some(id), &written("One"), 200, DraftFiles::Unchanged).unwrap();
        assert!(f.owed().is_empty(), "saved as it was");
        f.store.save_draft(Some(id), &written("Two"), 300, DraftFiles::Unchanged).unwrap();
        assert_eq!(f.owed().len(), 1);
        f.push("b@x", 2);
        assert_eq!(f.gone(), [("a@x".to_string(), Some(1))], "the copy before it goes");
    }

    #[test]
    fn a_change_made_while_a_copy_goes_up_is_owed_still() {
        let f = fixture();
        let id = f.save(None, &written("One"));
        let going = f.owed()[0];
        f.store.draft_push_begins(going, f.account, "a@x").unwrap();
        f.save(Some(id), &written("Two"));
        f.store.draft_pushed(going, f.account, "a@x", Some(1)).unwrap();
        assert_eq!(f.owed().len(), 1);
    }

    #[test]
    fn a_copy_that_was_cut_off_or_overtaken_by_a_send_is_removed() {
        let f = fixture();
        let id = f.save(None, &written("One"));
        let going = f.owed()[0];
        f.store.draft_push_begins(going, f.account, "a@x").unwrap();
        assert_eq!(f.gone(), [("a@x".to_string(), None)], "not known to have arrived");
        f.store.delete_draft(id).unwrap();
        f.store.draft_pushed(going, f.account, "a@x", Some(1)).unwrap();
        assert_eq!(f.gone().len(), 1, "sent meanwhile");
    }

    #[test]
    fn a_draft_the_server_keeps_refusing_is_left_until_it_changes() {
        let f = fixture();
        let id = f.save(None, &written("One"));
        for _ in 0..MAX_TRIES {
            f.store.draft_push_begins(f.owed()[0], f.account, "a@x").unwrap();
        }
        assert!(f.owed().is_empty());
        f.save(Some(id), &written("Two"));
        assert_eq!(f.owed().len(), 1);
    }

    #[test]
    fn discarding_a_draft_takes_its_copy_and_its_row_with_it() {
        let f = fixture();
        let id = f.save(None, &written("One"));
        f.push("a@x", 1);
        f.synced("a@x", 1);
        assert_eq!(f.listed(), [DraftId::Local(id)], "its own copy is not a second draft");
        f.store.delete_draft(id).unwrap();
        assert!(f.listed().is_empty(), "on its way out");
        let copy = f.store.draft_copies_to_remove(f.account).unwrap().remove(0);
        f.store.draft_copy_removed(f.account, &copy).unwrap();
        assert!(f.gone().is_empty());
        assert!(f.store.envelopes(Scope::Mailbox(f.folder), &Default::default(), 9).unwrap().is_empty());
    }

    #[test]
    fn a_draft_sent_elsewhere_goes_here_too() {
        let f = fixture();
        f.save(None, &written("One"));
        f.push("a@x", 1);
        // A folder read before the copy went up says nothing about it.
        f.folder_is(&[], 1);
        assert_eq!(f.listed().len(), 1);
        f.synced("a@x", 1);
        f.folder_is(&[1], 2);
        assert_eq!(f.listed().len(), 1);
        f.folder_is(&[], 2);
        assert!(f.listed().is_empty());
        assert!(f.gone().is_empty(), "there is nothing left to remove");
    }

    #[test]
    fn a_copy_gone_before_any_sync_saw_it_takes_the_draft_too() {
        let f = fixture();
        f.save(None, &written("One"));
        f.push("a@x", 1);
        // Rewritten on a phone, under an id of its own.
        f.synced("phone@x", 2);
        f.folder_is(&[2], 3);
        assert!(matches!(f.listed()[..], [DraftId::Server(_)]));

        f.save(None, &written("Two"));
        f.push("b@x", 3);
        f.folder_is(&[2], 4);
        assert!(matches!(f.listed()[..], [DraftId::Server(_)]), "discarded there, with nothing in its place");
    }

    #[test]
    fn what_was_written_here_is_kept_when_the_copy_goes() {
        let f = fixture();
        let id = f.save(None, &written("One"));
        f.push("a@x", 1);
        f.synced("a@x", 1);
        f.folder_is(&[1], 2);
        f.save(Some(id), &written("Two"));
        f.folder_is(&[], 2);
        assert_eq!(f.listed(), [DraftId::Local(id)]);
        f.push("b@x", 2);
        assert!(f.gone().is_empty());
    }

    #[test]
    fn a_draft_rewritten_elsewhere_under_the_same_id_replaces_the_one_here() {
        let f = fixture();
        f.save(None, &written("One"));
        f.push("a@x", 1);
        f.synced("a@x", 1);
        f.folder_is(&[1], 2);
        f.synced("a@x", 2);
        f.folder_is(&[2], 3);
        assert!(matches!(f.listed()[..], [DraftId::Server(_)]));
    }

    #[test]
    fn a_draft_begun_elsewhere_is_listed_and_taken_over() {
        let f = fixture();
        f.synced("phone@x", 7);
        let [DraftId::Server(message)] = f.listed()[..] else { panic!("listed once") };
        let id = f.store.adopt_draft(message, &written("Phone"), 100).unwrap();
        assert_eq!(f.store.adopt_draft(message, &written("Phone"), 100).unwrap(), id, "once");
        assert_eq!(f.listed(), [DraftId::Local(id)]);
        assert!(f.owed().is_empty(), "opened, not changed");

        f.save(Some(id), &written("Phone, more"));
        f.push("a@x", 8);
        assert_eq!(f.gone(), [("phone@x".to_string(), Some(7))]);
    }

    #[test]
    fn a_draft_whose_row_went_while_it_was_open_is_saved_whole() {
        let f = fixture();
        let mut draft = written("One");
        draft.attachments.push(Attached::new("a.txt", b"hi".to_vec()));
        let id = f.save(None, &draft);
        f.store.delete_draft(id).unwrap();
        let again = f.store.save_draft(Some(id), &draft, 200, DraftFiles::Unchanged).unwrap();
        assert_eq!(f.store.draft(again).unwrap(), Some(draft));
    }

    #[test]
    fn a_draft_is_no_part_of_the_conversation_it_answers() {
        let f = fixture();
        let inbox = f.store.upsert_mailbox(f.account, "INBOX", MailboxRole::Inbox).unwrap();
        let message = |mailbox_id, id: &str, flags| IncomingMessage {
            account_id: f.account,
            mailbox_id,
            uid: Some(1),
            rfc_message_id: id.into(),
            in_reply_to: "q@x".into(),
            subject: "Plans".into(),
            flags,
            ..Default::default()
        };
        f.store
            .ingest(&[message(inbox, "q@x", Flags(0)), message(f.folder, "a@x", Flags(Flags::DRAFT))])
            .unwrap();
        let of = |mailbox| f.store.envelopes(Scope::Mailbox(mailbox), &Default::default(), 9).unwrap().remove(0);
        assert_eq!(f.store.thread(&of(inbox)).unwrap().len(), 1);
        assert_eq!(f.store.thread(&of(f.folder)).unwrap().len(), 2, "but opened itself, it is shown");
    }
}
