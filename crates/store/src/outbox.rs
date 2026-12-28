//! The queue of changes owed to the server.
//!
//! Archiving a message is two writes, not one: the local row moves so the list
//! updates in the same frame, and a note goes in here so the same thing
//! eventually happens on IMAP. Without the second write the first is a lie —
//! the next sync pulls the message back into the inbox and the archive
//! silently undoes itself, which is the failure that costs people trust in a
//! mail client faster than a missing feature ever does.
//!
//! Two things make this a queue rather than a network call:
//!
//! * **Offline.** Mail gets read on a train. An action taken with no
//!   connection has to survive until there is one.
//! * **Ordering.** Flagging a message and then moving it are two operations on
//!   the same message in two different folders. Replayed out of order the
//!   second one addresses a UID that no longer exists there.
//!
//! Everything stored here is in *server* coordinates — a folder path and a
//! UID, captured at the moment the action was taken — not local row ids. The
//! local move destroys the UID (a message has a different one in every folder)
//! and the local delete destroys the row, so by the time this is drained there
//! is nothing left to look up.

use anyhow::Result;
use peakmail_core::{AccountId, Flags, MailboxId, MessageId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::Store;

/// How many times an operation is tried before it stops being retried.
///
/// It is kept rather than dropped: a move that never reached the server is
/// something the person who made it should be able to find out about, and a
/// silently discarded one is indistinguishable from one that worked.
pub const MAX_ATTEMPTS: u32 = 5;

/// What is owed to the server for one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpKind {
    /// Turn these flags on and those off, and no other: what the server has of
    /// the rest may be newer than what is here. All of them used to be sent,
    /// so reading a message here took off the star it had just been given on
    /// a phone.
    Flags { set: Flags, clear: Flags },
    /// Move to another folder in the same account, by path.
    Move { to: String },
    /// Really delete: `\Deleted` and an expunge.
    Delete,
}

impl OpKind {
    /// The discriminant as it is stored, so a value never depends on the
    /// order of the enum.
    fn tag(&self) -> &'static str {
        match self {
            OpKind::Flags { .. } => "flags",
            OpKind::Move { .. } => "move",
            OpKind::Delete => "delete",
        }
    }
}

/// One queued operation, ready to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOp {
    pub id: i64,
    pub account_id: AccountId,
    /// The folder the UID lives in, as the server spells it.
    pub folder: String,
    /// Zero when it was not known, which is the case for a message that had been
    /// moved and not yet heard its new UID. Undoing an archive is the everyday
    /// one: the message is in the archive on the server by the time this runs,
    /// under a number nobody here has been told.
    pub uid: u32,
    /// The message's `Message-ID`, which finds it when the UID cannot, and
    /// says which operations are about the same message.
    pub rfc_message_id: String,
    pub kind: OpKind,
    /// How many times this has been handed out, including now.
    pub attempts: u32,
}

/// An operation that ran out of attempts, for the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedOp {
    pub account_id: AccountId,
    pub folder: String,
    pub kind: OpKind,
    pub last_error: String,
}

impl Store {
    /// Queues a flag change for a message, given its server coordinates.
    ///
    /// Called from inside the store's own writes rather than by the UI: the
    /// UID is read off the row being changed, and after `move_message` or
    /// `delete_message` there is no row left to read it from.
    ///
    /// `before` and `after` are the message's flags; what differs is owed.
    pub(crate) fn queue_flags(tx: &Transaction<'_>, id: MessageId, before: Flags, after: Flags) -> Result<()> {
        let set = Flags(after.0 & !before.0 & Flags::PUSHED);
        let clear = Flags(before.0 & !after.0 & Flags::PUSHED);
        if set.0 | clear.0 == 0 {
            return Ok(());
        }
        let Some(at) = coordinates(tx, id)?.filter(|at| at.uid > 0) else { return Ok(()) };
        queue(tx, &at, OpKind::Flags { set, clear })
    }

