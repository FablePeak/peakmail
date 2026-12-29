//! Putting the conversations already stored right, once.
//!
//! Mail is threaded as it arrives, and what was stored keeps the conversation
//! the rules of its day put it in. Those took every message with the same
//! title for one conversation: a service that sends a notice a day under one
//! title had all of them in a single row, dated as the last. See
//! [`peakmail_core::thread`] for the rules now.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use peakmail_core::thread::{ThreadKeys, Threader};
use rusqlite::{Connection, OptionalExtension, params};

use crate::Store;

/// What says that a store was gone through under the current rules.
///
/// The second time, because the first took no notice of what Gmail had said:
/// its conversations were split, and some of them run together.
const DONE: &str = "threads.regrouped.2";

impl Store {
    /// Puts the conversations stored under earlier rules right, unless that
    /// was done. Returns how many messages moved. Mail that arrives does it as
    /// well; this is for a sync that may bring none.
    pub fn regroup(&self) -> Result<usize> {
        regroup_once(&self.lock().conn)
    }
}

/// Works out every stored message's conversation again, unless that was done.
/// Returns how many moved.
///
/// Not a migration: those run before the window shows, and this reads the
/// headers of all the mail there is.
pub(crate) fn regroup_once(conn: &Connection) -> Result<usize> {
    let done: Option<i64> =
        conn.query_row("SELECT value FROM store_meta WHERE key = ?1", [DONE], |r| r.get(0)).optional()?;
    if done.is_some() {
        return Ok(0);
    }
    let started = std::time::Instant::now();
    let tx = conn.unchecked_transaction()?;
    let moved = regroup(&tx)?;
    tx.execute("DELETE FROM store_meta WHERE key = 'threads.regrouped'", [])?;
    tx.execute("INSERT OR REPLACE INTO store_meta (key, value) VALUES (?1, 1)", [DONE])?;
    tx.commit()?;
    log::info!("conversations worked out again: {moved} messages moved, in {:?}", started.elapsed());
    Ok(moved)
}

/// What makes messages one conversation.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Together {
    /// Gmail's word for it (`X-GM-THRID`), in this account.
    Gmail(i64, i64),
    /// The [`Threader`]'s.
    Here(i64),
}

struct Stored {
    id: i64,
    /// The number it has.
    thread: i64,
    account: i64,
    gm_thrid: Option<i64>,
    /// Where the threader puts it.
    here: peakmail_core::ThreadId,
}

