//! IMAP synchronization.
//!
//! The model is a local-first cache: the store is what the UI reads, and this
//! brings it up to date. Two shapes of sync fall out of that:
//!
//! * **First sync** — pull the newest `initial_limit` messages in each folder.
//!   Not the whole folder: a decade-old archive should not stand between you
//!   and reading today's mail.
//! * **Later syncs** — ask only for UIDs above the highest one already stored,
//!   which is one round trip and usually zero messages.
//!
//! Messages are fetched in batches and handed to the store in batches, so a
//! long sync makes visible progress instead of appearing hung and then
//! finishing all at once.
//!
//! Within an account the folders are walked over several connections at once
//! rather than one after another. A sync spends its time waiting for a server
//! to answer, and waiting on four answers at a time is four times less
//! waiting; the ceiling is the server's tolerance for connections, not this
//! machine's, which is why the number is per account and modest by default.
//! The connections pull from one queue rather than being dealt a share each,
//! because folders differ in size by orders of magnitude and whoever drew the
//! archive would otherwise still be going long after the rest had finished.

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use peakmail_core::{folder_name, AccountId, Flags, InboxTab, MailboxId, MailboxRole, MessageId, unsubscribe::ListUnsubscribe};
use async_imap::types::{Fetch, Flag};
use futures::Stream;
use peakmail_store::gmail::GmailMessage;
use peakmail_store::{Copied, IncomingMessage, MessageOrigin, Store};

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::config::{AccountConfig, Auth, Credentials, MAX_SYNC_CONNECTIONS, Security};
use crate::stream::Stream as Transport;
use crate::{oauth, parse};

/// Messages requested per FETCH. Large enough to amortize round trips, small
/// enough that progress is visible and memory stays bounded.
const FETCH_BATCH: u32 = 200;

/// What a sync did, for the status bar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub folders: usize,
    pub fetched: usize,
    /// Local changes replayed onto the server before anything was fetched.
    pub pushed: crate::outbox::PushReport,
    /// Every message this sync stored that was not here before, in the order
    /// the folders were worked through.
    ///
    /// Separate from [`Progress::Arrived`], which is five messages for a
    /// notification. This is the whole set, and it is what anything that has to *act* on new
    /// mail is given — a rule, or an extension's `on-messages` hook. Ids
    /// rather than messages: the caller that wants the mail can read it back
    /// out of the store it was just committed to, and a first sync that put
    /// fifty thousand messages away should not also carry fifty thousand
    /// copies of them up through the report.
    pub ingested: Vec<MessageId>,
    /// Messages already here whose flags the server disagreed with — read on
    /// another device, flagged in a web client. Counted so the first sync
    /// after this existed can say how much it put right.
    pub reconciled: usize,
    pub account: String,
    /// Local folders dropped because the server no longer lists them —
    /// renamed, moved or deleted from another client.
    pub removed: Vec<String>,
    /// Folders the server listed but would not hand over, with the reason.
    ///
    /// Carried in the report rather than only logged: a folder that silently
    /// fails to sync is indistinguishable from one that is empty, and the
    /// person looking at the sidebar is the one who can tell the difference.
    pub skipped: Vec<(String, String)>,
    /// The server said that it is slowing this account down.
    pub slowed: bool,
}

impl SyncReport {
    pub fn summary(&self) -> String {
        let mail = match self.fetched {
            0 => format!("{}: up to date", self.account),
            1 => format!("{}: 1 new message", self.account),
            n => format!("{}: {n} new messages", self.account),
        };

        // What was sent comes first when there is any: it is the answer to
        // "did my archive stick", which is a more pressing question than how
        // much new mail arrived.
        let mail = match self.pushed.is_empty() {
            true => mail,
            false => format!("{} \u{00b7} {mail}", self.pushed.summary()),
        };

        // Only when it found something. A sync that says "0 updated" every
        // time is a sync whose numbers stop being read.
        let mail = match self.reconciled {
            0 => mail,
            1 => format!("{mail} \u{00b7} 1 message updated"),
            n => format!("{mail} \u{00b7} {n} messages updated"),
        };

        let mail = match self.removed.len() {
            0 => mail,
            1 => format!("{mail} \u{00b7} dropped {}, gone from the server", folder_name::decode(&self.removed[0])),
            n => format!("{mail} \u{00b7} dropped {n} folders gone from the server"),
        };

        match self.skipped.len() {
            0 => mail,
            1 => format!("{mail} \u{00b7} skipped {}: {}", folder_name::decode(&self.skipped[0].0), self.skipped[0].1),
            n => format!("{mail} \u{00b7} skipped {n} folders (see the log)"),
        }
    }
}

/// One message that arrived, as much of it as a notification needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    pub account: String,
    /// The sender's name, or their address when they gave no name.
    pub from: String,
    /// Their address, whether or not they gave a name.
    pub from_addr: String,
    pub subject: String,
    /// The message itself, for pressing the notification to open: the row it
    /// is in, and what tells it from another message in that row later on.
    pub message: MessageId,
    pub date: i64,
    pub rfc_message_id: String,
}

/// How many arrivals a sync will describe.
///
/// Past a handful the individual messages stop being the news and the number
/// is; a first sync of two thousand should not become two thousand banners.
const MAX_ARRIVALS: usize = 5;

/// How much new mail one sync will describe as having *just* arrived.
///
/// Generous next to [`MAX_ARRIVALS`], because this is not for telling anybody
/// anything — it is the set a rule runs over, and a sync that pulls a few
/// hundred messages is an ordinary morning. It is capped at all because the
/// first sync of an account is not an ordinary morning.
const MAX_INGESTED: usize = 5_000;

/// Progress callbacks, so the UI can say what is happening rather than
/// spinning silently.
#[derive(Debug, Clone)]
pub enum Progress {
    Connecting { host: String },
    ListingFolders,
    /// Replaying local changes the server has not been told about yet.
    Pushing,
    /// Every folder is now in the store, before any of them has messages.
    FoldersListed { count: usize },
    /// A folder is being fetched, with how many of the account's folders are
    /// already finished.
    ///
    /// `done` rather than "which one this is": folders are fetched over
    /// several connections at once, so there is no single position in the
    /// list, and two of them finishing together must not send the bar
    /// backwards.
    Folder { name: String, done: usize, total: usize },
    Fetched { folder: String, count: usize },
    /// Mail that landed in an inbox, for whatever wants to say so out loud.
    ///
    /// Said as soon as it is stored and not with the report: a sync goes on to
    /// compare the flags of everything in the folder, which for an inbox of
    /// fifty thousand is ten seconds more. `mail` is capped, since a first sync
    /// brings two thousand messages and nobody needs two thousand banners;
    /// `count` is all of it.
    Arrived { mail: Vec<Arrival>, count: usize },
    /// Mail already here was deleted, moved or read somewhere else, and is now
    /// so here too.
    Changed,
    /// The server said that it is holding back its answers to this account, so
    /// that this will take long. Once for each connection it says it on.
    Slowed { host: String },
    /// A folder is finished with, whether it had anything new or not.
    ///
    /// The pair to `Folder`: with several connections working at once, "which
    /// folder is being synced" is a set rather than a position, and a caller
    /// showing that set needs to be told when one leaves it.
    FolderDone { name: String },
    Done(SyncReport),
}

