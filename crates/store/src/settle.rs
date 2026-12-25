//! Putting right what a folder here says once the server has been read.
//!
//! A sync brings what is new and removes what is gone, going by UID. Two
//! things are left that a UID does not settle: messages moved here that never
//! got one, and headers stored by a version that misread them.

use anyhow::Result;
use peakmail_core::{Flags, MailboxId, MailboxRole, MessageId, address, thread::normalize_subject};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{IncomingMessage, Store};

/// What a header that was misread has in it.
const LOST: char = '\u{FFFD}';

/// Takes a message out of the search index.
///
/// Not with FTS5's `'delete'` command, which a table made with
/// `contentless_delete=1` refuses: it stayed findable by its number, and the
/// next message to be given that number was found by its words.
pub(crate) fn unindex(conn: &Connection, id: i64) {
    if let Err(e) = conn.execute("DELETE FROM messages_fts WHERE rowid = ?1", [id]) {
        log::warn!("could not take message {id} out of the search index: {e}");
    }
}

/// Removes a row and everything kept with it, saying nothing to the server.
fn forget(conn: &Connection, id: i64) -> Result<()> {
    unindex(conn, id);
    conn.execute("DELETE FROM bodies WHERE message_id = ?1", [id])?;
    conn.execute("DELETE FROM messages WHERE id = ?1", [id])?;
    Ok(())
}

/// Removes the copy in Sent of a message about to be deleted for good, where
/// that copy is still waiting for its UID.
///
/// What was sent to oneself is one message to Gmail, under the labels Inbox and
/// Sent, and goes from both. A sync says so of a copy with a UID. One deleted
/// before Sent was next read never gets a UID, and stood there for good.
///
/// Only on Gmail, which is what `gm_msgid` says: anywhere else the copy in Sent
/// is a message of its own. And only out of Trash or Junk, where deleting is for
/// good: a draft that was sent leaves Drafts, and its copy in Sent is the mail.
pub(crate) fn forget_waiting_sent_copy(conn: &Connection, id: MessageId) -> Result<()> {
    let copies: Vec<i64> = conn
        .prepare_cached(
            "SELECT s.id FROM messages m
             JOIN mailboxes b ON b.id = m.mailbox_id AND b.role IN (?2, ?3)
             JOIN messages s ON s.rfc_message_id = m.rfc_message_id AND +s.account_id = m.account_id
             JOIN mailboxes f ON f.id = s.mailbox_id AND f.role = ?4
             WHERE m.id = ?1 AND m.gm_msgid IS NOT NULL AND m.rfc_message_id != ''
               AND s.id != m.id AND s.uid IS NULL",
        )?
        .query_map(
            params![
                id.0,
                MailboxRole::Trash.as_str(),
                MailboxRole::Junk.as_str(),
                MailboxRole::Sent.as_str()
            ],
            |r| r.get(0),
        )?
        .collect::<Result<_, _>>()?;
    for copy in copies {
        forget(conn, copy)?;
    }
    Ok(())
}

impl Store {
    /// The messages of a folder that were put there by a move made here, and
    /// have not been seen in it on the server since.
    ///
    /// Only those the server has been told about. Asked before the folder is
    /// read, so that whatever is in the answer was there to be read.
    pub fn unconfirmed_moves(&self, mailbox: MailboxId) -> Result<Vec<MessageId>> {
        let this = self.lock();
        let mut stmt = this.conn.prepare_cached(
            "SELECT m.id FROM messages m
             WHERE m.mailbox_id = ?1 AND m.uid IS NULL AND m.rfc_message_id != ''
               AND NOT EXISTS (SELECT 1 FROM outbox o
                               WHERE o.account_id = m.account_id
                                 AND o.rfc_message_id = m.rfc_message_id)",
        )?;
        let ids = stmt.query_map([mailbox.0], |r| r.get(0).map(MessageId))?;
        Ok(ids.collect::<Result<_, _>>()?)
    }

