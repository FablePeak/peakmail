//! What changed in a message list since it was read.
//!
//! A large inbox takes a few hundred milliseconds to read and as many
//! megabytes to pass through, and one message arriving, or being read on the
//! phone, changes one row of it. So the store notes which conversations are
//! touched, whoever touches them, and a list on screen asks for those.
//!
//! Noted by triggers in the store's own connection, the only one that writes,
//! in tables that are gone when it closes.

use std::collections::HashSet;

use anyhow::Result;
use peakmail_core::{Envelope, ThreadId};
use rusqlite::{Connection, params};

use crate::{Query, Scope, Store, query_conversations, query_envelopes};

/// More conversations than this, and the list is as well read whole.
const MOST: usize = 500;

/// How many are remembered before all are forgotten, and every list there is
/// has to be read whole once.
const REMEMBERED: i64 = 20_000;

/// The moment a list was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListMark(i64);

/// What to do to a list to have it as it is now.
#[derive(Debug)]
pub struct ListChanges {
    /// The conversations that may have changed. Their rows go.
    pub threads: Vec<ThreadId>,
    /// And these come, newest first.
    pub rows: Vec<Envelope>,
    pub mark: ListMark,
}

/// Starts taking notes on a connection.
///
/// `DELETE` and `INSERT` and not `INSERT OR REPLACE`: how a statement settles
/// conflicts goes for the triggers it sets off too, and one that ignores them
/// would leave the old note standing.
pub(crate) fn watch(conn: &Connection) -> Result<()> {
    let note = |row: &str| {
        format!(
            "DELETE FROM touched WHERE thread = {row}.thread_id;
             INSERT INTO touched SELECT {row}.thread_id, now FROM touched_clock;"
        )
    };
    let (new, old) = (note("NEW"), note("OLD"));
    let forget = "UPDATE touched_clock SET since = now;";
    conn.execute_batch(&format!(
        "CREATE TEMP TABLE touched (thread INTEGER PRIMARY KEY, at INTEGER NOT NULL);
         CREATE TEMP TABLE touched_clock (now INTEGER NOT NULL, since INTEGER NOT NULL);
         INSERT INTO touched_clock VALUES (1, 0);

         CREATE TEMP TRIGGER touched_by_insert AFTER INSERT ON main.messages BEGIN {new} END;
         CREATE TEMP TRIGGER touched_by_delete AFTER DELETE ON main.messages BEGIN {old} END;
         CREATE TEMP TRIGGER touched_by_update
         AFTER UPDATE OF mailbox_id, thread_id, from_name, from_addr, subject, date_ts, snippet,
                         flags, size, has_attachments, category ON main.messages
         WHEN (OLD.mailbox_id, OLD.thread_id, OLD.from_name, OLD.from_addr, OLD.subject, OLD.date_ts,
               OLD.snippet, OLD.flags, OLD.size, OLD.has_attachments, OLD.category)
              IS NOT (NEW.mailbox_id, NEW.thread_id, NEW.from_name, NEW.from_addr, NEW.subject,
                      NEW.date_ts, NEW.snippet, NEW.flags, NEW.size, NEW.has_attachments,
                      NEW.category)
         BEGIN {old} {new} END;

         -- Which folders are inboxes decides what some lists are made of.
         CREATE TEMP TRIGGER folders_insert AFTER INSERT ON main.mailboxes BEGIN {forget} END;
         CREATE TEMP TRIGGER folders_delete AFTER DELETE ON main.mailboxes BEGIN {forget} END;
         CREATE TEMP TRIGGER folders_update AFTER UPDATE OF role ON main.mailboxes
         WHEN OLD.role IS NOT NEW.role BEGIN {forget} END;",
    ))?;
    Ok(())
}

/// Takes the time, so that whatever is touched from here on comes after it.
fn mark(conn: &Connection) -> Result<ListMark> {
    let remembered: i64 = conn.query_row("SELECT count(*) FROM touched", [], |r| r.get(0))?;
    if remembered > REMEMBERED {
        conn.execute_batch("DELETE FROM touched; UPDATE touched_clock SET since = now;")?;
    }
    let now = conn.query_row("SELECT now FROM touched_clock", [], |r| r.get(0))?;
    conn.execute("UPDATE touched_clock SET now = now + 1", [])?;
    Ok(ListMark(now))
}