/// Fetches one attachment straight from the server.
///
/// For the ones sync did not keep. Anything past `MAX_STORED_ATTACHMENT` lands
/// with its name, type and size and no bytes — the cap is what stops a mailbox
/// of large attachments becoming a database nobody wants — and until now that
/// left the reader able to say a 15 MB PDF had arrived and unable to do
/// anything else about it.
///
/// The whole message comes back rather than the one part. IMAP can fetch a
/// single body section, but only by a part number that has to be derived from
/// a `BODYSTRUCTURE` whose numbering has to agree exactly with the parser's
/// own walk of the message. Refetching the message and re-parsing it reuses
/// the walk that produced the attachment list in the first place, so the index
/// cannot drift; the cost is the rest of the message, which next to a 15 MB
/// attachment is nothing.
///
/// Nothing is written to the store. The cap is a decision about disk, and
/// fetching on demand is what it leaves room for.
pub async fn fetch_attachment(
    config: &AccountConfig,
    origin: &MessageOrigin,
    index: usize,
    meter: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> Result<Vec<u8>> {
    let raw = fetch_raw(config, origin, meter).await?;

    let parsed = mail_parser::MessageParser::default()
        .parse(&raw[..])
        .context("the server sent something this could not parse")?;
    let part = parsed
        .attachments()
        .nth(index)
        .context("the message on the server no longer has that attachment")?;

    Ok(part.contents().to_vec())
}

/// Reads one message off the server as it was sent.
pub(crate) async fn fetch_raw(
    config: &AccountConfig,
    origin: &MessageOrigin,
    meter: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> Result<Vec<u8>> {
    let credentials = config.credentials().await?;
    let mut session = connect_metered(config, &credentials, meter).await?;
    session
        .select(&origin.mailbox)
        .await
        .with_context(|| format!("selecting {}", origin.mailbox))?;
    let raw = crate::drafts::read_body(&mut session, origin.uid)
        .await
        .with_context(|| format!("fetching message {} of {}", origin.uid, origin.mailbox))?;
    session.logout().await.ok();
    raw.with_context(|| format!("{} is no longer on the server", origin.mailbox))
}

/// Reads a stored message's `List-Unsubscribe` headers off the server.
///
/// For mail synced before those headers were kept. Only the header block is
/// fetched — a few kilobytes, whatever the size of the message — and with
/// `PEEK`, so looking does not mark anything read.
pub async fn fetch_list_unsubscribe(
    config: &AccountConfig,
    origin: &MessageOrigin,
) -> Result<ListUnsubscribe> {
    let credentials = config.credentials().await?;
    let mut session = connect(config, &credentials).await?;

    session
        .examine(&origin.mailbox)
        .await
        .with_context(|| format!("opening {}", origin.mailbox))?;
    let mut messages = session
        .uid_fetch(origin.uid.to_string(), "(BODY.PEEK[HEADER])")
        .await
        .with_context(|| format!("fetching the headers of {} in {}", origin.uid, origin.mailbox))?;

    let mut header = None;
    while let Some(message) = messages.next().await {
        let message = message.context("reading the fetch response")?;
        if let Some(bytes) = message.header() {
            header = Some(bytes.to_vec());
            break;
        }
    }
    drop(messages);
    session.logout().await.ok();

    let header = header.with_context(|| format!("{} is no longer on the server", origin.mailbox))?;
    // A header block with nothing after it still parses as a message.
    Ok(mail_parser::MessageParser::default()
        .parse_headers(&header[..])
        .map(|parsed| ListUnsubscribe::from_message(&parsed))
        .unwrap_or(ListUnsubscribe::Absent))
}

/// Syncs one account. Runs on a background thread; never touches the UI.
pub async fn sync_account(
    store: Store,
    config: AccountConfig,
    mode: SyncMode,
    mut progress: impl FnMut(Progress),
) -> Result<SyncReport> {
    progress(Progress::Connecting { host: config.imap_host.clone() });

    let credentials = config.credentials().await?;
    let account_id = store
        .add_account(&config.name, &config.email, config.color)
        .context("registering the account locally")?;

    // Once in the life of a store, and said to have changed something, or the
    // list on screen would stay as it was until mail came.
    let regrouped = store.regroup().unwrap_or_else(|e| {
        log::warn!("could not work the conversations out again: {e:#}");
        0
    });

    let mut session = connect(&config, &credentials).await?;

    // What this run is going to walk. Checking for new mail asks the store
    // which folders are inboxes and goes straight there — the `LIST` and the
    // dozen `SELECT`s behind it are what make a full sync take as long as it
    // does, and neither of them can tell you anything about mail that has just
    // arrived in the inbox.
    let known_inboxes = match mode {
        SyncMode::Everything => Vec::new(),
        SyncMode::Inboxes => inboxes_of(&store, account_id),
    };

    let listed = known_inboxes.is_empty();
    let mut folders = match listed {
        // Nothing known yet — a first sync, or an account whose folders have
        // never been listed. Ask, then keep the inboxes if that is all this
        // run wanted.
        true => {
            progress(Progress::ListingFolders);
            let mut folders = list_folders(&mut session, &config).await?;
            if folders.is_empty() {
                bail!("server listed no folders for {}", config.email);
            }
            if mode == SyncMode::Inboxes {
                let inboxes: Vec<Folder> = folders
                    .iter()
                    .filter(|folder| folder.role == MailboxRole::Inbox)
                    .cloned()
                    .collect();
                if !inboxes.is_empty() {
                    // Registered first, so the account has its folders in the
                    // sidebar even though this run only fetches the inbox.
                    register(&store, account_id, &folders);
                    folders = inboxes;
                }
            }
            folders
        }
        false => known_inboxes,
    };

    // Register every folder before fetching any of them, so the sidebar shows
    // the whole account as soon as it is known and then fills in its counts.
    // Registering inside the fetch loop instead makes an account appear to
    // grow a folder at a time, which reads as "my folders are missing" for as
    // long as the first sync takes.
    register(&store, account_id, &folders);

    let listed_count = folders.len();

    // And drop what the server no longer lists. A folder renamed or moved in
    // another client comes back under a new path, and the row for the old one
    // would otherwise sit in the sidebar forever, holding the mail that was
    // downloaded into it — two folders with the same name, one of them a
    // ghost. Only safe when this listing is the whole account: with `folders`
    // configured the ones left out were never asked for, and an inbox check
    // never listed anything to reconcile against.
    let removed = match config.folders.is_empty() && mode == SyncMode::Everything {
        false => Vec::new(),
        true => {
            let keep: Vec<String> = folders.iter().map(|f| f.path.clone()).collect();
            store.retain_mailboxes(account_id, &keep).unwrap_or_else(|e| {
                log::warn!("could not reconcile the folder list: {e:#}");
                Vec::new()
            })
        }
    };
    for path in &removed {
        log::info!("dropped {path}: the server no longer lists it");
    }

    // Gmail says in one answer what every folder holds, and which of them are
    // as they were left. Those are not opened, which is a dozen questions less
    // for a server that slows down whoever asks too many.
    if mode == SyncMode::Everything && is_gmail(&config) && store.pending_count(account_id)? == 0 {
        match folder_counts(&mut session).await {
            Ok(counts) => folders.retain(|folder| {
                !counts.get(&folder.path).is_some_and(|counts| is_as_left(&store, account_id, folder, counts))
            }),
            Err(e) => log::warn!("{}: could not ask for the folders' counts: {e:#}", config.email),
        }
    }

    // Only when there was a listing to report. An inbox check that said
    // "Found 1 folders" would be describing its own shortcut as the account.
    if listed {
        progress(Progress::FoldersListed { count: listed_count });
    }

    let mut report = SyncReport {
        folders: listed_count,
        fetched: 0,
        pushed: Default::default(),
        ingested: Vec::new(),
        reconciled: regrouped,
        account: config.name.clone(),
        removed,
        skipped: Vec::new(),
        slowed: false,
    };

    // Before any fetching, and on the connection that was going to be opened
    // anyway. Order matters both ways round: a message archived a moment ago
    // has to leave the inbox before this session asks the inbox what is in it,
    // or the fetch pulls it straight back.
    if store.pending_count(account_id)? > 0 {
        progress(Progress::Pushing);
        match crate::outbox::push_pending(&store, &mut session, account_id).await {
            Ok(pushed) => report.pushed = pushed,
            // The queue keeps its entries and its attempt counts, so this is
            // not the last chance. Fetching is still worth doing.
            Err(e) => log::warn!("could not send pending changes: {e:#}"),
        }
    }
    // Not the one being typed in this minute: it goes when it is closed.
    let settled = now() - DRAFT_SETTLES;
    if store.owes_drafts(account_id, settled)? {
        progress(Progress::Pushing);
        if let Err(e) = crate::drafts::push_drafts(&store, &mut session, account_id, settled).await {
            log::warn!("could not save the drafts on the server: {e:#}");
        }
    }

    // From here the connection belongs to whichever worker takes it, so it
    // becomes something that can be handed over.
    let mut session = Some(session);

    // The folders, handed out to whichever connection is free rather than
    // dealt evenly: folders differ in size by orders of magnitude, and a
    // worker that drew the archive would otherwise still be going long after
    // the others had finished their share of empty ones.
    let (queue, work) = smol::channel::unbounded::<Folder>();
    for folder in &folders {
        let _ = queue.try_send(folder.clone());
    }
    // Closed now rather than later: a worker's `recv` ends when the queue is
    // empty *and* closed, and nothing more is ever added.
    queue.close();

    // Progress arrives from several workers at once, so it goes through a
    // channel to one caller-facing callback rather than being handed round.
    let (reports, updates) = smol::channel::unbounded::<Progress>();
    let finished = AtomicUsize::new(0);
    let total = folders.len();
    let workers = worker_count(config.connections(), total);

    let mut running = Vec::with_capacity(workers);
    for index in 0..workers {
        running.push(sync_folders(
            &store,
            account_id,
            &config,
            &credentials,
            // The first worker inherits the connection everything so far was
            // done on. The rest open their own.
            (index == 0).then(|| session.take()).flatten(),
            work.clone(),
            reports.clone(),
            &finished,
            total,
        ));
    }
    // The callback's copy of the channel has to go, or draining it would wait
    // for a sender that is this very function.
    drop(reports);

    // One future forwards progress while the others do the work. Both halves
    // run on this task: the sync is waiting on the network, not on a CPU, and
    // a connection each is what makes it faster.
    let forward = async {
        let mut progress = progress;
        while let Ok(update) = updates.recv().await {
            progress(update);
        }
        progress
    };
    let (mut progress, partials) =
        futures::future::join(forward, futures::future::join_all(running)).await;

    for partial in partials {
        report.fetched += partial.fetched;
        report.reconciled += partial.reconciled;
        report.ingested.extend(partial.ingested);
        report.skipped.extend(partial.skipped);
        report.slowed |= partial.slowed;
    }
    // What nobody got to: every connection died before the queue was empty.
    // Reported rather than quietly left out, because a folder that did not
    // sync is indistinguishable in the sidebar from one that is empty.
    while let Ok(folder) = work.try_recv() {
        report.skipped.push((folder.path, "no working connection was left".into()));
    }

    // A first sync stores everything there has ever been, and handing all of
    // it to a rule as though it just landed is how somebody's inbox gets
    // classified twice. Past this it is a backfill, and a backfill is
    // something you ask for.
    report.ingested.truncate(MAX_INGESTED);
    // Whatever order the workers finished in, the report reads the same way
    // twice.
    report.skipped.sort_by(|a, b| a.0.cmp(&b.0));

    // Only if it was never handed to a worker — a worker logs its own out.
    if let Some(session) = session {
        hang_up(session).await;
    }
    progress(Progress::Done(report.clone()));
    Ok(report)
}

/// How long a draft is left alone, in seconds, before a sync takes it along.
const DRAFT_SETTLES: i64 = 60;

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Makes sure a worker still has a connection, replacing it if it does not.
///
/// `NOOP` is the cheapest question a session can be asked, and the only
/// reliable way to tell "that folder cannot be selected" from "this
/// connection is gone" — both arrive as an error on the folder.
async fn revive(
    session: &mut Session,
    config: &AccountConfig,
    credentials: &Credentials,
) -> bool {
    if session.noop().await.is_ok() {
        return true;
    }

    match connect(config, credentials).await {
        Ok(fresh) => {
            log::info!("{}: reopened a sync connection the server closed", config.email);
            *session = fresh;
            true
        }
        Err(e) => {
            log::warn!("{}: could not reopen a closed sync connection: {e:#}", config.email);
            false
        }
    }
}

/// Says goodbye and does not wait for the answer, which a server that is
/// holding back its answers takes ten seconds over like any other.
pub(crate) async fn hang_up(mut session: Session) {
    session.run_command("LOGOUT").await.ok();
}

/// How many connections to actually open.
///
/// Never more than there are folders to walk: opening four connections to
/// fetch one inbox is three logins nobody needed, and on a check for new mail
/// that is the common case.
fn worker_count(configured: usize, folders: usize) -> usize {
    configured.clamp(1, MAX_SYNC_CONNECTIONS).min(folders.max(1))
}

/// What one connection's share of the folders came to.
///
/// Merged into the account's [`SyncReport`] once every worker has finished;
/// kept separate until then so nothing is shared between them but the queue.
#[derive(Debug, Default)]
struct Partial {
    fetched: usize,
    reconciled: usize,
    ingested: Vec<MessageId>,
    skipped: Vec<(String, String)>,
    slowed: bool,
}

/// One connection, working through the queue until it is empty.
///
/// A worker that cannot connect is one worker fewer, not a failed sync: the
/// others go on draining the queue, and the account still ends up in the
/// store. That is also what happens when a server refuses the fifth
/// connection, which is the failure this is most likely to meet.
#[allow(clippy::too_many_arguments)]
async fn sync_folders(
    store: &Store,
    account_id: AccountId,
    config: &AccountConfig,
    credentials: &Credentials,
    session: Option<Session>,
    work: smol::channel::Receiver<Folder>,
    reports: smol::channel::Sender<Progress>,
    finished: &AtomicUsize,
    total: usize,
) -> Partial {
    let mut partial = Partial::default();

    let mut session = match session {
        Some(session) => session,
        None => match connect(config, credentials).await {
            Ok(session) => session,
            Err(e) => {
                log::warn!("{}: a sync connection could not be opened: {e:#}", config.email);
                return partial;
            }
        },
    };

    let mut failed = false;

    while let Ok(folder) = work.recv().await {
        // `try_send` on an unbounded channel only fails once the receiver is
        // gone, which here means the sync is being torn down.
        let _ = reports.try_send(Progress::Folder {
            name: folder.path.clone(),
            done: finished.load(Ordering::Relaxed),
            total,
        });

        let mut send = |update: Progress| {
            let _ = reports.try_send(update);
        };

        let before = partial.reconciled;
        let result = sync_folder(
            store,
            &mut session,
            account_id,
            &folder,
            Depth::Whole,
            config,
            &mut partial.ingested,
            &mut partial.reconciled,
            &mut send,
        )
        .await;

        // Now, and not with the report: a message deleted on the phone stayed
        // in the list until every other folder had been gone through as well.
        if partial.reconciled > before {
            let _ = reports.try_send(Progress::Changed);
        }
        if session.as_mut().take_throttled() && !partial.slowed {
            partial.slowed = true;
            let _ = reports.try_send(Progress::Slowed { host: config.imap_host.trim().into() });
        }

        match result {
            Ok(count) => {
                partial.fetched += count;
                if count > 0 {
                    let _ = reports
                        .try_send(Progress::Fetched { folder: folder.path.clone(), count });
                }
            }
            // One unreadable folder should not abandon the rest of the
            // account — servers routinely list folders they will not select.
            Err(e) => {
                log::warn!("skipping folder {}: {e:#}", folder.path);
                partial.skipped.push((folder.path.clone(), format!("{e:#}")));
                failed = true;
            }
        }

        let _ = reports.try_send(Progress::FolderDone { name: folder.path.clone() });
        finished.fetch_add(1, Ordering::Relaxed);

        // A connection the server has hung up on fails every folder it is
        // handed next, instantly. Sequentially that cost the rest of one
        // account; with the folders coming from a shared queue it is worse —
        // the dead worker races through the whole queue marking everything
        // skipped while the healthy workers sit idle. So a worker that has
        // just failed proves its connection before taking another, and gets
        // out of the way when it cannot.
        if failed && !revive(&mut session, config, credentials).await {
            log::warn!(
                "{}: a sync connection died and could not be replaced; \
                 its remaining folders go back to the other connections",
                config.email,
            );
            return partial;
        }
        failed = false;
    }

    hang_up(session).await;
    partial
}

/// How much of an account a sync walks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SyncMode {
    /// Every folder the server lists, and the folder list itself.
    #[default]
    Everything,
    /// Only where new mail lands. No `LIST`, and one `SELECT` per inbox
    /// rather than one per folder — which on a Gmail account is the
    /// difference between a dozen round trips and one.
    Inboxes,
}

/// What a server says a folder holds, without its being opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    messages: u32,
    unseen: u32,
    uid_next: u32,
    uid_validity: u32,
    modseq: u64,
}

impl Counts {
    /// Whether a message came, went or was read since. Not the number of the
    /// last change, which Gmail counts for the account and not for a folder.
    fn differ(&self, other: &Counts) -> bool {
        Counts { modseq: 0, ..*self } != Counts { modseq: 0, ..*other }
    }
}

/// What every folder holds, in one question (`LIST-STATUS`, RFC 5819).
async fn folder_counts(session: &mut Session) -> Result<HashMap<String, Counts>> {
    use async_imap::imap_proto::{MailboxDatum, Response, Status, StatusAttribute};

    let tag = session
        .run_command("LIST \"\" \"*\" RETURN (STATUS (MESSAGES UNSEEN UIDNEXT UIDVALIDITY HIGHESTMODSEQ))")
        .await?;
    let mut all = HashMap::new();
    loop {
        let said = session.read_response().await?.context("the server closed the connection")?;
        match said.parsed() {
            Response::Done { tag: done, status, information, .. } if *done == tag => {
                return match status {
                    Status::Ok => Ok(all),
                    _ => bail!("{}", information.as_deref().unwrap_or("the server refused")),
                };
            }
            Response::MailboxData(MailboxDatum::Status { mailbox, status }) => {
                let mut counts = Counts::default();
                for attribute in status {
                    match *attribute {
                        StatusAttribute::Messages(n) => counts.messages = n,
                        StatusAttribute::Unseen(n) => counts.unseen = n,
                        StatusAttribute::UidNext(n) => counts.uid_next = n,
                        StatusAttribute::UidValidity(n) => counts.uid_validity = n,
                        StatusAttribute::HighestModSeq(n) => counts.modseq = n,
                        _ => {}
                    }
                }
                all.insert(mailbox.to_string(), counts);
            }
            _ => {}
        }
    }
}

