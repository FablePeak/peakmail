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

/// What says that a store was gone through under the current rules.
const DONE: &str = "threads.regrouped";

/// Works out every stored message's conversation again, unless that was done.
///
/// Not a migration: those run before the window shows, and this reads the
/// headers of all the mail there is.
pub(crate) fn regroup_once(conn: &Connection) -> Result<()> {
    let done: Option<i64> =
        conn.query_row("SELECT value FROM store_meta WHERE key = ?1", [DONE], |r| r.get(0)).optional()?;
    if done.is_some() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let tx = conn.unchecked_transaction()?;
    let moved = regroup(&tx)?;
    tx.execute("INSERT OR REPLACE INTO store_meta (key, value) VALUES (?1, 1)", [DONE])?;
    tx.commit()?;
    log::info!("conversations worked out again: {moved} messages moved, in {:?}", started.elapsed());
    Ok(())
}

/// Oldest first, so that a conversation starts at its first message.
///
/// A conversation keeps the number most of its messages have, so what was
/// right already is not written again. Returns how many messages moved.
fn regroup(conn: &Connection) -> Result<usize> {
    let mut threader = Threader::new();
    let mut messages: Vec<(i64, i64, peakmail_core::ThreadId)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, thread_id, rfc_message_id, in_reply_to, refs, subject, date_ts
             FROM messages ORDER BY date_ts, id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let in_reply_to = row.get_ref(3)?.as_str()?;
            let references: Vec<&str> = row.get_ref(4)?.as_str()?.split_whitespace().collect();
            let thread = threader.assign(ThreadKeys {
                message_id: Some(row.get_ref(2)?.as_str()?),
                in_reply_to: (!in_reply_to.is_empty()).then_some(in_reply_to),
                references: &references,
                subject: row.get_ref(5)?.as_str()?,
                date: row.get(6)?,
            });
            messages.push((row.get(0)?, row.get(1)?, thread));
        }
    }

    // Only now is it known which of them turned out to be one.
    let mut shared: HashMap<(i64, i64), usize> = HashMap::new();
    let mut next = 0;
    for (_, old, new) in &mut messages {
        *new = threader.resolve(*new);
        *shared.entry((new.0, *old)).or_default() += 1;
        next = next.max(*old + 1);
    }
    let mut shared: Vec<_> = shared.into_iter().collect();
    shared.sort_unstable_by_key(|&((new, old), count)| (std::cmp::Reverse(count), old, new));

    let mut number: HashMap<i64, i64> = HashMap::new();
    let mut taken = HashSet::new();
    for ((new, old), _) in shared {
        if !number.contains_key(&new) && taken.insert(old) {
            number.insert(new, old);
        }
    }

    let mut update = conn.prepare("UPDATE messages SET thread_id = ?2 WHERE id = ?1")?;
    let mut moved = 0;
    for (id, old, new) in messages {
        let thread = *number.entry(new.0).or_insert_with(|| {
            next += 1;
            next - 1
        });
        if thread != old {
            update.execute(params![id, thread])?;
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