/// Oldest first, so that a conversation starts at its first message.
///
/// Where Gmail has said which conversation a message is in, that is the one:
/// see [`crate::gmail`]. One it has not spoken of yet, such as an answer just
/// sent from here, goes with the messages of the account it belongs with.
///
/// A conversation keeps the number most of its messages have, so what was
/// right already is not written again. Returns how many messages moved.
fn regroup(conn: &Connection) -> Result<usize> {
    let mut threader = Threader::new();
    let mut messages: Vec<Stored> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, thread_id, rfc_message_id, in_reply_to, refs, subject, date_ts, account_id, gm_thrid
             FROM messages ORDER BY date_ts, id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let in_reply_to = row.get_ref(3)?.as_str()?;
            let references: Vec<&str> = row.get_ref(4)?.as_str()?.split_whitespace().collect();
            let here = threader.assign(ThreadKeys {
                message_id: Some(row.get_ref(2)?.as_str()?),
                in_reply_to: (!in_reply_to.is_empty()).then_some(in_reply_to),
                references: &references,
                subject: row.get_ref(5)?.as_str()?,
                date: row.get(6)?,
            });
            messages.push(Stored {
                id: row.get(0)?,
                thread: row.get(1)?,
                account: row.get(7)?,
                gm_thrid: row.get(8)?,
                here,
            });
        }
    }

    // Only now is it known which of them turned out to be one. The last of
    // Gmail's conversations in each, for what Gmail has yet to speak of.
    let mut last: HashMap<(i64, i64), i64> = HashMap::new();
    for message in &mut messages {
        message.here = threader.resolve(message.here);
        if let Some(theirs) = message.gm_thrid {
            last.insert((message.account, message.here.0), theirs);
        }
    }
    let together = |message: &Stored| {
        let account = message.account;
        match message.gm_thrid.or_else(|| last.get(&(account, message.here.0)).copied()) {
            Some(theirs) => Together::Gmail(account, theirs),
            None => Together::Here(message.here.0),
        }
    };

    let mut shared: HashMap<(Together, i64), usize> = HashMap::new();
    let mut next = 0;
    for message in &messages {
        *shared.entry((together(message), message.thread)).or_default() += 1;
        next = next.max(message.thread + 1);
    }
    let mut shared: Vec<_> = shared.into_iter().collect();
    shared.sort_unstable_by_key(|&((new, old), count)| (std::cmp::Reverse(count), old, new));

    let mut number: HashMap<Together, i64> = HashMap::new();
    let mut taken = HashSet::new();
    for ((new, old), _) in shared {
        if !number.contains_key(&new) && taken.insert(old) {
            number.insert(new, old);
        }
    }

    let mut update = conn.prepare("UPDATE messages SET thread_id = ?2 WHERE id = ?1")?;
    let mut moved = 0;
    for message in &messages {
        let thread = *number.entry(together(message)).or_insert_with(|| {
            next += 1;
            next - 1
        });
        if thread != message.thread {
            update.execute(params![message.id, thread])?;
            moved += 1;
        }
    }
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::*;

    fn threads(conn: &Connection) -> Vec<i64> {
        let mut stmt = conn.prepare("SELECT thread_id FROM messages ORDER BY uid").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    #[test]
    fn what_was_stored_as_one_conversation_is_taken_apart_and_only_that_is_written() {
        let (store, inbox, account) = store_with_mailbox();
        let mail = |uid: u32, subject: &str, reply_to: &str| {
            let mut mail = message(inbox, account, uid, subject);
            mail.rfc_message_id = format!("{uid}@example.com");
            mail.in_reply_to = reply_to.into();
            mail.date = 1000 + i64::from(uid);
            mail
        };
        store
            .ingest(&[
                mail(1, "Launch", ""),
                mail(2, "Re: Launch", "1@example.com"),
                mail(3, "Your daily notice", ""),
                mail(4, "Your daily notice", ""),
                mail(5, "Your daily notice", ""),
            ])
            .unwrap();
        let this = store.lock();
        let conn = &this.conn;
        // As the old rules had it.
        conn.execute("UPDATE messages SET thread_id = 40 WHERE uid IN (1, 2)", []).unwrap();
        conn.execute("UPDATE messages SET thread_id = 50 WHERE uid > 2", []).unwrap();

        assert_eq!(regroup(conn).unwrap(), 2);
        let after = threads(conn);
        assert_eq!(after[..2], [40, 40]);
        assert_eq!(after[2..].iter().filter(|&&thread| thread == 50).count(), 1);
        assert_eq!(after[2..].iter().collect::<HashSet<_>>().len(), 3);
        assert_eq!(regroup(conn).unwrap(), 0, "it is as it should be");
    }

    #[test]
    fn what_gmail_said_is_one_conversation_stays_one() {
        let (store, inbox, account) = store_with_mailbox();
        let mail = |uid: u32, subject: &str, reply_to: &str| {
            let mut mail = message(inbox, account, uid, subject);
            mail.rfc_message_id = format!("{uid}@example.com");
            mail.in_reply_to = reply_to.into();
            mail.date = 1000 + i64::from(uid);
            mail.gm_msgid = Some(uid.into());
            mail
        };
        store
            .ingest(&[
                // One of Gmail's, which nothing in the headers says.
                mail(1, "Your code", ""),
                mail(2, "Your code", ""),
                // Two of Gmail's, which the headers say are one.
                mail(3, "Launch", ""),
                mail(4, "Re: Launch", "3@example.com"),
                // Not asked about yet.
                mail(5, "Re: Launch", "4@example.com"),
                // None of Gmail's.
                mail(6, "Lunch", ""),
            ])
            .unwrap();
        let this = store.lock();
        let conn = &this.conn;
        conn.execute("UPDATE messages SET gm_thrid = 70 WHERE uid IN (1, 2)", []).unwrap();
        conn.execute("UPDATE messages SET gm_thrid = 80 WHERE uid = 3", []).unwrap();
        conn.execute("UPDATE messages SET gm_thrid = 90 WHERE uid = 4", []).unwrap();
        // Split and run together, as the rules here alone left them.
        conn.execute("UPDATE messages SET thread_id = 10 + uid", []).unwrap();
        conn.execute("UPDATE messages SET thread_id = 13 WHERE uid IN (3, 4)", []).unwrap();

        regroup(conn).unwrap();
        let after = threads(conn);
        assert_eq!(after[0], after[1], "{after:?}");
        assert_ne!(after[2], after[3], "{after:?}");
        assert_eq!(after[3], after[4], "{after:?}");
        assert_eq!(after.iter().collect::<HashSet<_>>().len(), 4, "{after:?}");
        assert_eq!(regroup(conn).unwrap(), 0, "it is as it should be");
    }

    #[test]
    fn the_same_conversation_in_two_gmail_accounts_is_one_in_each() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[message(inbox, account, 1, "One"), message(inbox, account, 2, "Two")]).unwrap();
        let this = store.lock();
        this.conn.execute("PRAGMA foreign_keys = OFF", []).unwrap();
        this.conn.execute("UPDATE messages SET gm_thrid = 70, thread_id = 5", []).unwrap();
        this.conn.execute("UPDATE messages SET account_id = account_id + 1 WHERE uid = 2", []).unwrap();
        regroup(&this.conn).unwrap();
        let after = threads(&this.conn);
        assert_ne!(after[0], after[1], "each account's Gmail numbers its own");
    }

    #[test]
    fn a_store_is_gone_through_once() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[message(inbox, account, 1, "One")]).unwrap();
        let this = store.lock();
        this.conn.execute("UPDATE messages SET thread_id = 9", []).unwrap();
        regroup_once(&this.conn).unwrap();
        assert_eq!(threads(&this.conn), [9]);
        let done: i64 =
            this.conn.query_row("SELECT count(*) FROM store_meta WHERE key = ?1", [DONE], |r| r.get(0)).unwrap();
        assert_eq!(done, 1);
    }

    #[test]
    fn a_message_that_joins_two_stored_conversations_moves_both_into_one() {
        let (store, inbox, account) = store_with_mailbox();
        let mail = |uid: u32, references: &[&str]| {
            let mut mail = message(inbox, account, uid, &format!("Subject {uid}"));
            mail.rfc_message_id = format!("{uid}@example.com");
            mail.references = references.iter().map(|id| id.to_string()).collect();
            mail
        };
        store.ingest(&[mail(1, &[]), mail(2, &[])]).unwrap();
        store.ingest(&[mail(3, &["1@example.com", "2@example.com"])]).unwrap();
        let after = threads(&store.lock().conn);
        assert_eq!(after.iter().collect::<HashSet<_>>().len(), 1, "{after:?}");
    }
}