/// Whether a folder here is all that the server's is, so that opening it
/// would find nothing.
fn is_as_left(store: &Store, account_id: AccountId, folder: &Folder, counts: &Counts) -> bool {
    // The drafts here are compared with the folder every time.
    if folder.role == MailboxRole::Drafts || counts.modseq == 0 {
        return false;
    }
    let left = || -> Result<bool> {
        let mailbox = store.upsert_mailbox(account_id, &folder.path, folder.role)?;
        if store.followed_to(mailbox)? != Some(counts.modseq)
            || !store.unconfirmed_moves(mailbox)?.is_empty()
            || store.set_uid_validity(mailbox, counts.uid_validity)?
        {
            return Ok(false);
        }
        store.set_server_total(mailbox, counts.messages)?;
        store.holds_what_the_server_does(mailbox)
    };
    left().unwrap_or(false)
}

/// What the connection that waits for mail brought in by itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct News {
    pub fetched: usize,
    pub reconciled: usize,
    pub ingested: Vec<MessageId>,
    /// The server said that it is holding back its answers.
    pub slowed: bool,
}

impl News {
    pub fn is_empty(&self) -> bool {
        self.fetched == 0 && self.reconciled == 0
    }
}

/// Keeps an account's folders up to date over the connection that waits for
/// mail.
///
/// That connection is open, signed in and has the inbox selected, so what came
/// is here two answers after the server spoke of it. Handed to a sync, it
/// waited for a connection to be opened, and before that for the sync that was
/// running, which on a Gmail account that is being slowed down takes minutes.
pub(crate) struct Follower {
    store: Store,
    config: AccountConfig,
    /// The folders as they were when last looked into.
    seen: HashMap<String, Counts>,
    /// The folders the server listed that are not the ones here, once told of.
    told: Vec<String>,
}

/// What a look at all of the folders came to.
pub(crate) struct Around {
    pub news: News,
    /// The inbox is not the selected folder any more.
    pub moved: bool,
    /// Folders were made, renamed or deleted elsewhere.
    pub folders_changed: bool,
}

impl Follower {
    pub fn new(store: Store, config: AccountConfig) -> Self {
        Self { store, config, seen: HashMap::new(), told: Vec::new() }
    }

    fn account(&self) -> Option<AccountId> {
        let accounts = self.store.accounts().ok()?;
        accounts.into_iter().find(|a| a.email.eq_ignore_ascii_case(&self.config.email)).map(|a| a.id)
    }

    /// Selects the inbox and brings what is new in it. None where it was never
    /// synced: all of it would be new, and that is a sync's work.
    pub async fn catch_up(
        &self,
        session: &mut Session,
        on_arrival: &mut impl FnMut(Vec<Arrival>, usize),
    ) -> Result<Option<News>> {
        let Some(account_id) = self.account() else { return Ok(None) };
        let inbox = inboxes_of(&self.store, account_id)
            .into_iter()
            .find(|folder| folder.path.eq_ignore_ascii_case("INBOX"));
        let Some(inbox) = inbox else { return Ok(None) };
        let mailbox = self.store.upsert_mailbox(account_id, &inbox.path, inbox.role)?;
        if self.store.max_uid(mailbox)? == 0 {
            return Ok(None);
        }
        let mut news = News::default();
        self.visit(session, account_id, &inbox, &mut news, on_arrival).await?;
        Ok(Some(news))
    }

    /// Asks again which tab each message of the inbox is in. It has to be the
    /// selected folder. None as in [`Self::catch_up`].
    pub async fn sort_again(&self, session: &mut Session) -> Result<Option<News>> {
        let Some(account_id) = self.account() else { return Ok(None) };
        let inbox = inboxes_of(&self.store, account_id)
            .into_iter()
            .find(|folder| folder.path.eq_ignore_ascii_case("INBOX"));
        let Some(inbox) = inbox else { return Ok(None) };
        let mailbox = self.store.upsert_mailbox(account_id, &inbox.path, inbox.role)?;
        let mut reconciled = put_in_conversations(&self.store, session, mailbox).await;
        reconciled += sort_into_tabs(&self.store, session, mailbox, true).await;
        let slowed = session.as_mut().take_throttled();
        Ok(Some(News { reconciled, slowed, ..News::default() }))
    }

    async fn visit(
        &self,
        session: &mut Session,
        account_id: AccountId,
        folder: &Folder,
        news: &mut News,
        on_arrival: &mut impl FnMut(Vec<Arrival>, usize),
    ) -> Result<()> {
        news.fetched += sync_folder(
            &self.store,
            session,
            account_id,
            folder,
            Depth::News,
            &self.config,
            &mut news.ingested,
            &mut news.reconciled,
            &mut |progress| {
                if let Progress::Arrived { mail, count } = progress {
                    on_arrival(mail, count);
                }
            },
        )
        .await?;
        news.slowed |= session.as_mut().take_throttled();
        Ok(())
    }

    /// Asks what every other folder holds, and looks into those where that is
    /// not what is here.
    ///
    /// Only the inbox is waited on. What was sent, filed or thrown away on
    /// another device was not here until the next full sync, which is when the
    /// app is next started.
    ///
    /// `starred`: the messages, by Gmail's ids, whose star changed. That is in
    /// no count, so the folders they are in are looked into all the same.
    pub async fn look_around(&mut self, session: &mut Session, starred: &HashSet<u64>) -> Result<Around> {
        let mut around = Around { news: News::default(), moved: false, folders_changed: false };
        let Some(account_id) = self.account() else { return Ok(around) };
        let counts = folder_counts(session).await?;
        let with_starred = self.store.mailboxes_with(account_id, starred)?;
        let here: HashMap<String, peakmail_core::Mailbox> = self
            .store
            .mailboxes()?
            .into_iter()
            .filter(|mailbox| mailbox.account_id == account_id)
            .map(|mailbox| (mailbox.path.clone(), mailbox))
            .collect();

        if self.config.folders.is_empty() {
            let mut other: Vec<String> = counts.keys().filter(|path| !here.contains_key(*path)).cloned().collect();
            other.extend(here.keys().filter(|path| !counts.contains_key(*path)).cloned());
            other.sort();
            around.folders_changed = !other.is_empty() && other != self.told;
            self.told = other;
        }

        for (path, now) in counts {
            let Some(mailbox) = here.get(&path) else { continue };
            // The first comparison of a folder is a sync's to make.
            if mailbox.role == MailboxRole::Inbox || self.store.followed_to(mailbox.id)?.is_none() {
                continue;
            }
            let same = match self.seen.get(&path) {
                Some(before) => !now.differ(before),
                None => now.messages == mailbox.total && now.unseen == mailbox.unread,
            };
            if !same || with_starred.contains(&mailbox.id) {
                let folder = Folder { path: path.clone(), role: mailbox.role };
                around.moved = true;
                self.visit(session, account_id, &folder, &mut around.news, &mut |_, _| {}).await?;
            }
            self.seen.insert(path, now);
        }
        Ok(around)
    }
}

/// Writes a folder listing into the store.
fn register(store: &Store, account_id: AccountId, folders: &[Folder]) {
    for folder in folders {
        if let Err(e) = store.upsert_mailbox(account_id, &folder.path, folder.role) {
            log::warn!("could not register folder {}: {e:#}", folder.path);
        }
    }
}

/// The account's inboxes, as the store already knows them.
///
/// Empty when the account has never been synced, which is the caller's signal
/// that it has to ask the server after all.
fn inboxes_of(store: &Store, account_id: AccountId) -> Vec<Folder> {
    store
        .mailboxes()
        .unwrap_or_default()
        .into_iter()
        .filter(|mailbox| mailbox.account_id == account_id && mailbox.role == MailboxRole::Inbox)
        .map(|mailbox| Folder { path: mailbox.path, role: mailbox.role })
        .collect()
}

/// What a backfill managed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackfillReport {
    pub fetched: usize,
    /// Whether there is still older mail on the server after this.
    pub more: bool,
}

impl BackfillReport {
    pub fn summary(&self) -> String {
        match (self.fetched, self.more) {
            (0, _) => "No older messages".into(),
            (1, true) => "1 older message \u{00b7} more to come".into(),
            (1, false) => "1 older message \u{00b7} that is all of it".into(),
            (n, true) => format!("{n} older messages \u{00b7} more to come"),
            (n, false) => format!("{n} older messages \u{00b7} that is all of it"),
        }
    }
}

/// Fetches the next batch of mail *older* than anything stored for a folder.
///
/// The ordinary sync only ever looks above the highest UID it has, which is
/// what makes it one round trip and usually nothing. This is the other
/// direction, and it is asked for rather than automatic: pulling a decade of
/// archive is a decision, not a side effect of opening a folder.
///
/// A `UID SEARCH` first, and the extra round trip earns its keep. A UID range
/// says nothing about how many messages are in it — deletions leave gaps — so
/// fetching `1:<lowest>` blind could ask for one message or forty thousand.
/// Searching says exactly which UIDs exist, and the newest `batch` of those is
/// what gets fetched.
pub async fn backfill(
    store: Store,
    config: &AccountConfig,
    folder: &str,
    mailbox_id: MailboxId,
    account_id: AccountId,
    batch: usize,
    mut progress: impl FnMut(f32),
) -> Result<BackfillReport> {
    let lowest = store.min_uid(mailbox_id)?;
    if lowest <= 1 {
        // Either the folder is empty here, or UID 1 is already stored and
        // there is nothing below it to ask for.
        return Ok(BackfillReport::default());
    }

    let credentials = config.credentials().await?;
    let mut session = connect(config, &credentials).await?;
    let result = backfill_folder(
        &store,
        &mut session,
        folder,
        mailbox_id,
        account_id,
        lowest,
        batch,
        is_gmail(config),
        &mut progress,
    )
    .await;
    session.logout().await.ok();
    result
}

#[allow(clippy::too_many_arguments)]
async fn backfill_folder(
    store: &Store,
    session: &mut Session,
    folder: &str,
    mailbox_id: MailboxId,
    account_id: AccountId,
    lowest: u32,
    batch: usize,
    sorted: bool,
    progress: &mut impl FnMut(f32),
) -> Result<BackfillReport> {
    let status =
        session.select(folder).await.with_context(|| format!("selecting {folder}"))?;
    store.set_server_total(mailbox_id, status.exists).ok();

    let older = session
        .uid_search(format!("UID 1:{}", lowest - 1))
        .await
        .with_context(|| format!("looking for older mail in {folder}"))?;
    if older.is_empty() {
        return Ok(BackfillReport::default());
    }

    // Newest first, so a backfill walks backwards through the folder rather
    // than starting at mail from a decade ago.
    let mut uids: Vec<u32> = older.into_iter().collect();
    uids.sort_unstable_by(|a, b| b.cmp(a));

    let more = uids.len() > batch;
    uids.truncate(batch);

    const ITEMS: &str = "(UID FLAGS RFC822.SIZE BODY.PEEK[])";
    let mut fetched = 0usize;

    // The one thing here that *can* be measured: the search has already said
    // exactly how many messages are coming, so the bar fills honestly instead
    // of sweeping for the minute a thousand messages takes.
    let wanted = uids.len().max(1);
    let mut done = 0usize;

    for chunk in uids.chunks(FETCH_BATCH as usize) {
        let set = crate::outbox::sequence_set(chunk);
        let messages = session.uid_fetch(&set, ITEMS).await?;
        let parsed = collect_batch(messages, account_id, mailbox_id).await?;
        if !parsed.is_empty() {
            fetched += store.ingest(&parsed)?.len();
        }

        // Counted from what was asked for rather than from what was stored: a
        // message already here is one fewer to fetch, not a stall.
        done += chunk.len();
        progress(done as f32 / wanted as f32);
    }

    if fetched > 0 {
        put_in_conversations(store, session, mailbox_id).await;
        if sorted {
            sort_into_tabs(store, session, mailbox_id, false).await;
        }
    }

    Ok(BackfillReport { fetched, more })
}

/// Files a copy of a sent message in a folder on the server.
///
/// A connection of its own, right after the send. It is deliberately not
/// wrapped into the send itself: a message the SMTP server has accepted has
/// been sent, and failing the send because the copy could not be filed would
/// report a worse outcome than the one that happened.
///
/// The `\Seen` flag is set, because you have read what you wrote, and the
/// internal date is left to the server — an `APPEND` without one is stamped
/// with now, which is when it was sent.
pub async fn append_to_folder(
    config: &AccountConfig,
    credentials: &Credentials,
    folder: &str,
    message: &str,
) -> Result<()> {
    append_all(config, credentials, folder, std::slice::from_ref(&message)).await
}