impl Store {
    /// To be taken before a list is read whole, on whatever connection.
    pub fn mark_list(&self) -> Result<ListMark> {
        mark(&self.lock().conn)
    }

    /// What changed in a list since `since`, and in the conversations of
    /// `also`, whether they did or not. `grouped` as the list is: one row for
    /// a conversation, or for each message.
    ///
    /// `None` when it has to be read whole: too much changed, or it is a list
    /// whose rows depend on more than the messages in them.
    pub fn list_changes(
        &self,
        scope: Scope,
        query: &Query,
        grouped: bool,
        since: ListMark,
        also: &HashSet<ThreadId>,
    ) -> Result<Option<ListChanges>> {
        if !matches!(query.parts().1, Query::All | Query::Unread | Query::Flagged) {
            return Ok(None);
        }
        let this = self.lock();
        let conn = &this.conn;
        let forgotten: i64 = conn.query_row("SELECT since FROM touched_clock", [], |r| r.get(0))?;
        if since.0 < forgotten {
            return Ok(None);
        }
        let mut threads: HashSet<i64> = conn
            .prepare_cached("SELECT thread FROM touched WHERE at > ?1 LIMIT ?2")?
            .query_map(params![since.0, MOST as i64 + 1], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        threads.extend(also.iter().map(|thread| thread.0));
        if threads.len() > MOST {
            return Ok(None);
        }
        let mark = mark(conn)?;
        let threads: Vec<i64> = threads.into_iter().collect();
        const ALL: usize = usize::MAX >> 1;
        let rows = match (threads.is_empty(), grouped) {
            (true, _) => Vec::new(),
            (false, true) => query_conversations(conn, scope, query, Some(&threads), ALL, ALL)?,
            (false, false) => query_envelopes(conn, scope, query, Some(&threads), ALL)?,
        };
        Ok(Some(ListChanges { threads: threads.into_iter().map(ThreadId).collect(), rows, mark }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::*;
    use peakmail_core::Flags;

    const ALL: usize = 1000;

    /// A list as the app keeps one, brought up to date by its changes.
    fn patched(list: Vec<Envelope>, changes: &ListChanges) -> Vec<Envelope> {
        let mut list: Vec<_> = list.into_iter().filter(|row| !changes.threads.contains(&row.thread_id)).collect();
        list.extend(changes.rows.iter().cloned());
        list.sort_by_key(|row| std::cmp::Reverse((row.date, row.id)));
        list
    }

    fn sorted(mut list: Vec<Envelope>) -> Vec<Envelope> {
        list.sort_by_key(|row| std::cmp::Reverse((row.date, row.id)));
        list
    }

    /// Whatever is done to the mail, a list and its changes come to what
    /// reading the list again does.
    #[test]
    fn a_list_and_its_changes_are_the_list_read_again() {
        let (store, inbox, account) = store_with_mailbox();
        let archive = store.upsert_mailbox(account, "Archive", crate::MailboxRole::Archive).unwrap();
        let reply = |uid: u32, to: u32| {
            let mut mail = message(inbox, account, uid, &format!("Re: Letter {to}"));
            mail.rfc_message_id = format!("{uid}@example.com");
            mail.in_reply_to = format!("{to}@example.com");
            mail
        };
        let letter = |uid: u32| {
            let mut mail = message(inbox, account, uid, &format!("Letter {uid}"));
            mail.rfc_message_id = format!("{uid}@example.com");
            mail
        };
        store.ingest(&(1..=8).map(letter).collect::<Vec<_>>()).unwrap();
        let id = |subject: &str| {
            let all = store.envelopes(Scope::Mailbox(inbox), &Query::All, ALL).unwrap();
            all.iter().find(|e| e.subject == subject).unwrap().id
        };

        type Step<'a> = (&'a str, Box<dyn Fn() + 'a>);
        let steps: Vec<Step> = vec![
            ("nothing", Box::new(|| {})),
            ("one arrives", Box::new(|| drop(store.ingest(&[letter(20)]).unwrap()))),
            ("an answer to an old one", Box::new(|| drop(store.ingest(&[reply(21, 2)]).unwrap()))),
            ("and another", Box::new(|| drop(store.ingest(&[reply(22, 2)]).unwrap()))),
            ("one is read", Box::new(|| store.set_flags(id("Letter 3"), Flags(Flags::SEEN)).unwrap())),
            ("one is flagged", Box::new(|| store.set_flags(id("Letter 4"), Flags(Flags::FLAGGED)).unwrap())),
            ("one is filed", Box::new(|| store.move_message(id("Letter 5"), archive).unwrap())),
            ("part of a conversation is", Box::new(|| store.move_message(id("Letter 2"), archive).unwrap())),
            ("one is deleted", Box::new(|| store.delete_message(id("Letter 6")).unwrap())),
            ("the last of a conversation is", Box::new(|| store.delete_message(id("Re: Letter 2")).unwrap())),
        ];
        let lists: Vec<(Scope, Query, bool)> = [Scope::Mailbox(inbox), Scope::Mailbox(archive), Scope::Everything]
            .into_iter()
            .flat_map(|scope| [Query::All, Query::Unread, Query::Flagged].map(|query| (scope, query)))
            .flat_map(|(scope, query)| [(scope, query.clone(), true), (scope, query, false)])
            .collect();
        let read = |(scope, query, grouped): &(Scope, Query, bool)| match grouped {
            true => store.conversations(*scope, query, ALL).unwrap(),
            false => store.envelopes(*scope, query, ALL).unwrap(),
        };

        let mark = store.mark_list().unwrap();
        let mut held: Vec<_> = lists.iter().map(|list| (mark, read(list))).collect();
        for (what, step) in steps {
            step();
            for (list, (since, rows)) in lists.iter().zip(&mut held) {
                let changes = store
                    .list_changes(list.0, &list.1, list.2, *since, &HashSet::new())
                    .unwrap()
                    .expect("few enough");
                assert!(changes.threads.len() <= 1, "{what}: only what was touched");
                *rows = patched(std::mem::take(rows), &changes);
                *since = changes.mark;
                assert_eq!(format!("{rows:?}"), format!("{:?}", sorted(read(list))), "{what}, {list:?}");
            }
        }
    }

    #[test]
    fn writing_what_is_there_already_changes_nothing() {
        let (store, inbox, account) = store_with_mailbox();
        store.ingest(&[message(inbox, account, 1, "A")]).unwrap();
        let mark = store.mark_list().unwrap();
        let row = store.envelopes(Scope::Mailbox(inbox), &Query::All, ALL).unwrap().remove(0);
        store.set_flags(row.id, row.flags).unwrap();

        let scope = Scope::Mailbox(inbox);
        let changes = store.list_changes(scope, &Query::All, true, mark, &HashSet::new()).unwrap().unwrap();
        assert!(changes.threads.is_empty() && changes.rows.is_empty());

        // Asked for by name, it is read whether it changed or not.
        let also = HashSet::from([row.thread_id]);
        let changes = store.list_changes(scope, &Query::All, true, mark, &also).unwrap().unwrap();
        assert_eq!(changes.rows.len(), 1);
    }

    #[test]
    fn some_lists_have_to_be_read_whole() {
        let (store, inbox, account) = store_with_mailbox();
        let mark = store.mark_list().unwrap();
        let ask = |query: &Query| {
            store.list_changes(Scope::Everything, query, true, mark, &HashSet::new()).unwrap()
        };
        assert!(ask(&Query::All).is_some());
        assert!(ask(&Query::Text("report".into())).is_none(), "a search");
        assert!(ask(&Query::Priority).is_none(), "what was thought of a message is not in it");

        let many: Vec<_> = (1..=MOST as u32 + 1).map(|n| message(inbox, account, n, &format!("N{n}"))).collect();
        store.ingest(&many).unwrap();
        assert!(ask(&Query::All).is_none(), "too much came at once");

        let mark = store.mark_list().unwrap();
        store.upsert_mailbox(account, "Second", crate::MailboxRole::Inbox).unwrap();
        let after = store.list_changes(Scope::Everything, &Query::All, true, mark, &HashSet::new());
        assert!(after.unwrap().is_none(), "another folder is an inbox now");
    }
}