    /// Settles what is still without a UID after the folder was read whole.
    ///
    /// Usually `ingest` or `copy_gmail` has joined such a row to the server's
    /// copy. They cannot when the folder already had one: a message archived
    /// into Gmail's All Mail, which holds it from the start, or trashed from
    /// two labels. The row then stood beside that copy for good, and the folder
    /// counted one more than the server did, whatever was deleted from it.
    ///
    /// * A copy in this folder: they are one message. The row that was moved
    ///   stays, being the one Undo knows, and takes the UID.
    /// * No copy here, but one elsewhere: this one is only a leaving, and goes.
    /// * No other copy at all: it stays. A message is never dropped for not
    ///   having been found.
    ///
    /// Returns how many were settled.
    pub fn settle_moves(&self, unconfirmed: &[MessageId], sent_or_drafts: bool) -> Result<usize> {
        if unconfirmed.is_empty() {
            return Ok(0);
        }
        let this = self.lock();
        let tx = this.conn.unchecked_transaction()?;
        let mut settled = 0;
        for id in unconfirmed {
            let twin: Option<(i64, bool, u32, u32)> = tx
                .prepare_cached(
                    // `+`: by the message's own id, of which there are a few,
                    // and not by the folder, of which there may be thousands.
                    "SELECT t.id, t.mailbox_id = m.mailbox_id, t.uid, t.flags
                     FROM messages m JOIN messages t
                       ON t.rfc_message_id = m.rfc_message_id AND +t.account_id = m.account_id
                     WHERE m.id = ?1 AND m.uid IS NULL AND t.uid IS NOT NULL
                       AND NOT EXISTS (SELECT 1 FROM outbox o
                                       WHERE o.account_id = m.account_id
                                         AND o.rfc_message_id = m.rfc_message_id)
                     ORDER BY t.mailbox_id = m.mailbox_id DESC, t.id LIMIT 1",
                )?
                .query_row([id.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .optional()?;
            match twin {
                Some((twin, true, uid, flags)) => {
                    forget(&tx, twin)?;
                    tx.execute(
                        "UPDATE messages SET uid = ?2, flags = ?3 WHERE id = ?1",
                        params![id.0, uid, Flags(flags).0],
                    )?;
                    settled += 1;
                }
                // What was sent to oneself is in the inbox too, and a server
                // may be slow to file the copy in Sent.
                Some((_, false, ..)) if !sent_or_drafts => {
                    forget(&tx, id.0)?;
                    settled += 1;
                }
                _ => {}
            }
        }
        tx.commit()?;
        Ok(settled)
    }

    /// The UIDs of a folder's messages whose subject or names have a letter in
    /// them that could not be read, unless they were asked for before.
    ///
    /// Versions before 0.3.1 read a letter cut across two encoded words as
    /// "��" and stored that. A sender may also have written it so; the headers
    /// are read again once and then taken as they are, which is what
    /// [`Store::headers_read_again`] records.
    pub fn misread_headers(&self, mailbox: MailboxId) -> Result<Vec<u32>> {
        let this = self.lock();
        let done: Option<i64> = this
            .conn
            .query_row("SELECT value FROM store_meta WHERE key = ?1", [read_again_key(mailbox)], |r| r.get(0))
            .optional()?;
        if done.is_some() {
            return Ok(Vec::new());
        }
        let mut stmt = this.conn.prepare(
            "SELECT uid FROM messages
             WHERE mailbox_id = ?1 AND uid IS NOT NULL
               AND (instr(subject, ?2) OR instr(from_name, ?2) OR instr(to_addrs, ?2) OR instr(cc_addrs, ?2))
             ORDER BY uid",
        )?;
        let uids = stmt.query_map(params![mailbox.0, LOST.to_string()], |r| r.get(0))?;
        Ok(uids.collect::<Result<_, _>>()?)
    }

    /// Replaces the subject and the names of messages already here with what
    /// `read` has, found by UID. Nothing else about them changes.
    pub fn replace_headers(&self, mailbox: MailboxId, read: &[IncomingMessage]) -> Result<usize> {
        let this = self.lock();
        let tx = this.conn.unchecked_transaction()?;
        let mut changed = 0;
        for message in read {
            let Some(uid) = message.uid else { continue };
            // By UID and by the message's own id, where it has one: a folder
            // renumbered since would have the headers of another message.
            let row: Option<(i64, String, String)> = tx
                .query_row(
                    "UPDATE messages SET subject = ?3, norm_subject = ?4, from_name = ?5,
                         to_addrs = ?6, cc_addrs = ?7
                     WHERE mailbox_id = ?1 AND uid = ?2 AND rfc_message_id = ?8
                       AND (subject, from_name, to_addrs, cc_addrs) != (?3, ?5, ?6, ?7)
                     RETURNING id, from_addr, snippet",
                    params![
                        mailbox.0,
                        uid,
                        message.subject,
                        normalize_subject(&message.subject),
                        message.from.name,
                        address::encode_list(&message.to),
                        address::encode_list(&message.cc),
                        message.rfc_message_id,
                    ],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((id, from_addr, snippet)) = row else { continue };
            let plain: Option<String> = tx
                .query_row("SELECT plain FROM bodies WHERE message_id = ?1", [id], |r| r.get(0))
                .optional()?;
            unindex(&tx, id);
            tx.execute(
                "INSERT INTO messages_fts (rowid, subject, sender, body) VALUES (?1, ?2, ?3, ?4)",
                params![
                    id,
                    message.subject,
                    format!("{} {from_addr}", message.from.name),
                    plain.filter(|plain| !plain.is_empty()).unwrap_or(snippet),
                ],
            )?;
            changed += 1;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// A folder's misread headers have been asked for, and are not to be again.
    pub fn headers_read_again(&self, mailbox: MailboxId) -> Result<()> {
        self.lock().conn.execute(
            "INSERT OR REPLACE INTO store_meta (key, value) VALUES (?1, 1)",
            [read_again_key(mailbox)],
        )?;
        Ok(())
    }
}

fn read_again_key(mailbox: MailboxId) -> String {
    format!("headers.read_again.{}", mailbox.0)
}

#[cfg(test)]
mod tests {
    use peakmail_core::{AccountId, Address};

    use super::*;
    use crate::{Query, Scope, tests::{message, store_with_mailbox}};

    fn found(store: &Store, words: &str) -> Vec<String> {
        store
            .envelopes(Scope::Everything, &Query::Text(words.into()), 10)
            .unwrap()
            .into_iter()
            .map(|e| e.subject)
            .collect()
    }

    /// What the queue is after the server has been told.
    fn push(store: &Store) {
        store.lock().conn.execute("DELETE FROM outbox", []).unwrap();
    }

    fn total(store: &Store, mailbox: MailboxId) -> u32 {
        store.mailboxes().unwrap().iter().find(|m| m.id == mailbox).unwrap().total
    }

    #[test]
    fn a_new_message_is_not_found_by_the_words_of_a_deleted_one() {
        let (store, inbox, account) = store_with_mailbox();
        let first = store.ingest(&[message(inbox, account, 1, "Walnut")]).unwrap()[0].id;
        store.delete_message(first).unwrap();
        let next = store.ingest(&[message(inbox, account, 2, "Apricot")]).unwrap()[0].id;
        assert_eq!(first, next, "SQLite gives the number out again, which is the case in question");

        assert_eq!(found(&store, "walnut"), Vec::<String>::new());
        assert_eq!(found(&store, "apricot"), ["Apricot"]);
    }

    #[test]
    fn archiving_what_all_mail_already_holds_leaves_one_message_there() {
        let (store, inbox, account) = store_with_mailbox();
        let all = store.upsert_mailbox(account, "[Gmail]/All Mail", MailboxRole::Archive).unwrap();
        let mut there = message(all, account, 900, "Roof quote");
        there.rfc_message_id = "<1@example.com>".into();
        there.flags = Flags(Flags::SEEN);
        store.ingest(&[message(inbox, account, 1, "Roof quote"), there]).unwrap();
        let id = store.envelopes(Scope::Mailbox(inbox), &Query::All, 1).unwrap()[0].id;

        store.move_message(id, all).unwrap();
        assert!(store.unconfirmed_moves(all).unwrap().is_empty(), "the server has not heard of it");
        push(&store);

        let moved = store.unconfirmed_moves(all).unwrap();
        assert_eq!(moved, [id]);
        assert_eq!(store.settle_moves(&moved, false).unwrap(), 1);
        assert_eq!(total(&store, all), 1);
        let left = &store.envelopes(Scope::Mailbox(all), &Query::All, 10).unwrap()[0];
        assert_eq!(left.id, id, "the row Undo knows");
        assert!(left.flags.has(Flags::SEEN));
        assert_eq!(store.max_uid(all).unwrap(), 900, "with the server's UID");
        assert_eq!(found(&store, "roof").len(), 1);
        assert!(store.body(id).unwrap().is_some());
    }

    #[test]
    fn a_leaving_goes_and_an_only_copy_stays() {
        let (store, inbox, account) = store_with_mailbox();
        let trash = store.upsert_mailbox(account, "Trash", MailboxRole::Trash).unwrap();
        let all = store.upsert_mailbox(account, "All", MailboxRole::Archive).unwrap();
        let mut elsewhere = message(all, account, 900, "Restored elsewhere");
        elsewhere.rfc_message_id = "<1@example.com>".into();
        store
            .ingest(&[
                message(inbox, account, 1, "Restored elsewhere"),
                message(inbox, account, 2, "The only one"),
                elsewhere,
            ])
            .unwrap();
        for row in store.envelopes(Scope::Mailbox(inbox), &Query::All, 10).unwrap() {
            store.move_message(row.id, trash).unwrap();
        }
        push(&store);

        let moved = store.unconfirmed_moves(trash).unwrap();
        assert_eq!(moved.len(), 2);
        assert_eq!(store.settle_moves(&moved, true).unwrap(), 0, "Sent and Drafts keep theirs");
        assert_eq!(store.settle_moves(&moved, false).unwrap(), 1);
        let left = store.envelopes(Scope::Mailbox(trash), &Query::All, 10).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].subject, "The only one");
    }

    /// A message sent to oneself: received in `from`, and filed here in Sent
    /// before the server has said which UID that copy has.
    fn sent_to_oneself(store: &Store, from: MailboxId, account: AccountId, gmail: bool) -> (MailboxId, MessageId) {
        let sent = store.upsert_mailbox(account, "Sent", MailboxRole::Sent).unwrap();
        let received = IncomingMessage { gm_msgid: gmail.then_some(77), ..message(from, account, 1, "To me") };
        let copy = IncomingMessage { mailbox_id: sent, uid: None, gm_msgid: None, ..received.clone() };
        store.ingest(&[copy]).unwrap();
        store.ingest(&[received]).unwrap();
        (sent, store.envelopes(Scope::Mailbox(from), &Query::All, 1).unwrap()[0].id)
    }

    #[test]
    fn deleting_for_good_on_gmail_takes_the_waiting_copy_in_sent() {
        let (store, inbox, account) = store_with_mailbox();
        let trash = store.upsert_mailbox(account, "Trash", MailboxRole::Trash).unwrap();
        let (sent, id) = sent_to_oneself(&store, inbox, account, true);
        let other = IncomingMessage { uid: None, ..message(sent, account, 2, "To someone else") };
        store.ingest(&[other]).unwrap();

        store.move_message(id, trash).unwrap();
        assert_eq!(total(&store, sent), 2, "it can be undone yet");
        store.delete_message(id).unwrap();

        assert_eq!(total(&store, trash), 0);
        let left = store.envelopes(Scope::Mailbox(sent), &Query::All, 10).unwrap();
        assert_eq!(left.iter().map(|e| e.subject.as_str()).collect::<Vec<_>>(), ["To someone else"]);
        assert!(found(&store, "me").is_empty(), "nor is it found");
    }

    #[test]
    fn the_copy_in_sent_stays_where_it_is_a_message_of_its_own() {
        // Not Gmail.
        let (store, inbox, account) = store_with_mailbox();
        let trash = store.upsert_mailbox(account, "Trash", MailboxRole::Trash).unwrap();
        let (sent, id) = sent_to_oneself(&store, inbox, account, false);
        store.move_message(id, trash).unwrap();
        store.delete_message(id).unwrap();
        assert_eq!(total(&store, sent), 1);

        // A draft that was sent leaves Drafts, on Gmail as elsewhere.
        let (store, _, account) = store_with_mailbox();
        let drafts = store.upsert_mailbox(account, "Drafts", MailboxRole::Drafts).unwrap();
        let (sent, id) = sent_to_oneself(&store, drafts, account, true);
        store.delete_message(id).unwrap();
        assert_eq!(total(&store, sent), 1);
    }

    #[test]
    fn a_message_moved_again_meanwhile_is_left_alone() {
        let (store, inbox, account) = store_with_mailbox();
        let all = store.upsert_mailbox(account, "All", MailboxRole::Archive).unwrap();
        let mut there = message(all, account, 900, "Roof quote");
        there.rfc_message_id = "<1@example.com>".into();
        store.ingest(&[message(inbox, account, 1, "Roof quote"), there]).unwrap();
        let id = store.envelopes(Scope::Mailbox(inbox), &Query::All, 1).unwrap()[0].id;
        store.move_message(id, all).unwrap();
        push(&store);
        let moved = store.unconfirmed_moves(all).unwrap();

        // Undone while the folder was being read.
        store.move_message(id, inbox).unwrap();
        assert_eq!(store.settle_moves(&moved, false).unwrap(), 0);
        assert_eq!(total(&store, inbox), 1);
    }

    #[test]
    fn a_misread_subject_is_replaced_once_and_found_by_its_words() {
        let (store, inbox, account) = store_with_mailbox();
        let mut bad = message(inbox, account, 1, "hạn m\u{FFFD}\u{FFFD}c thẻ");
        bad.to = vec![Address::new("L\u{FFFD}", "l@example.com")];
        store.ingest(&[bad.clone(), message(inbox, account, 2, "Fine")]).unwrap();
        assert_eq!(store.misread_headers(inbox).unwrap(), [1]);

        let mut good = bad.clone();
        good.subject = "hạn mức thẻ".into();
        good.to = vec![Address::new("Lý", "l@example.com")];
        // A header alone says nothing of these, which are to stay as they are.
        good.plain = String::new();
        let mut other = message(inbox, account, 2, "Some other message");
        other.rfc_message_id = "<another@example.com>".into();
        assert_eq!(store.replace_headers(inbox, &[good, other]).unwrap(), 1);

        assert_eq!(found(&store, "mức"), ["hạn mức thẻ"]);
        assert_eq!(found(&store, "pomegranate").len(), 2, "and still by its body");
        assert!(store.misread_headers(inbox).unwrap().is_empty());

        store.ingest(&[message(inbox, account, 3, "Written so \u{FFFD}")]).unwrap();
        store.headers_read_again(inbox).unwrap();
        assert!(store.misread_headers(inbox).unwrap().is_empty(), "asked for once, then taken as it is");
    }
}