/// Files several messages in one folder, on one connection.
///
/// The copies of a message sent to forty people one at a time: forty appends
/// in one session, not forty logins. Stops at the first refusal, since the
/// next would be refused for the same reason.
pub async fn append_all(
    config: &AccountConfig,
    credentials: &Credentials,
    folder: &str,
    messages: &[&str],
) -> Result<()> {
    let mut session = connect(config, credentials).await?;
    let mut result = Ok(());
    for message in messages {
        result = session
            .append(folder, Some("(\\Seen)"), None, message.as_bytes())
            .await
            .with_context(|| format!("appending to {folder}"));
        if result.is_err() {
            break;
        }
    }
    session.logout().await.ok();
    result
}

/// Sends one account's queued changes and hangs up, without syncing.
///
/// The fast path for something that just happened: archiving a message should
/// reach the server in the next few seconds, not at the next full sync. A
/// connection of its own rather than the sync's, because the sync is not
/// running — and if it is, it drains the same queue, one after the other, and
/// the second finds it empty.
///
/// Returns `Ok(None)` when the account owes nothing, which is the common case
/// and costs no connection at all.
pub async fn push_account(
    store: Store,
    config: &AccountConfig,
) -> Result<Option<crate::outbox::PushReport>> {
    // Looked up rather than registered: this must not bring an account into
    // existence as a side effect of having nothing to say about it.
    let account_id = store
        .accounts()?
        .into_iter()
        .find(|a| a.email.eq_ignore_ascii_case(&config.email))
        .map(|a| a.id);
    let Some(account_id) = account_id else { return Ok(None) };

    let drafts = store.owes_drafts(account_id, i64::MAX)?;
    if store.pending_count(account_id)? == 0 && !drafts {
        return Ok(None);
    }

    let credentials = config.credentials().await?;
    let mut session = connect(config, &credentials).await?;
    let mut report = crate::outbox::push_pending(&store, &mut session, account_id).await;
    if let (Ok(report), true) = (&mut report, drafts) {
        match crate::drafts::push_drafts(&store, &mut session, account_id, i64::MAX).await {
            Ok(done) => report.done += done,
            Err(e) => {
                log::warn!("could not save the drafts on the server: {e:#}");
                report.failed += 1;
            }
        }
    }
    session.logout().await.ok();
    report.map(Some)
}

/// What to do to a folder on the server. The paths are in the server's own
/// spelling: see [`folder_name`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderOp {
    /// Create `path`, and subscribe so other clients show it too.
    Create { path: String },
    /// Rename `from` to `to`. Servers move the children with it.
    Rename { from: String, to: String },
    /// Delete `path` and everything in it.
    Delete { path: String },
}

impl FolderOp {
    /// What the status bar says while this is in flight.
    pub fn describing(&self) -> String {
        let read = folder_name::decode;
        match self {
            FolderOp::Create { path } => format!("Creating {}\u{2026}", read(path)),
            FolderOp::Rename { from, to } => {
                format!("Renaming {} to {}\u{2026}", read(from), read(to))
            }
            FolderOp::Delete { path } => format!("Deleting {}\u{2026}", read(path)),
        }
    }
}

/// Runs one folder operation and hangs up.
///
/// A connection per operation rather than a pooled session: these happen at
/// human speed, minutes apart, and a session held open between them is a
/// session that has silently timed out by the time it is used.
pub async fn folder_op(
    config: &AccountConfig,
    credentials: &Credentials,
    op: &FolderOp,
) -> Result<()> {
    let mut session = connect(config, credentials).await?;
    let result = run_folder_op(&mut session, op).await;
    session.logout().await.ok();
    result
}

async fn run_folder_op(session: &mut Session, op: &FolderOp) -> Result<()> {
    match op {
        FolderOp::Create { path } => {
            session.create(path).await.with_context(|| format!("creating {path}"))?;
            // Unsubscribed folders are invisible in clients that list only
            // subscriptions, which is most of them.
            if let Err(e) = session.subscribe(path).await {
                log::warn!("created {path} but could not subscribe to it: {e}");
            }
        }
        FolderOp::Rename { from, to } => {
            session.rename(from, to).await.with_context(|| format!("renaming {from}"))?;
            session.unsubscribe(from).await.ok();
            if let Err(e) = session.subscribe(to).await {
                log::warn!("renamed {from} but could not subscribe to {to}: {e}");
            }
        }
        FolderOp::Delete { path } => {
            // Unsubscribe first: a subscription to a folder that no longer
            // exists is a stale entry other clients will keep showing.
            session.unsubscribe(path).await.ok();
            session.delete(path).await.with_context(|| format!("deleting {path}"))?;
        }
    }
    Ok(())
}

/// The server's hierarchy delimiter, from `LIST "" ""` — the one query whose
/// whole purpose is to report it.
///
/// It varies: `/` on Gmail, `.` on Dovecot's default layout, `\` on some
/// Exchange front ends. Assuming one is how a client ends up creating a folder
/// literally named `Work/Invoices` next to the hierarchy it meant to build.
pub async fn hierarchy_delimiter(
    config: &AccountConfig,
    credentials: &Credentials,
) -> Result<Option<String>> {
    let mut session = connect(config, credentials).await?;
    let delimiter = root_delimiter(&mut session).await;
    session.logout().await.ok();
    delimiter
}

async fn root_delimiter(session: &mut Session) -> Result<Option<String>> {
    let mut names = session.list(Some(""), Some("")).await?;
    let mut delimiter = None;
    while let Some(name) = names.next().await {
        if let Some(found) = name?.delimiter() {
            delimiter = Some(found.to_string());
        }
    }
    Ok(delimiter)
}

/// A folder as the server described it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub path: String,
    pub role: MailboxRole,
}

pub type Session = async_imap::Session<Transport>;
type Client = async_imap::Client<Transport>;

/// Connects and authenticates, then hangs up — the IMAP half of a settings
/// pane's "test connection".
///
/// Logging out rather than leaking the session matters: some servers cap
/// concurrent connections low enough that a few abandoned tests would lock the
/// account out of syncing.
pub async fn verify(config: &AccountConfig, credentials: &Credentials) -> Result<()> {
    let mut session = connect(config, credentials).await?;
    session.logout().await.ok();
    Ok(())
}

/// Connects and authenticates, handing back a session ready for commands.
///
/// Public so the watcher can open a connection of its own: a session sitting
/// in `IDLE` accepts nothing else, so it cannot be the sync's.
/// Opens an ordinary connection: one that is expected to be answering.
pub async fn connect_session(
    config: &AccountConfig,
    credentials: &Credentials,
) -> Result<Session> {
    connect_with(config, credentials, None).await
}

/// Opens a connection for a watcher, which will spend its life in `IDLE`.
///
/// A sync connection that says nothing for two minutes is dead. An idling one
/// saying nothing for twenty-five is doing exactly what it was told to, so it
/// gets a tolerance longer than the interval it waits for — see
/// [`crate::idle`], which owns that number.
pub async fn connect_idle_session(
    config: &AccountConfig,
    credentials: &Credentials,
    quiet_for: std::time::Duration,
) -> Result<Session> {
    connect_with(config, credentials, Some(quiet_for)).await
}

async fn connect(config: &AccountConfig, credentials: &Credentials) -> Result<Session> {
    connect_with(config, credentials, None).await
}

/// Opens a connection that counts what it reads, for a caller showing
/// progress over a fetch large enough to need one.
async fn connect_metered(
    config: &AccountConfig,
    credentials: &Credentials,
    meter: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> Result<Session> {
    let host = config.imap_host.trim();
    if host.is_empty() {
        bail!("no IMAP server configured for {}", config.email);
    }
    let stream =
        Transport::connect_metered(host, config.imap_port, config.imap_security, meter).await?;
    finish_connecting(stream, config, credentials).await
}

async fn connect_with(
    config: &AccountConfig,
    credentials: &Credentials,
    quiet_for: Option<std::time::Duration>,
) -> Result<Session> {
    let host = config.imap_host.trim();
    if host.is_empty() {
        bail!("no IMAP server configured for {}", config.email);
    }

    let stream = match quiet_for {
        Some(idle) => {
            Transport::connect_quiet(host, config.imap_port, config.imap_security, idle).await?
        }
        None => Transport::connect(host, config.imap_port, config.imap_security).await?,
    };
    finish_connecting(stream, config, credentials).await
}

/// The greeting, the optional upgrade and the login — everything after the
/// socket exists, which is the same whichever way it was opened.
///
/// Under one deadline. The connection's own is two minutes of silence, and half
/// an hour for a watcher's, which is a long time to say "Connecting".
async fn finish_connecting(
    stream: Transport,
    config: &AccountConfig,
    credentials: &Credentials,
) -> Result<Session> {
    let limit = crate::stream::CONNECT_TIMEOUT;
    crate::stream::within(limit, config.imap_host.trim(), greet_and_log_in(stream, config, credentials)).await
}

async fn greet_and_log_in(
    stream: Transport,
    config: &AccountConfig,
    credentials: &Credentials,
) -> Result<Session> {
    let host = config.imap_host.trim();
    let mut client = async_imap::Client::new(stream);
    client
        .read_response()
        .await
        .context("reading the server greeting")?
        .context("connection closed before the server said hello")?;

    if config.imap_security == Security::Starttls {
        client = upgrade(client, host).await?;
    }

    authenticate(client, config, credentials).await
}

/// Negotiates STARTTLS and hands back a client speaking over the encrypted
/// connection.
async fn upgrade(mut client: Client, host: &str) -> Result<Client> {
    client
        .run_command_and_check_ok("STARTTLS", None)
        .await
        .with_context(|| format!("{host} refused STARTTLS"))?;

    // `into_inner` drops the read buffer along with the client. That is what
    // is wanted: anything the server pipelined before the handshake arrived in
    // the clear, and carrying it into the encrypted session would let an
    // attacker inject responses.
    let secured = client.into_inner().upgrade(host).await?;

    let mut client = async_imap::Client::new(secured);
    // A server does not re-greet after STARTTLS, so unlike the initial
    // connect there is no response to read here.
    client
        .run_command_and_check_ok("NOOP", None)
        .await
        .with_context(|| format!("{host} did not answer after the TLS upgrade"))?;
    Ok(client)
}

async fn authenticate(
    client: Client,
    config: &AccountConfig,
    credentials: &Credentials,
) -> Result<Session> {
    let user = config.user();

    let outcome = match credentials {
        // The error carries the client back so it can be reused; we only want
        // the reason, and we do not want a password in the message.
        Credentials::Password(password) => {
            client.login(user, password).await.map_err(|(e, _)| e)
        }
        Credentials::Bearer(token) => client
            .authenticate("XOAUTH2", XOAuth2 { user: user.to_string(), token: token.clone() })
            .await
            .map_err(|(e, _)| e),
    };

    outcome.map_err(|e| {
        let reason = describe(&e);
        let message = match credentials {
            // Google drops every app password when the account's own changes,
            // and says no more about it than that the credentials are wrong.
            Credentials::Password(_) if config.imap_host.trim() == "imap.gmail.com" => format!(
                "{user}: {reason} — Google may have revoked the app password, which it does when \
                 your Google password changes. Make a new one and put it in Settings \u{203a} \
                 Accounts"
            ),
            Credentials::Password(_) => format!("{user}: {reason}"),
            // Microsoft turns away a good token in the same words as a bad one
            // when the mailbox has IMAP switched off, which is how it starts.
            Credentials::Bearer(_) if config.auth == Auth::MicrosoftOauth => format!(
                "{user}: {reason} — check that IMAP is turned on for this mailbox. If it is, \
                 sign in with Microsoft again to grant access"
            ),
            Credentials::Bearer(_) => format!(
                "{user}: {reason} — if this keeps failing, sign in with Google again to \
                 grant access"
            ),
        };
        // A `NO` or `BAD` is the server answering, and the answer is no. That
        // is a different thing from a connection that dropped mid-login, and
        // callers need to tell them apart: retrying a dropped connection is
        // how you get through a flaky network, while retrying a refused login
        // is how a mail host's brute-force protection learns your address.
        match e {
            async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_) => {
                anyhow::Error::new(LoginRefused { message })
            }
            _ => anyhow::anyhow!(message),
        }
    })
}

/// The server answered a login with a refusal.
///
/// Its own type so that anything holding the error can ask "was this the
/// password?" without matching on the server's wording, which varies by
/// server and by language. See [`is_login_refused`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginRefused {
    pub message: String,
}

impl std::fmt::Display for LoginRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LoginRefused {}