    pub(crate) fn queue_move(tx: &Transaction<'_>, id: MessageId, to: MailboxId) -> Result<()> {
        let Some(at) = coordinates(tx, id)? else { return Ok(()) };
        let target: Option<String> = tx
            .query_row("SELECT path FROM mailboxes WHERE id = ?1", [to.0], |r| r.get(0))
            .optional()?;
        // A destination with no path is not a folder anything can be moved
        // into; the local move still stands, and the next sync will correct
        // it.
        let Some(target) = target else { return Ok(()) };
        if target == at.folder {
            return Ok(());
        }
        queue(tx, &at, OpKind::Move { to: target })
    }

    pub(crate) fn queue_delete(tx: &Transaction<'_>, id: MessageId) -> Result<()> {
        let Some(at) = coordinates(tx, id)? else { return Ok(()) };
        queue(tx, &at, OpKind::Delete)
    }

    /// Hands out the work owed for one account, oldest first, and counts each
    /// row as attempted.
    ///
    /// Claiming on read rather than on success is what keeps a crash mid-drain
    /// from replaying the same operation forever, and it is why coalescing
    /// below only touches rows nobody has taken yet.
    pub fn claim_pending(&self, account_id: AccountId, limit: usize) -> Result<Vec<PendingOp>> {
        let mut this = self.lock();
        let tx = this.conn.transaction()?;

        let ops = {
            let mut stmt = tx.prepare(
                "SELECT id, account_id, folder, uid, kind, flags, target, attempts, rfc_message_id
                 FROM outbox
                 WHERE account_id = ?1 AND attempts < ?2
                 ORDER BY id
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![account_id.0, MAX_ATTEMPTS, limit as i64], read_op)?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        for op in &ops {
            tx.execute("UPDATE outbox SET attempts = attempts + 1 WHERE id = ?1", [op.id])?;
        }
        tx.commit()?;

        // The value handed back is what the row now says, not what it said
        // when it was read.
        Ok(ops.into_iter().map(|mut op| {
            op.attempts += 1;
            op
        }).collect())
    }

    /// Whether anything at all is waiting, without claiming it.
    ///
    /// Cheap enough to ask before opening a connection, which is the point:
    /// most syncs owe the server nothing.
    pub fn pending_count(&self, account_id: AccountId) -> Result<usize> {
        let this = self.lock();
        let count: i64 = this.conn.query_row(
            "SELECT COUNT(*) FROM outbox WHERE account_id = ?1 AND attempts < ?2",
            params![account_id.0, MAX_ATTEMPTS],
            |r| r.get(0),
        )?;
        Ok(count as usize)
    }

    /// The operation reached the server. Nothing more is owed.
    pub fn op_done(&self, id: i64) -> Result<()> {
        let this = self.lock();
        this.conn.execute("DELETE FROM outbox WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The operation did not reach the server, with the reason.
    ///
    /// The attempt was already counted when the row was claimed, so this only
    /// records why — a failure that never returns here (a crash, a dropped
    /// connection) still counts, which is what stops a poisoned operation
    /// from retrying forever.
    pub fn op_failed(&self, id: i64, error: &str) -> Result<()> {
        let this = self.lock();
        this.conn.execute(
            "UPDATE outbox SET last_error = ?2 WHERE id = ?1",
            params![id, truncate(error)],
        )?;
        Ok(())
    }

    /// The operation was not tried after all: the connection was gone before
    /// its turn came.
    pub fn op_untried(&self, id: i64) -> Result<()> {
        let this = self.lock();
        this.conn.execute("UPDATE outbox SET attempts = MAX(0, attempts - 1) WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Operations that have run out of attempts, so the UI can say so.
    pub fn failed_ops(&self) -> Result<Vec<FailedOp>> {
        let this = self.lock();
        let mut stmt = this.conn.prepare(
            "SELECT id, account_id, folder, uid, kind, flags, target, attempts, rfc_message_id, last_error
             FROM outbox
             WHERE attempts >= ?1
             ORDER BY id",
        )?;
        let rows = stmt.query_map([MAX_ATTEMPTS], |row| {
            let op = read_op(row)?;
            Ok(FailedOp {
                account_id: op.account_id,
                folder: op.folder,
                kind: op.kind,
                last_error: row.get(9)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forgets everything queued for an account.
    ///
    /// For the case where the queue itself is the problem — a folder that no
    /// longer exists, a server that rejects an operation it will never
    /// accept — so the person can stop being told about it.
    pub fn clear_outbox(&self, account_id: AccountId) -> Result<usize> {
        let this = self.lock();
        Ok(this.conn.execute("DELETE FROM outbox WHERE account_id = ?1", [account_id.0])?)
    }
}

/// Where a message lives on the server.
struct Coordinates {
    account_id: AccountId,
    folder: String,
    /// Zero when only the `Message-ID` is known.
    uid: u32,
    rfc_message_id: String,
}

/// Where a message lives on the server, or `None` if nothing can say.
///
/// A row with no UID has been moved here and its new folder not synced since,
/// or was sent a moment ago. Its folder is still right by the time an
/// operation queued now runs, because the move that put it there is ahead in
/// the queue; within the folder its `Message-ID` finds it.
fn coordinates(tx: &Transaction<'_>, id: MessageId) -> Result<Option<Coordinates>> {
    let row: Option<(i64, String, Option<i64>, String)> = tx
        .query_row(
            "SELECT m.account_id, b.path, m.uid, m.rfc_message_id
             FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
             WHERE m.id = ?1",
            [id.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    Ok(row.and_then(|(account_id, folder, uid, rfc_message_id)| {
        let account_id = AccountId(account_id);
        match uid {
            Some(uid) if uid > 0 => {
                Some(Coordinates { account_id, folder, uid: uid as u32, rfc_message_id })
            }
            _ if !rfc_message_id.is_empty() => Some(Coordinates { account_id, folder, uid: 0, rfc_message_id }),
            _ => None,
        }
    }))
}

/// Whether the message with this UID has been moved out of the folder or
/// deleted here, and the server has not been told yet.
///
/// A sync that is under way reads the folder on a connection of its own, and
/// is handed such a message as if it were new. One the server has refused too
/// often is not leaving any more: it is there, and is shown.
pub(crate) fn is_leaving(conn: &Connection, mailbox: MailboxId, uid: u32) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (
                 SELECT 1 FROM outbox o JOIN mailboxes b
                   ON b.id = ?1 AND b.path = o.folder AND b.account_id = o.account_id
                 WHERE o.uid = ?2 AND o.uid > 0 AND o.kind IN ('move', 'delete') AND o.attempts < ?3
             )",
        )?
        .query_row(params![mailbox.0, uid, MAX_ATTEMPTS], |r| r.get(0))?)
}

/// Appends an operation, or folds it into the one already at the end.
///
/// Coalescing is only ever right for flags, and only when the newest thing
/// queued for that message is also a flag change: pressing `u` five times owes
/// the server one `STORE`, but a flag change queued *after* a move belongs in
/// the destination folder and must not be folded back into the source.
fn queue(tx: &Transaction<'_>, at: &Coordinates, kind: OpKind) -> Result<()> {
    let Coordinates { account_id, folder, uid, rfc_message_id } = at;
    if let OpKind::Flags { set, clear } = &kind {
        // By account as well: every account has an INBOX, and a message 42
        // in it.
        let last: Option<PendingOp> = tx
            .query_row(
                "SELECT id, account_id, folder, uid, kind, flags, target, attempts, rfc_message_id
                 FROM outbox
                 WHERE folder = ?1 AND uid = ?2 AND account_id = ?3 AND attempts = 0
                 ORDER BY id DESC LIMIT 1",
                params![folder, uid, account_id.0],
                read_op,
            )
            .optional()?;
        if let Some(PendingOp { id, kind: OpKind::Flags { set: was_set, clear: was_clear }, .. }) = last {
            let both = (Flags(was_set.0 & !clear.0 | set.0), Flags(was_clear.0 & !set.0 | clear.0));
            tx.execute(
                "UPDATE outbox SET flags = ?2, target = ?3, queued_at = ?4 WHERE id = ?1",
                params![id, both.0.0, both.1.0.to_string(), now()],
            )?;
            return Ok(());
        }
    }

    let (flags, target) = match &kind {
        // What is turned off goes where a move has its folder.
        OpKind::Flags { set, clear } => (set.0 as i64, clear.0.to_string()),
        OpKind::Move { to } => (0, to.clone()),
        OpKind::Delete => (0, String::new()),
    };

    tx.execute(
        "INSERT INTO outbox (account_id, folder, uid, kind, flags, target, queued_at, rfc_message_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![account_id.0, folder, uid, kind.tag(), flags, target, now(), rfc_message_id],
    )?;
    Ok(())
}

fn read_op(row: &Row<'_>) -> rusqlite::Result<PendingOp> {
    let tag: String = row.get(4)?;
    let kind = match tag.as_str() {
        "move" => OpKind::Move { to: row.get(6)? },
        "delete" => OpKind::Delete,
        // Queued by a version before 0.4.0, it says what all of the flags are.
        _ => {
            let set = Flags(row.get::<_, i64>(5)? as u32 & Flags::PUSHED);
            let clear = row.get::<_, String>(6)?.parse().unwrap_or(Flags::PUSHED & !set.0);
            OpKind::Flags { set, clear: Flags(clear) }
        }
    };

    Ok(PendingOp {
        id: row.get(0)?,
        account_id: AccountId(row.get(1)?),
        folder: row.get(2)?,
        uid: row.get::<_, i64>(3)? as u32,
        kind,
        attempts: row.get::<_, i64>(7)? as u32,
        rfc_message_id: row.get(8)?,
    })
}

pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Server errors can be long; the column is for a person reading a status
/// line, not a log.
fn truncate(error: &str) -> String {
    const LIMIT: usize = 300;
    match error.char_indices().nth(LIMIT) {
        Some((cut, _)) => format!("{}\u{2026}", &error[..cut]),
        None => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IncomingMessage;
    use peakmail_core::{Address, MailboxRole};

    /// An account with an inbox and an archive, and one message in the inbox.
    fn store() -> (Store, AccountId, MailboxId, MailboxId, MessageId) {
        let store = Store::in_memory().unwrap();
        let account = store.add_account("Test", "me@example.com", 0).unwrap();
        let inbox = store.upsert_mailbox(account, "INBOX", MailboxRole::Inbox).unwrap();
        let archive = store.upsert_mailbox(account, "Archive", MailboxRole::Archive).unwrap();

        store
            .ingest(&[IncomingMessage {
                account_id: account,
                mailbox_id: inbox,
                uid: Some(42),
                rfc_message_id: "<one@example.com>".into(),
                from: Address::new("Ana", "ana@example.com"),
                subject: "Hello".into(),
                date: 1_700_000_000,
                plain: "text".into(),
                ..Default::default()
            }])
            .unwrap();

        let id = store.envelopes(crate::Scope::Mailbox(inbox), &Default::default(), 10).unwrap()[0].id;
        (store, account, inbox, archive, id)
    }

    fn turned(set: u32, clear: u32) -> OpKind {
        OpKind::Flags { set: Flags(set), clear: Flags(clear) }
    }

    fn claim(store: &Store, account: AccountId) -> Vec<PendingOp> {
        store.claim_pending(account, 100).unwrap()
    }

    #[test]
    fn changing_flags_owes_the_server_a_store() {
        let (store, account, _, _, id) = store();
        store.set_flags(id, Flags(Flags::SEEN)).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].folder, "INBOX");
        assert_eq!(ops[0].uid, 42);
        assert_eq!(ops[0].kind, turned(Flags::SEEN, 0));
    }

    #[test]
    fn changing_one_flag_leaves_a_messages_others_alone() {
        let (store, account, _, _, id) = store();
        store.set_flags(id, Flags(Flags::FLAGGED | Flags::ANSWERED)).unwrap();
        store.change_flags(id, Flags::SEEN, 0).unwrap();
        store.change_flags(id, 0, Flags::ANSWERED).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].kind, turned(Flags::FLAGGED | Flags::SEEN, Flags::ANSWERED));

        // A message that has gone since is nothing to change.
        store.change_flags(MessageId(987_654), Flags::SEEN, 0).unwrap();
    }

    #[test]
    fn two_accounts_with_the_same_numbers_do_not_share_a_change() {
        let (store, account, _, _, id) = store();
        let other = store.add_account("Other", "other@example.com", 1).unwrap();
        let inbox = store.upsert_mailbox(other, "INBOX", MailboxRole::Inbox).unwrap();
        store.ingest(&[IncomingMessage {
            account_id: other,
            mailbox_id: inbox,
            uid: Some(42),
            rfc_message_id: "<theirs@example.com>".into(),
            date: 1,
            ..Default::default()
        }]).unwrap();
        let theirs = store.envelopes(crate::Scope::Mailbox(inbox), &Default::default(), 10).unwrap()[0].id;

        store.change_flags(theirs, Flags::SEEN, 0).unwrap();
        store.change_flags(id, Flags::FLAGGED, 0).unwrap();
        // What the server says of one is not held back by the other's.
        assert_eq!(claim(&store, other)[0].kind, turned(Flags::SEEN, 0));
        assert_eq!(claim(&store, account)[0].kind, turned(Flags::FLAGGED, 0));
    }

    #[test]
    fn a_change_nobody_got_to_is_not_counted_as_tried() {
        let (store, account, _, _, id) = store();
        store.change_flags(id, Flags::SEEN, 0).unwrap();
        for _ in 0..3 * MAX_ATTEMPTS {
            let op = claim(&store, account).pop().expect("still owed");
            store.op_untried(op.id).unwrap();
        }
        assert_eq!(store.pending_count(account).unwrap(), 1);
    }

    #[test]
    fn a_change_queued_before_0_3_6_says_all_of_the_flags() {
        let (store, account, ..) = store();
        store
            .lock()
            .conn
            .execute(
                "INSERT INTO outbox (account_id, folder, uid, kind, flags, target, queued_at)
                 VALUES (?1, 'INBOX', 42, 'flags', ?2, '', 1)",
                params![account.0, Flags::SEEN],
            )
            .unwrap();
        assert_eq!(claim(&store, account)[0].kind, turned(Flags::SEEN, Flags::FLAGGED | Flags::ANSWERED));
    }

    #[test]
    fn bulk_flags_keep_each_messages_bits_and_skip_missing_rows() {
        let (store, account, inbox, _, first) = store();
        store.ingest(&[IncomingMessage {
            account_id: account,
            mailbox_id: inbox,
            uid: Some(43),
            rfc_message_id: "<two@example.com>".into(),
            date: 1_700_000_001,
            ..Default::default()
        }]).unwrap();
        let second = store.envelopes(crate::Scope::Mailbox(inbox), &Default::default(), 10).unwrap()[0].id;
        store.set_flags(first, Flags(Flags::FLAGGED | Flags::ANSWERED)).unwrap();
        store.change_flags_batch(&[first, MessageId(-1), second], Flags::SEEN, Flags::ANSWERED).unwrap();
        let ops = claim(&store, account);
        assert_eq!(ops.len(), 2);
        assert!(ops.iter().any(|op| op.uid == 42 && op.kind == turned(Flags::SEEN | Flags::FLAGGED, Flags::ANSWERED)));
        assert!(ops.iter().any(|op| op.uid == 43 && op.kind == turned(Flags::SEEN, 0)));
    }

    #[test]
    fn the_folder_a_message_is_in_can_be_asked_for() {
        let (store, _, inbox, archive, id) = store();
        assert_eq!(store.mailbox_of(id).unwrap(), Some(inbox));
        store.move_message(id, archive).unwrap();
        assert_eq!(store.mailbox_of(id).unwrap(), Some(archive));
        assert_eq!(store.mailbox_of(MessageId(987_654)).unwrap(), None);
    }

    #[test]
    fn toggling_a_flag_repeatedly_owes_the_server_one_store() {
        // Pressing `u` five times is one change of mind, not five round
        // trips, and the queue should say what the message ended up as.
        let (store, account, _, _, id) = store();
        for _ in 0..3 {
            store.set_flags(id, Flags(Flags::SEEN)).unwrap();
            store.set_flags(id, Flags::default()).unwrap();
        }
        store.set_flags(id, Flags(Flags::FLAGGED)).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 1, "one message, one pending flag change");
        assert_eq!(ops[0].kind, turned(Flags::FLAGGED, Flags::SEEN));
    }

    #[test]
    fn a_flag_change_after_a_move_is_not_folded_back_into_the_old_folder() {
        // The move is the point of no return: anything queued after it is
        // about a message that no longer exists at that UID. Folding a later
        // flag change into the earlier entry would send it to the folder the
        // message just left.
        let (store, account, _, archive, id) = store();
        store.set_flags(id, Flags(Flags::SEEN)).unwrap();
        store.move_message(id, archive).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].kind, turned(Flags::SEEN, 0));
        assert_eq!(ops[1].kind, OpKind::Move { to: "Archive".into() });
        assert_eq!(ops[1].folder, "INBOX", "moves are addressed from the source");
    }

    #[test]
    fn a_move_captures_the_uid_the_local_row_is_about_to_lose() {
        // The reason the queue is written inside the store's own transaction
        // rather than by the caller afterwards: one statement later there is
        // no UID left to record.
        let (store, account, _, archive, id) = store();
        store.move_message(id, archive).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 1);
        assert_eq!((ops[0].folder.as_str(), ops[0].uid), ("INBOX", 42));
        assert_eq!(ops[0].kind, OpKind::Move { to: "Archive".into() });
    }

    #[test]
    fn undoing_a_move_is_owed_to_the_server_too() {
        // The archive may have reached the server already. Putting the message
        // back only here would leave it archived everywhere else, and here as
        // well once the folders are next compared.
        let (store, account, inbox, archive, id) = store();
        store.move_message(id, archive).unwrap();
        store.move_message(id, inbox).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 2);
        assert_eq!((ops[1].folder.as_str(), ops[1].uid), ("Archive", 0));
        assert!(!ops[1].rfc_message_id.is_empty(), "the only name it has there");
        assert_eq!(ops[1].kind, OpKind::Move { to: "INBOX".into() });
    }

    #[test]
    fn deleting_a_message_leaves_the_instruction_behind() {
        // The row is gone and the outbox row must not go with it — it is now
        // the only record that the deletion was ever asked for.
        let (store, account, _, _, id) = store();
        store.delete_message(id).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].kind, OpKind::Delete);
        assert_eq!(ops[0].uid, 42);
    }

    /// What the server hands over for a message it has not been told about.
    fn from_server(store: &Store, mailbox: MailboxId, gm_msgid: Option<u64>) -> usize {
        let account = store.mailboxes().unwrap().into_iter().find(|m| m.id == mailbox).unwrap().account_id;
        store
            .ingest(&[IncomingMessage {
                account_id: account,
                mailbox_id: mailbox,
                uid: Some(42),
                rfc_message_id: "<one@example.com>".into(),
                date: 1_700_000_000,
                gm_msgid,
                ..Default::default()
            }])
            .unwrap()
            .len()
    }

    fn listed(store: &Store, mailbox: MailboxId) -> usize {
        store.envelopes(crate::Scope::Mailbox(mailbox), &Default::default(), 10).unwrap().len()
    }

    #[test]
    fn a_deleted_message_does_not_come_back_while_the_server_still_has_it() {
        // A sync under way reads the folder on its own connection, a few
        // seconds ahead of the deletion.
        let (store, account, inbox, _, id) = store();
        store.delete_message(id).unwrap();
        assert_eq!(from_server(&store, inbox, None), 0);
        assert_eq!(listed(&store, inbox), 0);

        // The same while the deletion is on the wire, and after it failed once.
        let op = claim(&store, account).remove(0);
        assert_eq!(from_server(&store, inbox, None), 0);
        store.op_failed(op.id, "connection lost").unwrap();
        assert_eq!(from_server(&store, inbox, None), 0);
        assert_eq!(listed(&store, inbox), 0);
    }

    #[test]
    fn a_moved_message_is_not_listed_where_it_came_from_as_well() {
        let (store, account, inbox, archive, id) = store();
        store.move_message(id, archive).unwrap();
        assert_eq!(from_server(&store, inbox, Some(77)), 0);
        assert_eq!((listed(&store, inbox), listed(&store, archive)), (0, 1));

        // Gmail lists by its own ids first, which is another way in.
        assert_eq!(from_server(&store, archive, Some(77)), 0);
        let (copied, missing) = store.copy_gmail(account, inbox, &[(42, Flags::default(), 77)]).unwrap();
        assert!(copied.is_empty() && missing.is_empty(), "nor asked for again");
        assert_eq!((listed(&store, inbox), listed(&store, archive)), (0, 1));
    }

    #[test]
    fn a_message_the_server_would_not_delete_is_shown_again() {
        // Given up on, so it is still there, and hiding it would say otherwise.
        let (store, account, inbox, _, id) = store();
        store.delete_message(id).unwrap();
        for _ in 0..MAX_ATTEMPTS {
            let op = claim(&store, account).remove(0);
            store.op_failed(op.id, "server said no").unwrap();
        }
        assert_eq!(from_server(&store, inbox, None), 1);
        assert_eq!(listed(&store, inbox), 1);
    }

    fn server_total(store: &Store, mailbox: MailboxId) -> u32 {
        store.mailboxes().unwrap().into_iter().find(|m| m.id == mailbox).unwrap().server_total
    }

    #[test]
    fn what_was_deleted_is_not_counted_as_still_to_download() {
        let (store, account, inbox, _, id) = store();
        store.set_server_total(inbox, 9).unwrap();
        store.delete_message(id).unwrap();
        assert_eq!(server_total(&store, inbox), 8);

        // Asked again before the deletion got there, the server says nine.
        store.set_server_total(inbox, 9).unwrap();
        assert_eq!(server_total(&store, inbox), 8);

        let op = claim(&store, account).remove(0);
        store.op_done(op.id).unwrap();
        store.set_server_total(inbox, 8).unwrap();
        assert_eq!(server_total(&store, inbox), 8);
    }

    #[test]
    fn a_message_moved_out_leaves_the_servers_number_and_one_only_here_does_not() {
        let (store, _, inbox, archive, id) = store();
        store.set_server_total(inbox, 1).unwrap();
        store.set_server_total(archive, 5).unwrap();
        // Dropped on its own folder, it goes nowhere.
        store.move_message(id, inbox).unwrap();
        assert_eq!(server_total(&store, inbox), 1);

        let (store, _, inbox, archive, id) = self::store();
        store.set_server_total(inbox, 1).unwrap();
        store.set_server_total(archive, 5).unwrap();
        store.move_message(id, archive).unwrap();
        assert_eq!((server_total(&store, inbox), server_total(&store, archive)), (0, 5));
        // It came to the archive after the server was asked about it.
        store.delete_message(id).unwrap();
        assert_eq!(server_total(&store, archive), 5);
    }

    #[test]
    fn a_message_the_server_has_never_seen_owes_it_nothing() {
        let (store, account, inbox, _, _) = store();
        store
            .ingest(&[IncomingMessage {
                account_id: account,
                mailbox_id: inbox,
                uid: None,
                rfc_message_id: "<local@example.com>".into(),
                subject: "Local only".into(),
                date: 1,
                ..Default::default()
            }])
            .unwrap();

        let local = store
            .envelopes(crate::Scope::Mailbox(inbox), &Default::default(), 10)
            .unwrap()
            .into_iter()
            .find(|e| e.subject == "Local only")
            .unwrap();

        store.set_flags(local.id, Flags(Flags::SEEN)).unwrap();
        assert!(claim(&store, account).is_empty());
    }

    #[test]
    fn claiming_counts_the_attempt_so_a_crash_cannot_replay_forever() {
        let (store, account, _, archive, id) = store();
        store.move_message(id, archive).unwrap();

        for expected in 1..=MAX_ATTEMPTS {
            let ops = claim(&store, account);
            assert_eq!(ops.len(), 1, "attempt {expected}");
            assert_eq!(ops[0].attempts, expected);
            store.op_failed(ops[0].id, "server said no").unwrap();
        }

        assert!(claim(&store, account).is_empty(), "gives up after {MAX_ATTEMPTS}");
        assert_eq!(store.pending_count(account).unwrap(), 0);

        // Kept, not dropped: an action that never reached the server is
        // something its owner is entitled to find out about.
        let failed = store.failed_ops().unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].kind, OpKind::Move { to: "Archive".into() });
        assert_eq!(failed[0].last_error, "server said no");
    }

    #[test]
    fn a_claimed_operation_is_not_altered_underneath_the_drain() {
        // Coalescing touches only what nobody has taken. Folding a new value
        // into an entry that is already on the wire would lose it the moment
        // that entry completes and is deleted.
        let (store, account, _, _, id) = store();
        store.set_flags(id, Flags(Flags::SEEN)).unwrap();

        let claimed = claim(&store, account);
        assert_eq!(claimed.len(), 1);

        store.set_flags(id, Flags(Flags::FLAGGED)).unwrap();
        store.op_done(claimed[0].id).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 1, "the second change survived the first completing");
        assert_eq!(ops[0].kind, turned(Flags::FLAGGED, Flags::SEEN));
    }

    #[test]
    fn marking_everything_read_queues_only_what_is_actually_unread() {
        let (store, account, inbox, _, id) = store();
        store
            .ingest(&[IncomingMessage {
                account_id: account,
                mailbox_id: inbox,
                uid: Some(43),
                rfc_message_id: "<two@example.com>".into(),
                subject: "Second".into(),
                date: 2,
                flags: Flags(Flags::SEEN),
                ..Default::default()
            }])
            .unwrap();

        // The first message is unread; the second arrived read.
        let _ = id;
        store.mark_all_read(crate::Scope::Mailbox(inbox), None).unwrap();

        let ops = claim(&store, account);
        assert_eq!(ops.len(), 1, "only the unread one owes the server anything");
        assert_eq!(ops[0].uid, 42);
        assert_eq!(ops[0].kind, turned(Flags::SEEN, 0));
    }

    #[test]
    fn removing_an_account_takes_its_queue_with_it() {
        let (store, account, _, archive, id) = store();
        store.move_message(id, archive).unwrap();
        store.delete_account(account).unwrap();
        assert!(claim(&store, account).is_empty());
    }
}
