//! Writing the preview lines of stored mail again, after a change to how
//! [`html::snippet`] makes them.
//!
//! In the background and the newest first: it reads a little of every message
//! there is, and it is the top of the list that is looked at.

use anyhow::Result;
use peakmail_core::{MessageId, html};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::Store;

/// The date the work has come down to. Not there when it is done.
const DOWN_TO: &str = "previews.down_to";

/// How much of a message is read for its first words. A stylesheet of this
/// size before them is not unusual.
const ENOUGH: usize = 128 * 1024;

pub(crate) fn start_over(conn: &Connection) -> Result<()> {
    // From above every date there is, and not from the newest: that one moves
    // when Gmail says when it received the message.
    conn.execute(
        "INSERT OR REPLACE INTO store_meta (key, value) SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM messages)",
        params![DOWN_TO, i64::MAX],
    )?;
    Ok(())
}

impl Store {
    /// The messages whose preview is still as an earlier version made it,
    /// newest first.
    pub fn stale_previews(&self) -> Result<Vec<MessageId>> {
        let this = self.lock();
        let mut stmt = this.conn.prepare(
            "SELECT id FROM messages WHERE date_ts <= (SELECT value FROM store_meta WHERE key = ?1)
             ORDER BY date_ts DESC",
        )?;
        let ids = stmt.query_map([DOWN_TO], |r| r.get(0).map(MessageId))?.collect::<Result<_, _>>()?;
        Ok(ids)
    }

    /// Writes the previews of some of [`Store::stale_previews`], in their
    /// order, and with none of them left says that it is done. Returns how many
    /// changed.
    pub fn refresh_previews(&self, some: &[MessageId]) -> Result<usize> {
        let this = self.lock();
        let tx = this.conn.unchecked_transaction()?;
        let Some(last) = some.last() else {
            tx.execute("DELETE FROM store_meta WHERE key = ?1", [DOWN_TO])?;
            tx.commit()?;
            return Ok(0);
        };
        let mut changed = 0;
        {
            let mut read = tx.prepare_cached(
                "SELECT SUBSTR(b.html, 1, ?2), CASE WHEN b.html = '' THEN b.plain ELSE SUBSTR(b.plain, 1, 4096) END
                 FROM bodies b WHERE b.message_id = ?1",
            )?;
            let mut write =
                tx.prepare_cached("UPDATE messages SET snippet = ?2 WHERE id = ?1 AND snippet IS NOT ?2")?;
            for id in some {
                let body: Option<(String, String)> =
                    read.query_row(params![id.0, ENOUGH as i64], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                let Some((html, plain)) = body else { continue };
                changed += write.execute(params![id.0, html::snippet(&plain, &html, 200)])?;
            }
            tx.execute(
                "UPDATE store_meta SET value = (SELECT date_ts FROM messages WHERE id = ?2)
                 WHERE key = ?1 AND EXISTS (SELECT 1 FROM messages WHERE id = ?2)",
                params![DOWN_TO, last.0],
            )?;
        }
        tx.commit()?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::*;
    use crate::{Query, Scope};

    #[test]
    fn previews_are_written_again_from_the_newest_down_and_once() {
        let (store, inbox, account) = store_with_mailbox();
        assert!(store.stale_previews().unwrap().is_empty(), "a new store has none");
        let mail = [1, 2, 3].map(|uid| {
            let mut mail = message(inbox, account, uid, "Hello");
            mail.date = 100 + i64::from(uid);
            mail.html = format!("<p>Letter {uid}</p>");
            mail
        });
        store.ingest(&mail).unwrap();
        {
            let this = store.lock();
            this.conn.execute("UPDATE messages SET snippet = 'as before'", []).unwrap();
            start_over(&this.conn).unwrap();
        }
        let shown = || -> Vec<String> {
            let rows = store.envelopes(Scope::Mailbox(inbox), &Query::All, 9).unwrap();
            rows.into_iter().map(|row| row.snippet).collect()
        };
        let stale = store.stale_previews().unwrap();
        assert_eq!(stale.len(), 3);
        assert_eq!(store.refresh_previews(&stale[..2]).unwrap(), 2);
        assert_eq!(shown(), ["Letter 3", "Letter 2", "as before"]);

        // Closed in between, it goes on from there.
        let stale = store.stale_previews().unwrap();
        assert_eq!(stale.len(), 2);
        assert_eq!(store.refresh_previews(&stale).unwrap(), 1);
        store.refresh_previews(&[]).unwrap();
        assert!(store.stale_previews().unwrap().is_empty());
        assert_eq!(shown().last().unwrap(), "Letter 1");
    }
}