/// Whether an error, under whatever context was added to it on the way up,
/// is a server refusing a login.
pub fn is_login_refused(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<LoginRefused>())
}

/// Turns an IMAP error into something worth putting in front of a person.
///
/// A `NO` response is where the useful part is — `[AUTHENTICATIONFAILED]
/// Invalid credentials` is exactly what someone needs to see — but the library
/// wraps it in the debug formatting of its own response struct, so the
/// sentence arrives as `no response: code: None, info: Some("…")`. This digs
/// the server's text back out.
fn describe(error: &async_imap::error::Error) -> String {
    use async_imap::error::Error;

    match error {
        Error::No(detail) | Error::Bad(detail) => {
            unwrap_info(detail).unwrap_or_else(|| detail.clone())
        }
        Error::ConnectionLost => {
            "the server closed the connection during login".to_string()
        }
        other => other.to_string(),
    }
}

/// Pulls `X` out of `… info: Some("X") …`, undoing the debug escaping.
fn unwrap_info(detail: &str) -> Option<String> {
    let start = detail.find("info: Some(\"")? + "info: Some(\"".len();
    let rest = &detail[start..];
    // The payload ends at the closing quote, which cannot itself be escaped
    // in practice — IMAP response text is not quoted.
    let end = rest.rfind("\")")?;
    let text = rest[..end].replace("\\\"", "\"").replace("\\\\", "\\");

    let text = text.trim();
    // Servers append a parenthesized status that adds nothing: Gmail's
    // "(Failure)" after an already-explicit authentication failure.
    let text = text.strip_suffix("(Failure)").unwrap_or(text).trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The SASL exchange for `AUTHENTICATE XOAUTH2`.
///
/// A server that rejects the token replies with a challenge carrying a JSON
/// error rather than failing outright, and expects an empty line before it
/// will send the final `NO`. Answering the first challenge and then nothing
/// afterwards is what gets the real error out of it instead of a hang.
struct XOAuth2 {
    user: String,
    token: String,
}

impl async_imap::Authenticator for XOAuth2 {
    type Response = String;

    fn process(&mut self, challenge: &[u8]) -> Self::Response {
        if challenge.is_empty() {
            return oauth::xoauth2(&self.user, &self.token);
        }
        log::debug!(
            "XOAUTH2 was refused for {}: {}",
            self.user,
            String::from_utf8_lossy(challenge)
        );
        String::new()
    }
}

async fn list_folders(session: &mut Session, config: &AccountConfig) -> Result<Vec<Folder>> {
    use async_imap::imap_proto::NameAttribute;

    let mut folders = Vec::new();
    {
        let mut names = session.list(Some(""), Some("*")).await?;
        while let Some(name) = names.next().await {
            let name = name?;

            // \Noselect marks a container that holds other folders but no
            // messages; selecting it is an error.
            if name.attributes().contains(&NameAttribute::NoSelect) {
                continue;
            }

            // SPECIAL-USE (RFC 6154) is authoritative when the server offers
            // it. Otherwise fall back to guessing from the name.
            let role = name
                .attributes()
                .iter()
                .find_map(|attr| match attr {
                    NameAttribute::Sent => Some(MailboxRole::Sent),
                    NameAttribute::Drafts => Some(MailboxRole::Drafts),
                    NameAttribute::Archive | NameAttribute::All => Some(MailboxRole::Archive),
                    NameAttribute::Trash => Some(MailboxRole::Trash),
                    NameAttribute::Junk => Some(MailboxRole::Junk),
                    _ => None,
                })
                .unwrap_or_else(|| MailboxRole::guess(name.name()));

            folders.push(Folder { path: name.name().to_string(), role });
        }
    }

    // An explicit folder list in the config wins.
    if !config.folders.is_empty() {
        folders.retain(|f| {
            config.folders.iter().any(|wanted| wanted.eq_ignore_ascii_case(&f.path))
        });
    }

    // INBOX first, so the folder people care about is populated first.
    folders.sort_by_key(|f| (f.role.sort_key(), f.path.clone()));
    Ok(folders)
}

/// How much of a folder a sync looks into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Depth {
    /// All of it: older mail not here yet, and a first comparison.
    Whole,
    /// What is new, and what changed since it was compared. For the connection
    /// that waits for mail, which has to be back waiting soon.
    News,
}

/// Syncs one folder, returning how many messages were stored.
#[allow(clippy::too_many_arguments)]
async fn sync_folder(
    store: &Store,
    session: &mut Session,
    account_id: AccountId,
    folder: &Folder,
    depth: Depth,
    config: &AccountConfig,
    ingested: &mut Vec<MessageId>,
    reconciled: &mut usize,
    progress: &mut impl FnMut(Progress),
) -> Result<usize> {
    let mailbox_id = store.upsert_mailbox(account_id, &folder.path, folder.role)?;
    // Before the folder is opened, so that the server had been told about all
    // of them when it answered.
    let moved_here = store.unconfirmed_moves(mailbox_id)?;

    let status = session
        .select(&folder.path)
        .await
        .with_context(|| format!("selecting {}", folder.path))?;

    // The `SELECT` has just said it: the list can then show how much of a
    // folder is actually downloaded without a round trip of its own.
    let record_size = || {
        if let Err(e) = store.set_server_total(mailbox_id, status.exists) {
            log::warn!("could not record the size of {}: {e:#}", folder.path);
        }
    };

    // Nobody is told of mail that was there before the folder was first looked
    // into, nor of what is read again because the server renumbered it.
    let mut announce = folder.role == MailboxRole::Inbox && store.is_known(mailbox_id)?;

    // Before anything is read or removed on the strength of a UID. If the
    // server has renumbered this folder, every UID here means something else
    // now, and the fetch below must start from an empty folder rather than
    // reconcile against rows that no longer refer to anything.
    if let Some(validity) = status.uid_validity {
        match store.set_uid_validity(mailbox_id, validity) {
            Ok(true) => {
                announce = false;
                log::info!(
                    "{} was renumbered by the server; its local copy has been cleared",
                    folder.path
                )
            }
            Ok(false) => {}
            Err(e) => log::warn!("could not check the UIDVALIDITY of {}: {e:#}", folder.path),
        }
    }

    if status.exists == 0 {
        record_size();
        // Emptied somewhere else. The server is unambiguous here in a way it
        // never is inside `refresh_flags` -- which is not even reached, since
        // there is nothing to ask about -- so this is where a folder that has
        // been cleared elsewhere gets cleared here.
        match store.clear_mailbox(mailbox_id, &folder.path) {
            Ok(0) => {}
            Ok(n) => {
                *reconciled += n;
                log::info!("{} is empty on the server; dropped {n} here", folder.path)
            }
            Err(e) => log::warn!("could not empty {}: {e:#}", folder.path),
        }
        // Nothing is all there is to compare, so this counts as compared: the
        // first message to be put here is then looked for as any other is.
        if let Some(now) = status.highest_modseq.filter(|&now| now > 0) {
            store.set_followed_to(mailbox_id, now)?;
        }
        *reconciled += settle_moves(store, folder, &moved_here);
        settle_drafts(store, mailbox_id, folder, status.uid_next);
        return Ok(0);
    }

    let since = store.max_uid(mailbox_id)?;
    // At once where there is much to fetch, for whoever watches it come in. A
    // message or two is here in a moment, and would be offered until then as
    // older mail left to download.
    let much = since == 0 || status.uid_next.is_none_or(|next| next.saturating_sub(since) > FETCH_BATCH);
    if much {
        record_size();
    }
    let ranges = match (since, status.uid_next) {
        // More may be missing than one request should bring back: a first sync
        // that was cut short, or a long time away. Everything in one answer
        // would be held in memory at once, and lost at once if the connection
        // went. An ordinary sync is well under this and asks nothing extra.
        (1.., Some(next)) if next.saturating_sub(since) > FETCH_BATCH => {
            let found = session.uid_search(format!("UID {}:*", since + 1)).await?;
            later_ranges(since, found.into_iter().collect())
        }
        // The next message to arrive would be the first since: none has. What
        // brought us here was one deleted, or read, somewhere else.
        (1.., Some(next)) if next == since + 1 => Vec::new(),
        _ => fetch_ranges(since, status.exists, config.initial_limit),
    };

    let gmail = is_gmail(config);
    let sorted = gmail && folder.role == MailboxRole::Inbox;

    let mut arrived: Vec<Arrival> = Vec::new();
    // Not what has been read already, on a phone say, before it came here.
    let mut unread = 0;
    let mut stored = 0usize;
    for range in ranges {
        let before = stored;
        let (copied, batch) =
            fetch_range(store, session, account_id, mailbox_id, &range, gmail).await?;
        stored += copied.len();
        for copy in &copied {
            if ingested.len() < MAX_INGESTED {
                ingested.push(copy.id);
            }
            if !announce || copy.flags.is_seen() {
                continue;
            }
            unread += 1;
            if arrived.len() < MAX_ARRIVALS {
                arrived.push(Arrival {
                    account: config.name.clone(),
                    from: match copy.from.name.trim().is_empty() {
                        true => copy.from.addr.clone(),
                        false => copy.from.name.clone(),
                    },
                    from_addr: copy.from.addr.clone(),
                    subject: copy.subject.clone(),
                    message: copy.id,
                    date: copy.date,
                    rfc_message_id: copy.rfc_message_id.clone(),
                });
            }
        }

        if !batch.is_empty() {
            let new = store.ingest(&batch)?;
            stored += new.len();

            // Everything new, from every folder. What lands in a filed folder
            // is still mail that arrived, and a rule that only ever sees the
            // inbox cannot be written to watch anything else.
            if ingested.len() < MAX_INGESTED {
                // Not what is still being written, by this app among others.
                ingested.extend(
                    new.iter().filter(|new| !batch[new.position].flags.is_draft()).map(|new| new.id),
                );
            }

            // Only the inbox, and only up to a handful. The rest of the
            // folders are where mail is filed, not where it lands, and a
            // notification for every message a rule moved is a notification
            // for the filing rather than for the mail.
            if announce {
                for ingested in &new {
                    let msg = &batch[ingested.position];
                    if msg.flags.is_seen() {
                        continue;
                    }
                    unread += 1;
                    if arrived.len() >= MAX_ARRIVALS {
                        continue;
                    }
                    arrived.push(Arrival {
                        account: config.name.clone(),
                        from: match msg.from.name.trim().is_empty() {
                            true => msg.from.addr.clone(),
                            false => msg.from.name.clone(),
                        },
                        from_addr: msg.from.addr.clone(),
                        subject: msg.subject.clone(),
                        message: ingested.id,
                        date: msg.date,
                        rfc_message_id: msg.rfc_message_id.clone(),
                    });
                }
            }
        }

        // Before anything is said of it, or a newsletter shows among the mail
        // from people for a moment.
        if gmail && stored > before {
            *reconciled += put_in_conversations(store, session, mailbox_id).await;
        }
        if sorted && stored > before {
            *reconciled += sort_into_tabs(store, session, mailbox_id, false).await;
        }

        // Each batch, not only the folder at the end: a first sync of a large
        // folder is minutes of downloading, and a count that only moves when
        // a folder finishes reads as stuck for all of them.
        if stored > before {
            progress(Progress::Fetched { folder: folder.path.clone(), count: stored });
        }
    }
    if !much {
        record_size();
    }
    if !arrived.is_empty() {
        progress(Progress::Arrived { mail: arrived, count: unread });
    }

    // A folder that was first synced under a cap that has since been lifted
    // still has a hole below what it holds. Filled here, on the session
    // already open, and to completion — nothing waits for a button, and the
    // list grows underneath whoever is reading it.
    if config.initial_limit == 0 && depth == Depth::Whole {
        stored += fill_backwards(store, session, account_id, mailbox_id, folder, sorted, progress).await?;
    }

    if gmail {
        *reconciled += put_in_conversations(store, session, mailbox_id).await;
    }
    // All of it in a full sync, for what was put in another tab elsewhere.
    if sorted {
        *reconciled += sort_into_tabs(store, session, mailbox_id, depth == Depth::Whole).await;
    }

    // A first comparison lists the whole folder, and is a sync's to make.
    if depth == Depth::News && status.highest_modseq.is_some() && store.followed_to(mailbox_id)?.is_none() {
        return Ok(stored);
    }

    // Everything above was about mail that is new here. This is the other
    // direction: mail that is already here and has changed elsewhere.
    match refresh_flags(store, session, mailbox_id, &folder.path, status.highest_modseq).await {
        Ok((changed, missing)) => {
            *reconciled += changed;
            stored += fill_holes(store, session, account_id, mailbox_id, folder, gmail, &missing, progress).await?;
            if gmail && !missing.is_empty() {
                *reconciled += put_in_conversations(store, session, mailbox_id).await;
            }
            if sorted && !missing.is_empty() {
                *reconciled += sort_into_tabs(store, session, mailbox_id, false).await;
            }
            // Now that all of the folder is here, and only then.
            *reconciled += settle_moves(store, folder, &moved_here);
        }
        // Worth a line in the log and nothing more. The messages that were
        // fetched are stored either way, and the next sync tries again.
        Err(e) => log::warn!("could not refresh flags in {}: {e:#}", folder.path),
    }

    if depth == Depth::Whole {
        match read_headers_again(store, session, account_id, mailbox_id).await {
            Ok(changed) => *reconciled += changed,
            Err(e) => log::warn!("could not read misread headers in {} again: {e:#}", folder.path),
        }
    }

    settle_drafts(store, mailbox_id, folder, status.uid_next);
    Ok(stored)
}

