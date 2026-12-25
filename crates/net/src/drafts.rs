//! Filing drafts in the account's Drafts folder, and reading one out of it.
//!
//! The store says which drafts have changed and which copies are to go (see
//! `peakmail_store::drafts`). A new copy goes up before the one it replaces
//! comes down, so there is no moment with the draft missing from the server.

use anyhow::{Context as _, Result, anyhow, bail};
use futures::StreamExt;
use mail_parser::MessageParser;
use peakmail_core::{
    AccountId, MailboxRole,
    draft::{Attached, Draft, Format},
};
use peakmail_store::{MessageOrigin, Store, drafts::DraftToPush};

use crate::{
    compose::{self, Copy},
    config::AccountConfig,
    imap::Session,
    outbox,
};

/// Brings the account's Drafts folder up to date with the drafts here, and
/// says how many changes that took. Drafts touched after `until` are left for
/// later.
///
/// An account without a Drafts folder keeps its drafts on this computer.
pub async fn push_drafts(
    store: &Store,
    session: &mut Session,
    account: AccountId,
    until: i64,
) -> Result<usize> {
    let turn = outbox::turn(account);
    let _turn = turn.lock().await;

    let folder = store
        .mailboxes()?
        .into_iter()
        .find(|m| m.account_id == account && m.role == MailboxRole::Drafts)
        .map(|m| m.path);
    let Some(folder) = folder else { return Ok(0) };

    let mut done = remove_copies(store, session, account, &folder).await?;
    for draft in store.drafts_to_push(account, until)? {
        done += file_copy(store, session, account, &folder, draft).await? as usize;
    }
    // The ones that were just replaced.
    done += remove_copies(store, session, account, &folder).await?;
    Ok(done)
}

async fn file_copy(
    store: &Store,
    session: &mut Session,
    account: AccountId,
    folder: &str,
    owed: DraftToPush,
) -> Result<bool> {
    let Some(draft) = store.draft(owed.id)? else { return Ok(false) };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let unique = format!("draft.{:x}.{:x}.{}", now.as_nanos(), std::process::id(), owed.id);
    let message_id = compose::message_id(&draft.from, &unique);
    // Bcc is in it: this copy is for the person writing, and the field has to
    // be there when they go on somewhere else.
    let message = compose::render_with(&draft, &message_id, now.as_secs() as i64, Copy::Filed);

    store.draft_push_begins(owed, account, &message_id)?;
    session
        .append(folder, Some("(\\Seen \\Draft)"), None, message.as_bytes())
        .await
        .with_context(|| format!("saving a draft in {folder}"))?;
    session.select(folder).await.with_context(|| format!("selecting {folder}"))?;
    let uid = outbox::find(session, &message_id).await?;
    store.draft_pushed(owed, account, &message_id, uid)?;
    Ok(true)
}

/// Removes the copies nothing here stands behind any more.
async fn remove_copies(
    store: &Store,
    session: &mut Session,
    account: AccountId,
    folder: &str,
) -> Result<usize> {
    let copies = store.draft_copies_to_remove(account)?;
    if copies.is_empty() {
        return Ok(0);
    }
    let abilities = outbox::abilities(session).await;
    session.select(folder).await.with_context(|| format!("selecting {folder}"))?;
    for copy in &copies {
        // Looked up by id even when the UID is known: a folder the server has
        // renumbered may have given that UID to something else.
        let found = outbox::find_all(session, &copy.message_id).await?;
        let theirs: Vec<u32> =
            found.into_iter().filter(|uid| copy.uid.is_none_or(|known| known == *uid)).collect();
        if !theirs.is_empty() {
            outbox::delete(session, &outbox::sequence_set(&theirs), abilities).await?;
        }
        store.draft_copy_removed(account, copy)?;
    }
    Ok(copies.len())
}

/// Reads a draft begun elsewhere off the server, to go on writing it.
///
/// Off the server and not out of the store, which keeps neither the blind
/// copies nor large files: saved again without them, they would be gone.
pub async fn fetch_draft(config: &AccountConfig, origin: &MessageOrigin, message_id: &str) -> Result<Draft> {
    let raw = crate::imap::fetch_raw(config, origin, Default::default()).await?;
    let (id, mut draft) = parse_draft(&raw).context("the server sent something this could not parse")?;
    if id != message_id {
        bail!("the draft has changed on the server; sync and open it again");
    }
    // Sent through this account, so written as it.
    if !draft.from.addr.eq_ignore_ascii_case(&config.email) {
        draft.from = peakmail_core::Address::new(config.name.clone(), config.email.clone());
    }
    Ok(draft)
}

