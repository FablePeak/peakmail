//! How long the message list takes to read: its first page, which is what a
//! press on a folder waits for, and all of it.
//!
//!     cargo run --release -p peakmail-store --example list_cost -- <mail.db>…
//!
//! For All Mail and for the first inbox, whole, by tab and unread. Meant for a
//! demo mailbox (`peakmail --demo 100000`); it opens the store as the app does,
//! which brings an older one up to date. Prints counts and times, never mail.

use std::time::Instant;

use peakmail_core::{InboxTab, MailboxRole};
use peakmail_store::{Query, Scope, Store};

/// As many rows as the app reads first, and at most.
const PAGE: usize = 300;
const WHOLE: usize = 200_000;
const ROUNDS: usize = 9;

fn main() -> anyhow::Result<()> {
    for path in std::env::args().skip(1) {
        let store = Store::open(&path)?;
        let reader = store.list_reader()?.expect("a store on disk");
        let mailboxes = store.mailboxes()?;
        let inboxes: Vec<_> = mailboxes.iter().filter(|m| m.role == MailboxRole::Inbox).collect();
        println!("{path}: {} inboxes, {} messages in them", inboxes.len(), inboxes.iter().map(|m| m.total).sum::<u32>());
        println!("{:<12} {:<18} {:>7} {:>9} {:>9} {:>7} {:>9} {:>9}", "list", "filter", "page", "median ms", "best ms", "whole", "median ms", "best ms");

        let tab = |tab, query| Query::In(tab, Box::new(query));
        let filters = [
            ("all", Query::All),
            ("unread", Query::Unread),
            ("flagged", Query::Flagged),
            ("primary", tab(InboxTab::Primary, Query::All)),
            ("primary unread", tab(InboxTab::Primary, Query::Unread)),
            ("promotions", tab(InboxTab::Promotions, Query::All)),
            ("promotions unread", tab(InboxTab::Promotions, Query::Unread)),
        ];
        let scopes = [("All Mail", Some(Scope::Everything)), ("one inbox", inboxes.first().map(|m| Scope::Mailbox(m.id)))];
        for (list, scope) in scopes {
            let Some(scope) = scope else { continue };
            for (filter, query) in &filters {
                let (page, page_ms, page_best) = time(|| reader.conversations_page(scope, query, PAGE))?;
                let (whole, whole_ms, whole_best) = time(|| reader.conversations(scope, query, WHOLE))?;
                println!("{list:<12} {filter:<18} {page:>7} {page_ms:>9.1} {page_best:>9.1} {whole:>7} {whole_ms:>9.1} {whole_best:>9.1}");
            }
        }
    }
    Ok(())
}

/// How many rows came, and the median and the shortest time they took.
fn time<T>(read: impl Fn() -> anyhow::Result<Vec<T>>) -> anyhow::Result<(usize, f64, f64)> {
    let mut rows = 0;
    let mut took = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        let started = Instant::now();
        rows = read()?.len();
        took.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    took.sort_by(f64::total_cmp);
    Ok((rows, took[ROUNDS / 2], took[0]))
}
