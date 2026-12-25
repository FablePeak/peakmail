//! Files a draft, changes it, reads it back and discards it, on the real server.
//!
//! For what a scripted server cannot say: where a server puts the copy that is
//! removed. It makes one draft of its own, with a subject nothing else has,
//! and touches nothing but that.
//!
//!     cargo run -p peakmail-net --example draft_probe -- [account number]

use anyhow::{Context, Result, ensure};
use async_imap::types::NameAttribute;
use futures::StreamExt;
use peakmail_core::{Address, MailboxRole, draft::Draft};
use peakmail_net::{Config, drafts, imap::Session};
use peakmail_store::{DraftFiles, MessageOrigin, Store};

fn main() -> Result<()> {
    smol::block_on(async {
        let number: usize = std::env::args().nth(1).map_or(Ok(0), |n| n.parse())?;
        let config = Config::load(Config::default_path())?;
        let account = config.accounts.get(number).context("no such account")?;
        let credentials = account.credentials().await?;
        let mut session = peakmail_net::imap::connect_session(account, &credentials).await?;
        println!("account {number} on {}", account.imap_host);

        let mut folders = Vec::new();
        {
            let mut names = session.list(Some(""), Some("*")).await?;
            while let Some(name) = names.next().await {
                let name = name?;
                for (role, attribute) in [
                    ("drafts", NameAttribute::Drafts),
                    ("all", NameAttribute::All),
                    ("trash", NameAttribute::Trash),
                ] {
                    if name.attributes().contains(&attribute) {
                        folders.push((role, name.name().to_string()));
                    }
                }
            }
        }
        let folder = folders.iter().find(|f| f.0 == "drafts").context("no Drafts folder")?.1.clone();

        // What a run that was cut off left behind, by its subject.
        let exists = session.select(&folder).await?.exists;
        let mut left = Vec::new();
        if exists > 0 {
            let recent = format!("{}:{exists}", exists.saturating_sub(30).max(1));
            let mut messages = session.fetch(recent, "(UID ENVELOPE)").await?;
            while let Some(message) = messages.next().await {
                let message = message?;
                let subject = message.envelope().and_then(|e| e.subject.as_deref()).unwrap_or_default();
                if subject.starts_with(b"peakmailprobe") {
                    left.extend(message.uid);
                }
            }
        }
        for uid in left {
            let mut updates = session.uid_store(uid.to_string(), "+FLAGS.SILENT (\\Deleted)").await?;
            while updates.next().await.is_some() {}
            drop(updates);
            let mut gone = Box::pin(session.uid_expunge(uid.to_string()).await?);
            while gone.next().await.is_some() {}
            println!("removed one left by an earlier run");
        }

        // A store of its own: the real one is not opened.
        let store = Store::in_memory()?;
        let id = store.add_account("Probe", &account.email, 0)?;
        store.upsert_mailbox(id, &folder, MailboxRole::Drafts)?;

        let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let token = format!("peakmailprobe{started:x}");
        let mut draft = Draft::new(Address::new("Probe", account.email.clone()));
        draft.subject = token.clone();
        draft.body = "Bản một".into();
        draft.bcc = vec![Address::bare(account.email.clone())];

        let row = store.save_draft(None, &draft, 0, DraftFiles::Replace)?;
        let clock = std::time::Instant::now();
        let done = drafts::push_drafts(&store, &mut session, id, i64::MAX).await?;
        let took = clock.elapsed();
        report(&mut session, &folders, &token, &format!("filed ({done} done in {took:.1?})")).await?;

        draft.body = "Bản hai".into();
        store.save_draft(Some(row), &draft, 0, DraftFiles::Unchanged)?;
        let clock = std::time::Instant::now();
        let done = drafts::push_drafts(&store, &mut session, id, i64::MAX).await?;
        let took = clock.elapsed();
        report(&mut session, &folders, &token, &format!("changed ({done} done in {took:.1?})")).await?;

        session.select(&folder).await?;
        let uid = session.uid_search(format!("SUBJECT {token}")).await?.into_iter().max().context("it is there")?;
        let origin = MessageOrigin { email: account.email.clone(), mailbox: folder.clone(), uid, size: 0 };
        println!("reading it back");
        let wrong = drafts::fetch_draft(account, &origin, "not-this-one").await;
        ensure!(wrong.is_err(), "a draft with another id is refused");
        println!("another id is refused");
        let mut fetched = session.uid_fetch(uid.to_string(), "(BODY.PEEK[])").await?;
        let raw = fetched.next().await.context("a reply")??.body().context("a body")?.to_vec();
        while fetched.next().await.is_some() {}
        drop(fetched);
        let (_, read) = drafts::parse_draft(&raw)?;
        println!("read back the same: {}", read == draft);

        store.delete_draft(row)?;
        let clock = std::time::Instant::now();
        let done = drafts::push_drafts(&store, &mut session, id, i64::MAX).await?;
        let took = clock.elapsed();
        report(&mut session, &folders, &token, &format!("discarded ({done} done in {took:.1?})")).await?;
        session.logout().await.ok();
        Ok(())
    })
}

/// How many of the probe's messages each folder holds.
///
/// Of its newest, since searching a whole mailbox by subject takes a server many
/// seconds.
async fn report(session: &mut Session, folders: &[(&str, String)], token: &str, when: &str) -> Result<()> {
    print!("{when}:");
    for (role, path) in folders {
        let newest = session.examine(path).await?.exists.saturating_sub(200).max(1);
        print!(" {role} {}", session.uid_search(format!("{newest}:* SUBJECT {token}")).await?.len());
    }
    println!();
    Ok(())
}