/// A message as a draft, with its `Message-ID`.
pub fn parse_draft(raw: &[u8]) -> Result<(String, Draft)> {
    let parsed = MessageParser::default().parse(raw).ok_or_else(|| anyhow!("not a message"))?;
    let message = crate::parse::parse_message(raw, AccountId(0), peakmail_core::MailboxId(0), None, Default::default())
        .ok_or_else(|| anyhow!("not a message"))?;

    // The line ending the message ends with is the format's, not the writer's.
    let body = message.plain.replace("\r\n", "\n");
    let body = body.strip_suffix('\n').unwrap_or(&body).to_string();
    let html = parsed.html_bodies().any(|part| part.is_text_html());

    let draft = Draft {
        from: message.from,
        to: message.to,
        cc: message.cc,
        bcc: parsed.bcc().map(crate::parse::to_addresses).unwrap_or_default(),
        subject: message.subject,
        body,
        format: if html { Format::Html } else { Format::Plain },
        in_reply_to: Some(message.in_reply_to).filter(|id| !id.is_empty()),
        references: message.references,
        attachments: parsed
            .attachments()
            .zip(&message.attachments)
            .map(|(part, listed)| Attached {
                name: listed.name.clone(),
                mime: listed.mime.clone(),
                bytes: part.contents().to_vec(),
            })
            .collect(),
        ..Default::default()
    };
    Ok((message.rfc_message_id, draft))
}

/// Reads one message whole. See [`crate::imap::fetch_raw`].
pub(crate) async fn read_body(session: &mut Session, uid: u32) -> Result<Option<Vec<u8>>> {
    // PEEK, so looking does not mark the message read.
    let mut messages = session.uid_fetch(uid.to_string(), "(BODY.PEEK[])").await?;
    let mut raw = None;
    while let Some(message) = messages.next().await {
        let message = message.context("reading the fetch response")?;
        raw = raw.or_else(|| message.body().map(<[u8]>::to_vec));
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peakmail_core::Address;

    #[test]
    fn a_draft_reads_back_as_it_was_filed() {
        let draft = Draft {
            from: Address::new("Đạt", "me@example.com"),
            to: vec![Address::new("Ana Ruiz", "ana@example.com")],
            cc: vec![Address::bare("bo@example.com")],
            bcc: vec![Address::bare("secret@example.com")],
            subject: "Kế hoạch tuần tới".into(),
            body: "Chào Ana,\n\n  indented\nand a line long enough that quoted-printable has to break it somewhere = here\n\n-- \nĐạt\n".into(),
            in_reply_to: Some("q@example.com".into()),
            references: vec!["p@example.com".into(), "q@example.com".into()],
            attachments: vec![Attached::new("báo cáo.pdf", vec![0, 159, 146, 150, 13, 10])],
            ..Default::default()
        };
        for body in [draft.body.clone(), "no line at the end".into(), String::new()] {
            for attachments in [draft.attachments.clone(), Vec::new()] {
                let draft = Draft { body: body.clone(), attachments, ..draft.clone() };
                let raw = compose::render_with(&draft, "a@example.com", 1_700_000_000, Copy::Filed);
                let (id, read) = parse_draft(raw.as_bytes()).unwrap();
                assert_eq!(id, "a@example.com");
                assert_eq!(read, Draft { body: read.body.clone(), ..draft.clone() });
                assert_eq!(read.body.trim_end_matches('\n'), body.trim_end_matches('\n'));
            }
        }
    }

    #[test]
    fn a_formatted_draft_stays_one() {
        let draft = Draft { body: "Some **bold** words".into(), format: Format::Html, ..Draft::new(Address::bare("me@example.com")) };
        let raw = compose::render_with(&draft, "a@example.com", 0, Copy::Filed);
        assert_eq!(parse_draft(raw.as_bytes()).unwrap().1, draft);
    }
}