/// Asks Gmail which conversation the messages of the selected folder are in, as
/// far as that is not known yet. Returns how many were in another here.
///
/// Failing is worth a line in the log: they stay as this app put them together,
/// and are asked about again next time.
async fn put_in_conversations(store: &Store, session: &mut Session, mailbox_id: MailboxId) -> usize {
    // A large account asks for all of its mail once, and nothing else can read
    // the store while an answer is put into it.
    const ASKED: usize = 10_000;
    const STORED: usize = 1_000;

    let mut moved = 0;
    let put = async {
        for uids in store.unthreaded(mailbox_id)?.chunks_mut(ASKED) {
            for said in ask_conversations(session, &uid_set(uids)).await?.chunks(STORED) {
                moved += store.put_in_conversations(mailbox_id, said)?;
            }
        }
        anyhow::Ok(())
    };
    if let Err(e) = put.await {
        log::warn!("could not ask which conversations the mail is in: {e:#}");
    }
    moved
}

/// Seconds since 1970 of a date as IMAP writes it: `" 7-Feb-1994 21:52:25 -0800"`.
fn internal_date(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

    let mut parts = text.split_whitespace();
    let (date, time, zone) = (parts.next()?, parts.next()?, parts.next()?);
    let mut date = date.split('-');
    let day: i64 = date.next()?.parse().ok()?;
    let month = date.next()?;
    let month = MONTHS.iter().position(|name| name.eq_ignore_ascii_case(month))? as i64 + 1;
    let year: i64 = date.next()?.parse().ok()?;
    let mut time = time.split(':').map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (time.next()??, time.next()??, time.next()??);
    let east = match zone.split_at_checked(1)? {
        ("+", _) => 1,
        ("-", _) => -1,
        _ => return None,
    };
    let zone: i64 = zone[1..].parse().ok()?;
    let ahead = east * (zone / 100 * 3600 + zone % 100 * 60);
    Some(peakmail_core::unix_from_civil(year, month, day) + hour * 3600 + minute * 60 + second - ahead)
}

/// Read here because `async_imap` has no word for `X-GM-THRID`.
async fn ask_conversations(session: &mut Session, uids: &str) -> Result<Vec<GmailMessage>> {
    use async_imap::imap_proto::{AttributeValue, Response, Status};

    let tag = session.run_command(format!("UID FETCH {uids} (UID INTERNALDATE X-GM-MSGID X-GM-THRID)")).await?;
    let mut told = Vec::new();
    loop {
        let said = session.read_response().await?.context("the server closed the connection")?;
        match said.parsed() {
            Response::Done { tag: done, status, information, .. } if *done == tag => {
                return match status {
                    Status::Ok => Ok(told),
                    _ => bail!("{}", information.as_deref().unwrap_or("the server refused")),
                };
            }
            // Not one that only says that a flag has changed.
            Response::Fetch(_, values) => {
                let (mut uid, mut message, mut thread, mut received) = (None, None, None, None);
                for value in values {
                    match value {
                        AttributeValue::Uid(n) => uid = Some(*n),
                        AttributeValue::InternalDate(date) => received = internal_date(date),
                        AttributeValue::GmailMsgId(n) => message = Some(*n),
                        AttributeValue::GmailThrId(n) => thread = Some(*n),
                        _ => {}
                    }
                }
                if let (Some(uid), Some(message), Some(thread)) = (uid, message, thread) {
                    told.push(GmailMessage { uid, message, thread, received });
                }
            }
            _ => {}
        }
    }
}

/// Asks Gmail which tab of the inbox its messages are in: those not asked about
/// yet, or `all`. The inbox has to be the selected folder. Returns how many
/// show in another tab than before.
///
/// Failing is worth a line in the log. What is not sorted shows in Primary, and
/// is asked about again next time.
async fn sort_into_tabs(store: &Store, session: &mut Session, mailbox_id: MailboxId, all: bool) -> usize {
    let sort = async {
        let untabbed = store.untabbed(mailbox_id)?;
        let span = if all { store.uid_range(mailbox_id)? } else { untabbed };
        let Some((low, high)) = span else { return Ok(0) };
        let found = ask_tabs(session, low, high).await?;
        store.put_in_tabs(mailbox_id, (low, high), &found)
    };
    match sort.await {
        Ok(moved) => moved,
        Err(e) => {
            let e: anyhow::Error = e;
            log::warn!("could not ask which tabs the mail is in: {e:#}");
            0
        }
    }
}

/// The UIDs from `low` to `high` that are in each tab but Primary.
///
/// In Gmail's own words (`X-GM-RAW`), which is the only way IMAP has of
/// asking. See [`peakmail_store::tabs`].
async fn ask_tabs(session: &mut Session, low: u32, high: u32) -> Result<Vec<(InboxTab, Vec<u32>)>> {
    // The fullest first: one new message is in one tab, and then found soon.
    const ASKED: [(InboxTab, &str); 4] = [
        (InboxTab::Updates, "updates"),
        (InboxTab::Promotions, "promotions"),
        (InboxTab::Social, "social"),
        (InboxTab::Forums, "forums"),
    ];
    let mut found = Vec::with_capacity(ASKED.len());
    for (tab, name) in ASKED {
        let uids = search_or_refusal(session, &format!("UID {low}:{high} X-GM-RAW \"category:{name}\"")).await?;
        let only_one = low == high && uids.contains(&low);
        found.push((tab, uids));
        if only_one {
            break;
        }
    }
    Ok(found)
}

/// A `UID SEARCH` that fails when the server says no.
///
/// `uid_search` answers that it found nothing, which for a tab would put all of
/// its mail in the first one.
async fn search_or_refusal(session: &mut Session, query: &str) -> Result<Vec<u32>> {
    use async_imap::imap_proto::{MailboxDatum, Response, Status};

    let tag = session.run_command(format!("UID SEARCH {query}")).await?;
    let mut uids = Vec::new();
    loop {
        let said = session.read_response().await?.context("the server closed the connection")?;
        match said.parsed() {
            Response::Done { tag: done, status, information, .. } if *done == tag => {
                return match status {
                    Status::Ok => Ok(uids),
                    _ => bail!("{}", information.as_deref().unwrap_or("the server refused")),
                };
            }
            Response::MailboxData(MailboxDatum::Search(found)) => uids.extend(found),
            _ => {}
        }
    }
}

/// See [`Store::settle_moves`].
fn settle_moves(store: &Store, folder: &Folder, moved_here: &[MessageId]) -> usize {
    let ours = matches!(folder.role, MailboxRole::Sent | MailboxRole::Drafts);
    match store.settle_moves(moved_here, ours) {
        Ok(settled) => settled,
        Err(e) => {
            log::warn!("could not settle what was moved into {}: {e:#}", folder.path);
            0
        }
    }
}

/// Reads again the headers an earlier version stored with a letter missing;
/// see [`Store::misread_headers`]. Once for each folder, and only the headers.
async fn read_headers_again(
    store: &Store,
    session: &mut Session,
    account_id: AccountId,
    mailbox_id: MailboxId,
) -> Result<usize> {
    let mut changed = 0;
    for uids in store.misread_headers(mailbox_id)?.chunks_mut(FETCH_BATCH as usize) {
        let mut read = Vec::with_capacity(uids.len());
        {
            let messages = session.uid_fetch(uid_set(uids), "(UID BODY.PEEK[HEADER])").await?;
            futures::pin_mut!(messages);
            while let Some(message) = messages.next().await {
                let message = message?;
                let Some(header) = message.header() else { continue };
                read.extend(parse::parse_message(
                    header,
                    account_id,
                    mailbox_id,
                    message.uid,
                    Flags::default(),
                ));
            }
        }
        changed += store.replace_headers(mailbox_id, &read)?;
    }
    store.headers_read_again(mailbox_id)?;
    if changed > 0 {
        log::info!("read the headers of {changed} messages again");
    }
    Ok(changed)
}

/// Compares the drafts here with the Drafts folder just read. Any other folder
/// says nothing about them.
fn settle_drafts(store: &Store, mailbox: MailboxId, folder: &Folder, uid_next: Option<u32>) {
    if folder.role == MailboxRole::Drafts
        && let Err(e) = store.settle_drafts(mailbox, uid_next)
    {
        log::warn!("could not compare the drafts with {}: {e:#}", folder.path);
    }
}

/// Downloads the messages in one range that are not here yet: the ones filed
/// from a copy already stored, and the ones to ingest.
async fn fetch_range(
    store: &Store,
    session: &mut Session,
    account_id: AccountId,
    mailbox_id: MailboxId,
    range: &Range,
    gmail: bool,
) -> Result<(Vec<Copied>, Vec<IncomingMessage>)> {
    // BODY.PEEK[] rather than BODY[]: syncing must not mark mail read on the
    // server as a side effect of downloading it.
    const ITEMS: &str = "(UID FLAGS RFC822.SIZE BODY.PEEK[])";
    const GMAIL_ITEMS: &str = "(UID FLAGS RFC822.SIZE X-GM-MSGID BODY.PEEK[])";

    if gmail {
        // Gmail lists a message under every label it has, All Mail included,
        // so most of an account is in two or three folders. Its id first, then
        // only what is not already here is downloaded; the rest is copied from
        // where it was stored.
        let listed = match range {
            Range::Uid(spec) => {
                collect_gmail_ids(range, session.uid_fetch(spec, "(UID FLAGS X-GM-MSGID)").await?).await?
            }
            Range::Sequence(spec) => {
                collect_gmail_ids(range, session.fetch(spec, "(UID FLAGS X-GM-MSGID)").await?).await?
            }
        };
        let (copied, mut missing) = store.copy_gmail(account_id, mailbox_id, &listed.known)?;
        missing.extend(listed.unknown);
        let batch = match missing.is_empty() {
            true => Vec::new(),
            false => {
                let messages = session.uid_fetch(&uid_set(&mut missing), GMAIL_ITEMS).await?;
                collect_batch(messages, account_id, mailbox_id).await?
            }
        };
        return Ok((copied, batch));
    }

    // `uid_fetch` and `fetch` return different stream types, so each arm
    // drains its own; `collect_batch` holds the logic they share.
    let batch = match range {
        Range::Uid(spec) => {
            let messages = session.uid_fetch(spec, ITEMS).await?;
            collect_batch(messages, account_id, mailbox_id).await?
        }
        Range::Sequence(spec) => {
            let messages = session.fetch(spec, ITEMS).await?;
            collect_batch(messages, account_id, mailbox_id).await?
        }
    };
    Ok((Vec::new(), batch))
}

/// Downloads mail the server has between the oldest and newest messages here
/// that never arrived.
///
/// Every other fetch looks above what is stored or below it, so what was lost
/// in between — PeakMail closed half way through a batch — stayed lost. Not
/// announced as arrivals: it is old mail, and was always meant to be here.
#[allow(clippy::too_many_arguments)]
async fn fill_holes(
    store: &Store,
    session: &mut Session,
    account_id: AccountId,
    mailbox_id: MailboxId,
    folder: &Folder,
    gmail: bool,
    missing: &[u32],
    progress: &mut impl FnMut(Progress),
) -> Result<usize> {
    let mut stored = 0;
    for uids in missing.chunks(FETCH_BATCH as usize) {
        let range = Range::Uid(uid_set(&mut uids.to_vec()));
        let (copied, batch) = fetch_range(store, session, account_id, mailbox_id, &range, gmail).await?;
        let found = copied.len() + store.ingest(&batch)?.len();
        if found > 0 {
            stored += found;
            progress(Progress::Fetched { folder: folder.path.clone(), count: found });
        }
    }
    Ok(stored)
}

/// Downloads everything older than what the folder already holds.
///
/// A batch at a time rather than one enormous `FETCH`, so the list fills in
/// visibly and a folder of a hundred thousand does not have to complete before
/// anything appears. Each batch is reported, which is what moves the progress
/// bar and reloads the list.
///
/// Stops when the server says there is nothing older, and gives up quietly on
/// an error: the mail already fetched is stored, and the next sync carries on
/// from where this stopped.
async fn fill_backwards(
    store: &Store,
    session: &mut Session,
    account_id: AccountId,
    mailbox_id: MailboxId,
    folder: &Folder,
    sorted: bool,
    progress: &mut impl FnMut(Progress),
) -> Result<usize> {
    let mut total = 0usize;

    loop {
        let Some(lowest) = store.min_uid(mailbox_id)?.checked_sub(1).filter(|l| *l > 0) else {
            // Nothing below UID 1, so the folder is complete here.
            return Ok(total);
        };

        let report = backfill_folder(
            store,
            session,
            &folder.path,
            mailbox_id,
            account_id,
            lowest + 1,
            BACKFILL_BATCH,
            sorted,
            &mut |_| {},
        )
        .await;

        let report = match report {
            Ok(report) => report,
            Err(e) => {
                log::warn!("stopped filling {}: {e:#}", folder.path);
                return Ok(total);
            }
        };

        total += report.fetched;
        if report.fetched > 0 {
            progress(Progress::Fetched { folder: folder.path.clone(), count: report.fetched });
        }

        if !report.more {
            return Ok(total);
        }
        // Each round starts below the lowest UID stored. A round that stored
        // nothing leaves that where it was — every message in it unreadable,
        // say — and the next round would fetch the same batch again, for
        // ever. What is left is for the next sync to try.
        if store.min_uid(mailbox_id)? == lowest + 1 {
            log::warn!("stopped filling {}: a batch below UID {} stored nothing", folder.path, lowest + 1);
            return Ok(total);
        }
    }
}

/// How many older messages one pass fetches before reporting and going round.
///
/// Small enough that the list visibly fills rather than jumping, large enough
/// that a hundred thousand messages is not a hundred thousand round trips.
const BACKFILL_BATCH: usize = 500;

/// Takes the server's word for the flags on messages already stored.
///
/// One `FETCH` per folder, flags only — no bodies, no headers — over the span
/// of UIDs this copy actually holds. On a folder of twenty thousand where two
/// thousand are here, that is a reply about two thousand tiny records rather
/// than a re-download.
///
/// This is what makes reading something on your phone show up here. Without
/// it, sync only ever looks above the highest UID it has, so a message keeps
/// whatever flags it had on the day it arrived — for ever.
///
/// Whole only the first time, where the server numbers its changes
/// (`CONDSTORE`, RFC 7162, which Gmail has): after that only what changed since
/// is asked for. An inbox of fifty thousand took ten seconds to compare, for
/// every message that came in. `modseq` is the number of the last change when
/// the folder was opened.
///
/// Returns how many messages changed, and the UIDs the server listed that are
/// not here; see `fill_holes`.
async fn refresh_flags(
    store: &Store,
    session: &mut Session,
    mailbox_id: MailboxId,
    folder: &str,
    modseq: Option<u64>,
) -> Result<(usize, Vec<u32>)> {
    let Some((low, high)) = store.uid_range(mailbox_id)? else { return Ok((0, Vec::new())) };
    let modseq = modseq.filter(|&now| now > 0);
    let followed = store.followed_to(mailbox_id)?;

    let mut changed = 0;
    let present: Vec<u32> = match (followed, modseq) {
        (Some(followed), Some(now)) => {
            if now > followed {
                let since = format!("(UID FLAGS) (CHANGEDSINCE {followed})");
                let seen = fetch_flags(session, low, high, &since).await?;
                changed += store.apply_server_flags(mailbox_id, folder, &seen)?;
            }
            // Deletions are not among the changes, and show in the count. Which
            // they were takes the UIDs, and nothing else about any message.
            match store.holds_what_the_server_does(mailbox_id)? {
                true => Vec::new(),
                false => session.uid_search(format!("UID {low}:{high}")).await?.into_iter().collect(),
            }
        }
        _ => {
            let seen = fetch_flags(session, low, high, "(UID FLAGS)").await?;
            changed += store.apply_server_flags(mailbox_id, folder, &seen)?;
            seen.into_iter().map(|(uid, _)| uid).collect()
        }
    };

    // The same answer read the other way round. It names every message that
    // exists in the range, so a UID this copy holds and the server did not
    // mention has been expunged somewhere else — and the question has already
    // been asked and paid for above.
    //
    // Guarded on the reply not being empty. An empty one is indistinguishable
    // from a folder somebody emptied, and this is not where that is decided:
    // `sync_folder` knows what the server said the folder holds, and handles
    // it there where the count is beside the claim.
    let present: Vec<u32> =
        present.into_iter().filter(|uid| (low..=high).contains(uid)).collect();
    let mut missing = Vec::new();
    if !present.is_empty() {
        changed += store.remove_expunged(mailbox_id, folder, low, high, &present)?;
        missing = store.missing_uids(mailbox_id, folder, &present)?;
    }
    if let Some(now) = modseq {
        store.set_followed_to(mailbox_id, now)?;
    }

    Ok((changed, missing))
}

/// The flags of the messages between two UIDs, as `query` asks for them.
async fn fetch_flags(
    session: &mut Session,
    low: u32,
    high: u32,
    query: &str,
) -> Result<Vec<(u32, Flags)>> {
    let mut seen: Vec<(u32, Flags)> = Vec::new();
    {
        let responses = session.uid_fetch(format!("{low}:{high}"), query).await?;
        futures::pin_mut!(responses);

        while let Some(response) = responses.next().await {
            let response = response?;
            // A FETCH with no UID cannot be matched to a row. Servers do send
            // these — an untagged update about a message by sequence number.
            let Some(uid) = response.uid else { continue };
            seen.push((uid, flags_of(&response)));
        }
    }
    Ok(seen)
}

/// The flags on one FETCH response, in our packed form.
fn flags_of(message: &Fetch) -> Flags {
    message.flags().fold(Flags::default(), |flags, flag| {
        let bit = match flag {
            Flag::Seen => Flags::SEEN,
            Flag::Flagged => Flags::FLAGGED,
            Flag::Answered => Flags::ANSWERED,
            Flag::Draft => Flags::DRAFT,
            Flag::Deleted => Flags::DELETED,
            // The one keyword worth reading: no IMAP flag means "forwarded",
            // so the clients that track it agree on this name instead.
            Flag::Custom(name) if name.eq_ignore_ascii_case("$forwarded") => Flags::FORWARDED,
            // \Recent is per-session, and the rest of the keywords are not
            // ours — a mail rule's tag, another client's classification.
            _ => return flags,
        };
        flags.with(bit, true)
    })
}

/// Drains a FETCH response into parsed messages.
async fn collect_batch(
    messages: impl Stream<Item = async_imap::error::Result<Fetch>>,
    account_id: AccountId,
    mailbox_id: MailboxId,
) -> Result<Vec<IncomingMessage>> {
    futures::pin_mut!(messages);

    let mut batch = Vec::with_capacity(FETCH_BATCH as usize);
    while let Some(message) = messages.next().await {
        let message = message?;

        // A FETCH response can carry flag or size updates with no body at
        // all; there is nothing to store for those.
        let Some(raw) = message.body() else { continue };

        let flags = flags_of(&message);

        if let Some(mut parsed) =
            parse::parse_message(raw, account_id, mailbox_id, message.uid, flags)
        {
            parsed.gm_msgid = message.gmail_msg_id().copied();
            batch.push(parsed);
        }
    }
    Ok(batch)
}

/// What a folder holds, by Gmail's id: the messages that carry one, and the
/// UIDs of any that, unexpectedly, do not.
#[derive(Debug, Default)]
struct GmailIds {
    known: Vec<(u32, Flags, u64)>,
    unknown: Vec<u32>,
}

/// Drains a `(UID FLAGS X-GM-MSGID)` response to a request for `range`.
///
/// Only what was asked for. A server says so when another connection changes a
/// message's flags, and Gmail does it in the middle of this answer, looking
/// just like part of it. A new message taken in that way, while a folder was
/// still being filled from below, became the highest UID held — and the next
/// sync, starting above that, never fetched the thousands in between.
async fn collect_gmail_ids(
    range: &Range,
    messages: impl Stream<Item = async_imap::error::Result<Fetch>>,
) -> Result<GmailIds> {
    futures::pin_mut!(messages);
    let mut ids = GmailIds::default();
    while let Some(message) = messages.next().await {
        let message = message?;
        let Some(uid) = message.uid else { continue };
        if !range.covers(message.message, uid) {
            continue;
        }
        match message.gmail_msg_id() {
            Some(&id) => ids.known.push((uid, flags_of(&message), id)),
            None => ids.unknown.push(uid),
        }
    }
    Ok(ids)
}

/// Whether an account is on Gmail, whose folders are labels: see
/// [`Store::copy_gmail`].
pub(crate) fn is_gmail(config: &AccountConfig) -> bool {
    let host = config.imap_host.to_ascii_lowercase();
    host == "imap.gmail.com" || host == "imap.googlemail.com"
}

/// A UID set for a `UID FETCH`, with runs written as ranges: `3:7,9,12:13`.
fn uid_set(uids: &mut [u32]) -> String {
    uids.sort_unstable();
    let mut out = String::new();
    let mut i = 0;
    while i < uids.len() {
        let start = uids[i];
        let mut end = start;
        while i + 1 < uids.len() && uids[i + 1] <= end + 1 {
            i += 1;
            end = uids[i];
        }
        if !out.is_empty() {
            out.push(',');
        }
        match start == end {
            true => out.push_str(&start.to_string()),
            false => out.push_str(&format!("{start}:{end}")),
        }
        i += 1;
    }
    out
}

/// The messages above `since`, a batch to a request.
///
/// Oldest first, unlike a first sync: the next one asks for what is above the
/// highest UID stored, so a gap left below that would never be filled.
fn later_ranges(since: u32, mut found: Vec<u32>) -> Vec<Range> {
    // `n:*` names the last message even when it is below `n`.
    found.retain(|uid| *uid > since);
    found.sort_unstable();
    found.chunks_mut(FETCH_BATCH as usize).map(|batch| Range::Uid(uid_set(batch))).collect()
}

/// A FETCH range, either by UID or by sequence number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Range {
    Uid(String),
    Sequence(String),
}

impl Range {
    /// Whether a message, by its sequence number and UID, is in this range.
    fn covers(&self, sequence: u32, uid: u32) -> bool {
        let (spec, at) = match self {
            Range::Uid(spec) => (spec, uid),
            Range::Sequence(spec) => (spec, sequence),
        };
        spec.split(',').any(|part| {
            let (from, to) = part.split_once(':').unwrap_or((part, part));
            let end = |bound: &str| if bound == "*" { Some(u32::MAX) } else { bound.parse().ok() };
            matches!((end(from), end(to)), (Some(from), Some(to)) if from <= at && at <= to)
        })
    }
}

/// Works out what to ask for.
///
/// On a first sync (`since == 0`) there are no UIDs to anchor to, so the
/// newest `limit` messages are addressed by sequence number. Afterwards
/// everything is UID-based, which is stable across sessions in a way sequence
/// numbers are not.
///
/// A whole folder is asked for newest batch first: today's mail is what
/// somebody is waiting for, and in a folder of fifty thousand the oldest would
/// keep it back for many minutes. One that is cut short is finished by
/// `fill_backwards`, which carries on below the oldest message stored. Nothing
/// does that for a capped folder, so that one still goes oldest first and the
/// next sync picks up above what it holds.
pub fn fetch_ranges(since: u32, exists: u32, limit: usize) -> Vec<Range> {
    if exists == 0 {
        return Vec::new();
    }

    if since == 0 {
        // `0` is not "fetch nothing", it is "fetch the folder". A cap is a
        // ceiling on the local copy; the absence of one means start at the
        // first message.
        let first = match limit {
            0 => 1,
            limit => exists.saturating_sub(limit as u32).saturating_add(1).max(1),
        };

        let mut ranges: Vec<Range> = (first..=exists)
            .step_by(FETCH_BATCH as usize)
            .map(|start| {
                let end = (start + FETCH_BATCH - 1).min(exists);
                Range::Sequence(format!("{start}:{end}"))
            })
            .collect();
        if limit == 0 {
            ranges.reverse();
        }
        return ranges;
    }

    // `*` is the highest UID in the folder, so this asks for everything that
    // has arrived since the last sync in one request.
    vec![Range::Uid(format!("{}:*", since + 1))]
}

#[cfg(test)]
mod tests {
    use super::{describe, unwrap_info};

    /// What a server is asked while `ask` runs, each answered with the next of
    /// `answers`: whole lines, or "no".
    async fn asked_of_a_server<T>(
        answers: Vec<String>,
        ask: impl AsyncFnOnce(&mut super::Session) -> T,
    ) -> (Vec<String>, T) {
        use futures::{AsyncBufReadExt as _, AsyncWriteExt as _};

        let listener = smol::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = smol::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut lines = futures::io::BufReader::new(socket);
            let mut asked = Vec::new();
            let mut line = String::new();
            while lines.read_line(&mut line).await.unwrap_or(0) > 0 {
                let (tag, command) = line.trim_end().split_once(' ').unwrap();
                let answer = match command.starts_with("LOGIN") {
                    true => format!("{tag} OK in\r\n"),
                    false => {
                        asked.push(command.to_owned());
                        match answers[asked.len() - 1].as_str() {
                            "no" => format!("{tag} BAD what?\r\n"),
                            lines => format!("{lines}{tag} OK done\r\n"),
                        }
                    }
                };
                lines.get_mut().write_all(answer.as_bytes()).await.unwrap();
                line.clear();
            }
            asked
        });
        let stream = super::Transport::connect("127.0.0.1", port, super::Security::Plaintext).await.unwrap();
        let mut session = async_imap::Client::new(stream).login("me", "test").await.map_err(|(e, _)| e).unwrap();
        let answer = ask(&mut session).await;
        drop(session);
        (server.await, answer)
    }

    type Tabs = super::Result<Vec<(super::InboxTab, Vec<u32>)>>;

    /// The tabs, with the UIDs that each search finds.
    fn asked_for_tabs(low: u32, high: u32, found: [&str; 4]) -> (Vec<String>, Tabs) {
        let answers = found.map(|uids| match uids {
            "no" => uids.to_owned(),
            uids => format!("* SEARCH{uids}\r\n"),
        });
        smol::block_on(asked_of_a_server(answers.to_vec(), async |session| super::ask_tabs(session, low, high).await))
    }

    #[test]
    fn a_date_is_read_as_imap_writes_it() {
        assert_eq!(super::internal_date("17-Jul-1996 02:44:25 -0700"), Some(837_596_665));
        assert_eq!(super::internal_date(" 1-Jan-1970 05:30:00 +0530"), Some(0));
        for not_one in ["", "17-Jul-1996", "17-Xyz-1996 02:44:25 -0700", "17-Jul-1996 02:44:25 Z"] {
            assert_eq!(super::internal_date(not_one), None, "{not_one}");
        }
    }

    #[test]
    fn gmail_is_asked_which_conversation_messages_are_in() {
        use super::GmailMessage;

        // One of the lines only says that another message was read meanwhile.
        let lines = "* 1 FETCH (X-GM-THRID 1278455344230334865 X-GM-MSGID 1278455344230334866 UID 3 \
                     INTERNALDATE \"26-Dec-2026 14:57:00 +0000\")\r\n\
                     * 9 FETCH (UID 12 FLAGS (\\Seen))\r\n\
                     * 2 FETCH (UID 4 X-GM-MSGID 8 X-GM-THRID 7)\r\n";
        let ask = |answer: &str| {
            let answers = vec![answer.to_owned()];
            smol::block_on(asked_of_a_server(answers, async |session| super::ask_conversations(session, "3:4").await))
        };
        let (asked, told) = ask(lines);
        assert_eq!(asked, ["UID FETCH 3:4 (UID INTERNALDATE X-GM-MSGID X-GM-THRID)"]);
        assert_eq!(told.unwrap(), [
            GmailMessage { uid: 3, message: 1278455344230334866, thread: 1278455344230334865, received: Some(1_798_297_020) },
            GmailMessage { uid: 4, message: 8, thread: 7, received: None },
        ]);
        assert!(ask("no").1.is_err());
    }

    #[test]
    fn a_server_is_asked_for_every_tab_but_the_first() {
        use super::InboxTab::*;

        let (asked, found) = asked_for_tabs(3, 9, [" 3 5", " 4", "", " 9"]);
        assert_eq!(asked[0], "UID SEARCH UID 3:9 X-GM-RAW \"category:updates\"");
        assert_eq!(asked.len(), 4);
        let mut found = found.unwrap();
        found.iter_mut().for_each(|(_, uids)| uids.sort());
        assert_eq!(
            found,
            [(Updates, vec![3, 5]), (Promotions, vec![4]), (Social, vec![]), (Forums, vec![9])]
        );
    }

    #[test]
    fn a_single_message_is_looked_for_until_it_is_found() {
        let (asked, found) = asked_for_tabs(7, 7, ["", " 7", "", ""]);
        assert_eq!(asked.len(), 2);
        assert_eq!(found.unwrap().last(), Some(&(super::InboxTab::Promotions, vec![7])));
        // One that does not know the question leaves the inbox as it was.
        let (_, found) = asked_for_tabs(7, 7, ["no", "", "", ""]);
        assert!(found.is_err());
    }

    #[test]
    fn a_uid_set_writes_runs_as_ranges() {
        assert_eq!(super::uid_set(&mut [9, 3, 4, 5, 12, 13, 7]), "3:5,7,9,12:13");
        assert_eq!(super::uid_set(&mut [1]), "1");
        assert_eq!(super::uid_set(&mut [2, 2, 3]), "2:3");
    }

    #[test]
    fn a_range_covers_what_it_names_and_nothing_else() {
        use super::Range;

        let uids = Range::Uid("3:5,9".into());
        assert!([3, 4, 5, 9].iter().all(|uid| uids.covers(1, *uid)));
        assert!([2, 6, 10].iter().all(|uid| !uids.covers(3, *uid)));
        assert!(Range::Uid("7:*".into()).covers(1, 60_608));
        assert!(!Range::Uid("7:*".into()).covers(1, 6));
        assert!(Range::Sequence("1:200".into()).covers(200, 60_608));
        assert!(!Range::Sequence("1:200".into()).covers(201, 5));
    }

    #[test]
    fn a_long_absence_is_caught_up_in_batches_oldest_first() {
        use super::{Range, later_ranges};

        let found = (1..=450).rev().collect();
        assert_eq!(
            later_ranges(100, found),
            [Range::Uid("101:300".into()), Range::Uid("301:450".into())]
        );
        // Nothing new: the server still names its last message.
        assert!(later_ranges(100, vec![90]).is_empty());
    }

    #[test]
    fn a_no_response_is_reduced_to_what_the_server_said() {
        // Exactly the string async-imap produces for a Gmail refusal.
        let raw = r#"code: None, info: Some("[AUTHENTICATIONFAILED] Invalid credentials (Failure)")"#;
        assert_eq!(
            describe(&async_imap::error::Error::No(raw.into())),
            "[AUTHENTICATIONFAILED] Invalid credentials"
        );
    }

    #[test]
    fn a_response_with_no_info_is_passed_through_rather_than_dropped() {
        // Better to show the library's own wording than to show nothing.
        let raw = "code: None, info: None";
        assert_eq!(describe(&async_imap::error::Error::No(raw.into())), raw);
        assert_eq!(unwrap_info(raw), None);
        assert_eq!(unwrap_info(""), None);
    }

    #[test]
    fn escaped_quotes_in_the_server_text_survive() {
        let raw = r#"info: Some("mailbox \"Sent\" is not selectable")"#;
        assert_eq!(
            unwrap_info(raw).as_deref(),
            Some(r#"mailbox "Sent" is not selectable"#)
        );
    }

    #[test]
    fn a_lost_connection_says_so_in_words() {
        let message = describe(&async_imap::error::Error::ConnectionLost);
        assert!(message.contains("closed the connection"), "{message}");
    }


    use super::*;

    #[test]
    fn a_check_for_new_mail_opens_one_connection_not_four() {
        // One inbox to walk: three more logins would buy nothing and cost the
        // server three sessions.
        assert_eq!(worker_count(4, 1), 1);
        assert_eq!(worker_count(4, 2), 2);
    }

    #[test]
    fn a_full_account_uses_what_it_was_given() {
        assert_eq!(worker_count(4, 12), 4);
        assert_eq!(worker_count(1, 12), 1);
    }

    #[test]
    fn the_connection_count_is_clamped_at_both_ends() {
        // `0` in the file means "off", which is a sync over one connection —
        // not a sync with no connections at all.
        assert_eq!(worker_count(0, 12), 1);
        assert_eq!(worker_count(1_000, 12), MAX_SYNC_CONNECTIONS);
    }

    #[test]
    fn an_account_with_no_folders_still_asks_for_one_worker() {
        // Nothing to do, but a zero here would mean nobody to close the queue.
        assert_eq!(worker_count(4, 0), 1);
    }

    #[test]
    fn an_empty_folder_asks_for_nothing() {
        assert!(fetch_ranges(0, 0, 100).is_empty());
        assert!(fetch_ranges(50, 0, 100).is_empty());
    }

    #[test]
    fn a_first_sync_takes_the_newest_messages_by_sequence() {
        // 1000 messages, want the newest 500: sequence 501..=1000.
        let ranges = fetch_ranges(0, 1_000, 500);
        assert_eq!(ranges.first(), Some(&Range::Sequence("501:700".into())));
        assert_eq!(ranges.last(), Some(&Range::Sequence("901:1000".into())));
        assert_eq!(ranges.len(), 3, "500 messages in batches of {FETCH_BATCH}");
    }

    #[test]
    fn a_first_sync_of_a_small_folder_takes_all_of_it() {
        let ranges = fetch_ranges(0, 30, 500);
        assert_eq!(ranges, vec![Range::Sequence("1:30".into())]);
    }

    #[test]
    fn batches_do_not_run_past_the_end_of_the_folder() {
        let ranges = fetch_ranges(0, 250, 250);
        assert_eq!(
            ranges,
            vec![Range::Sequence("1:200".into()), Range::Sequence("201:250".into())]
        );
    }

    #[test]
    fn later_syncs_ask_only_for_what_is_new() {
        assert_eq!(fetch_ranges(1_234, 5_000, 500), vec![Range::Uid("1235:*".into())]);
    }

    #[test]
    fn no_cap_means_the_whole_folder_newest_first() {
        use crate::imap::{Range, fetch_ranges};

        // `0` is not "fetch nothing". A first sync of a 450-message folder
        // with no cap reaches back to message 1, and starts with today's.
        let ranges = fetch_ranges(0, 450, 0);
        assert_eq!(ranges.first(), Some(&Range::Sequence("401:450".into())));
        assert_eq!(ranges.last(), Some(&Range::Sequence("1:200".into())));

        // And a cap still caps: the newest 100 of the same folder.
        let capped = fetch_ranges(0, 450, 100);
        assert_eq!(capped.first(), Some(&Range::Sequence("351:450".into())));
    }

    #[test]
    fn a_backfill_report_says_whether_that_was_all_of_it() {
        use crate::imap::BackfillReport;

        assert_eq!(BackfillReport::default().summary(), "No older messages");
        assert!(BackfillReport { fetched: 1_000, more: true }.summary().contains("more to come"));
        assert!(
            BackfillReport { fetched: 12, more: false }.summary().contains("that is all of it"),
            "the end of a folder is worth saying: it is the answer to \"is that everything\""
        );
    }

    #[test]
    fn reports_read_sensibly() {
        let report = |fetched| SyncReport {
            folders: 3,
            fetched,
            pushed: Default::default(),
            ingested: Vec::new(),
            reconciled: 0,
            account: "Work".into(),
            removed: Vec::new(),
            skipped: Vec::new(),
            slowed: false,
        };
        assert_eq!(report(0).summary(), "Work: up to date");
        assert_eq!(report(1).summary(), "Work: 1 new message");
        assert_eq!(report(9).summary(), "Work: 9 new messages");

        // A folder the server refused is named, so it is not mistaken for an
        // empty one.
        let one_skipped = SyncReport {
            skipped: vec![("[Gmail]/All Mail".into(), "select failed".into())],
            ..report(4)
        };
        assert_eq!(
            one_skipped.summary(),
            "Work: 4 new messages \u{00b7} skipped [Gmail]/All Mail: select failed",
        );

        let many_skipped = SyncReport {
            skipped: vec![("a".into(), "x".into()), ("b".into(), "y".into())],
            ..report(0)
        };
        assert!(many_skipped.summary().contains("skipped 2 folders"));

        // A folder that has gone from the server is named too: it disappears
        // from the sidebar along with its mail, and that should not happen
        // silently.
        let dropped = SyncReport { removed: vec!["Lists/rust".into()], ..report(0) };
        assert_eq!(
            dropped.summary(),
            "Work: up to date \u{00b7} dropped Lists/rust, gone from the server",
        );

        // What was owed to the server leads: after archiving a stack of mail,
        // whether that stuck is a more pressing question than how much new
        // mail turned up.
        let with_push = SyncReport {
            pushed: crate::outbox::PushReport { done: 3, failed: 0 },
            ..report(2)
        };
        assert_eq!(
            with_push.summary(),
            "Sent 3 pending changes \u{00b7} Work: 2 new messages",
        );

        // What the server corrected while we were looking, said only when
        // there was something to correct.
        let reconciled = SyncReport { reconciled: 41, ..report(0) };
        assert_eq!(reconciled.summary(), "Work: up to date \u{00b7} 41 messages updated");
        assert_eq!(report(0).summary(), "Work: up to date", "and nothing when there was not");
    }
}
