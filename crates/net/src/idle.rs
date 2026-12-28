//! Waiting for the server to say something, instead of asking it.
//!
//! Sync answers "what has changed since I last looked", and it only runs when
//! something asks it to. That makes new mail a thing you go and fetch, which
//! is not what a mail client is for. `IDLE` (RFC 2177) turns it round: the
//! connection stays open and the server speaks first.
//!
//! Three things make this more than a loop around one command:
//!
//! * **It is a second connection.** The sync session cannot be used — a
//!   session in `IDLE` accepts no other command until it is stopped — so each
//!   watched account holds one connection of its own.
//! * **It has to be re-issued.** Servers are entitled to log out a client that
//!   has idled too long, and RFC 2177 puts the safe interval at 29 minutes.
//! * **It will die.** Laptops sleep, networks change, servers restart. A
//!   watcher that gives up the first time the socket drops is a watcher that
//!   works until you close the lid.
//!
//! Gmail is late to speak, and there its API is asked as well; see
//! [`crate::gmail`].
//!
//! So this is a loop that reconnects, backs off when it cannot, and says what
//! it is doing rather than failing silently.

use std::{collections::HashSet, pin::pin, time::Duration};

use anyhow::Result;
use futures::future::{Either, select};
use peakmail_store::Store;

use crate::config::AccountConfig;
use crate::gmail::{Bell, Touched};
use crate::imap::{Arrival, Follower, News, Session, connect_idle_session};
use crate::stream::within;

/// How long to wait before re-issuing `IDLE`.
///
/// RFC 2177 allows 29 minutes. A connection that a router has forgotten is as
/// silent as one with nothing to say, though, and this is when the difference
/// is found out: at 25 minutes, mail could be that late.
///
/// It is also when the other folders are asked about, all in one question,
/// which `IDLE` on the inbox says nothing of: what a filter files straight into
/// a folder, or what was deleted elsewhere out of one.
const IDLE_INTERVAL: Duration = Duration::from_secs(2 * 60);

/// How long the inbox has to be quiet after something came or went before the
/// other folders are asked about. What was archived on the phone is in another
/// folder now, but whatever comes next to the inbox is waited for more.
const SETTLED: Duration = Duration::from_secs(20);

/// How long a server has to answer the end of a wait.
const DONE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a watcher's socket may hear nothing before it is called dead.
///
/// Longer than [`IDLE_INTERVAL`], and it has to be: `IDLE` produces no bytes
/// at all until either something arrives or the wait is up, so the transport's
/// ordinary two-minute patience would tear down every watcher on the machine
/// again and again.
const IDLE_SILENCE: Duration = Duration::from_secs(5 * 60);

/// How often to look when the server has no `IDLE` to offer.
///
/// Frequent enough to be worth having, rare enough that it is not a sync every
/// time you glance at the window.
const POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The first pause after a failure, and the longest one.
///
/// It starts short because the common failure is a laptop that has just woken
/// and has no network for another second. It stops growing at five minutes
/// because past that the watcher has stopped being a watcher.
const BACKOFF_FIRST: Duration = Duration::from_secs(5);
const BACKOFF_LIMIT: Duration = Duration::from_secs(5 * 60);

/// How long to leave an account alone after its server refused the login.
///
/// Not the backoff, and much longer than it. A dropped connection is retried
/// because the next attempt will probably work; a refused password will be
/// refused again, and every attempt is a failed login on the server's books.
/// Shared mail hosts ban an address after about ten of those in an hour —
/// every port, every account on the host — so a watcher retrying every five
/// minutes was a watcher that got the whole machine locked out. Once an hour
/// is below any threshold worth having, and still notices a password fixed on
/// the server's side.
pub const REFUSED_PAUSE: Duration = Duration::from_secs(60 * 60);

/// What a watcher has to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// Connected, and now waiting on the server.
    Watching,
    /// Mail came to the inbox and is here now. Said before anything else about
    /// the folder is asked; `Caught` follows.
    Arrived { mail: Vec<Arrival>, count: usize },
    /// The watcher has brought here what changed.
    Caught(News),
    /// Something changed in an inbox that was never synced, which is not the
    /// watcher's to do.
    Changed,
    /// Folders were made, renamed or deleted elsewhere.
    FoldersChanged,
    /// This server offers no `IDLE`, so the watcher is on a timer instead.
    Polling,
    /// The connection failed and the watcher is waiting before trying again.
    Retrying { after: Duration, reason: String },
    /// The server refused the login. The watcher waits [`REFUSED_PAUSE`]
    /// before trying again rather than backing off, because trying again
    /// sooner only adds to the failures a server counts towards a ban.
    Refused { after: Duration, reason: String },
}

/// The next pause after a failure: double the last, to a limit.
pub fn backoff(previous: Option<Duration>) -> Duration {
    match previous {
        None => BACKOFF_FIRST,
        Some(last) => (last * 2).min(BACKOFF_LIMIT),
    }
}

/// Watches one account's inbox until the task is dropped.
///
/// The inbox only. `IDLE` watches the selected folder, so watching everything
/// would mean a connection per folder — and the folder whose mail is worth
/// interrupting someone for is the one they are waiting on.
///
/// Never returns. Every failure becomes a pause and another attempt, because
/// the alternative is a watcher that quietly stops watching.
///
/// `showing` says whether a window of the app can be seen, and with that
/// whether anybody is waiting.
pub async fn watch(
    config: AccountConfig,
    store: Store,
    on_event: impl FnMut(WatchEvent),
    showing: impl Fn() -> bool,
    sleep: impl Fn(Duration) -> futures::future::BoxFuture<'static, ()>,
) {
    let bell = Bell::of(&config);
    watch_with(config, store, bell, on_event, showing, sleep).await;
}

/// The same with a bell of the caller's, for the tests.
#[doc(hidden)]
pub async fn watch_with(
    config: AccountConfig,
    store: Store,
    mut bell: Option<Bell>,
    mut on_event: impl FnMut(WatchEvent),
    showing: impl Fn() -> bool,
    sleep: impl Fn(Duration) -> futures::future::BoxFuture<'static, ()>,
) {
    let mut waited: Option<Duration> = None;
    // Whatever happened while nobody was listening was said to nobody.
    let mut missed = false;
    let mut follower = Follower::new(store, config.clone());

    loop {
        let began = std::time::Instant::now();
        match watch_once(&config, &mut follower, &mut bell, missed, &mut on_event, &showing, &sleep).await {
            // A clean return means the loop inside stopped for a reason it
            // has already reported; go straight back to connecting.
            Ok(()) => waited = None,
            Err(e) => {
                // One that lasted is not the last failure again.
                if began.elapsed() > BACKOFF_LIMIT {
                    waited = None;
                }
                missed = true;
                let event = after_failure(&e, &mut waited);
                let after = match &event {
                    WatchEvent::Retrying { after, .. } | WatchEvent::Refused { after, .. } => *after,
                    _ => BACKOFF_LIMIT,
                };
                on_event(event);
                sleep(after).await;
            }
        }
    }
}

/// What a failed connection means for when to try again.
///
/// A refused login waits [`REFUSED_PAUSE`] and resets the backoff, so the
/// attempt after a fixed password starts from short pauses again. Anything
/// else backs off as usual.
fn after_failure(error: &anyhow::Error, waited: &mut Option<Duration>) -> WatchEvent {
    let reason = format!("{error:#}");
    if crate::imap::is_login_refused(error) {
        *waited = None;
        return WatchEvent::Refused { after: REFUSED_PAUSE, reason };
    }
    let after = backoff(*waited);
    *waited = Some(after);
    WatchEvent::Retrying { after, reason }
}

/// One connection's worth of watching: connect, select, and idle until
/// something goes wrong.
async fn watch_once(
    config: &AccountConfig,
    follower: &mut Follower,
    bell: &mut Option<Bell>,
    missed: bool,
    on_event: &mut impl FnMut(WatchEvent),
    showing: &impl Fn() -> bool,
    sleep: &impl Fn(Duration) -> futures::future::BoxFuture<'static, ()>,
) -> Result<()> {
    let credentials = config.credentials().await?;
    let connecting = connect_idle_session(config, &credentials, IDLE_SILENCE);
    let mut session = match bell {
        Some(bell) => futures::join!(connecting, bell.begin()).0?,
        None => connecting.await?,
    };

    // A server that will not say is a server to treat as the lesser of the
    // two: polling works everywhere, and `IDLE` against a server that does
    // not have it fails every few minutes for ever.
    let (idles, lists) = match session.capabilities().await {
        Ok(caps) => (caps.has_str("IDLE"), caps.has_str("LIST-STATUS")),
        Err(_) => (false, false),
    };

    // What the server says while it is being asked to go on, or to stop, is no
    // answer to either, and the IMAP client puts it aside here.
    let beside = session.unsolicited_responses.clone();
    // What came while nobody was listening, at the start as well: the sync the
    // app starts with may have a whole mailbox to go through first.
    catch_up(follower, &mut session, missed, on_event).await?;

    if !idles {
        on_event(WatchEvent::Polling);
        loop {
            sleep(POLL_INTERVAL).await;
            // A poll cannot tell whether anything changed, and looks.
            while beside.try_recv().is_ok() {}
            catch_up(follower, &mut session, true, on_event).await?;
        }
    }

    // Whether the other folders are to be asked about once the inbox is quiet.
    let mut around = missed && lists;
    // Whether the server spoke of what its API did not. Looked into later: it
    // is all but always what was told of, and brought here, half a minute ago.
    let mut doubted = false;

    loop {
        let mut handle = session.idle();
        handle.init().await?;
        on_event(WatchEvent::Watching);

        // Said between two waits, and so not to be waited for.
        let mut changed = says_of_mail(std::iter::from_fn(|| beside.try_recv().ok()));
        let mut touched = None;
        if !changed {
            let limit = if around || doubted { SETTLED } else { IDLE_INTERVAL };
            // By a clock of its own: the client's starts over whenever the
            // server says that it is still there.
            let (wait, _interrupt) = handle.wait_with_timeout(IDLE_SILENCE);
            let rung = async {
                match bell {
                    Some(bell) => bell.rings(showing, sleep).await,
                    None => std::future::pending().await,
                }
            };
            changed = match select(pin!(wait), select(sleep(limit), pin!(rung))).await {
                // The re-issue RFC 2177 asks for.
                Either::Right((Either::Left(_), _)) => false,
                Either::Right((Either::Right((what, _)), _)) => {
                    touched = Some(what);
                    false
                }
                Either::Left((outcome, _)) => match outcome? {
                    async_imap::extensions::idle::IdleResponse::NewData(_) => true,
                    async_imap::extensions::idle::IdleResponse::Timeout => false,
                    // Nothing interrupts this handle — the stop source lives
                    // as long as the wait does — so this is a connection that
                    // has gone away.
                    async_imap::extensions::idle::IdleResponse::ManualInterrupt => {
                        anyhow::bail!("the idle connection closed")
                    }
                },
            };
        }
        session = within(DONE_TIMEOUT, config.imap_host.trim(), async { Ok(handle.done().await?) }).await?;

        if changed && let Some(bell) = bell {
            touched = bell.ask().await;
            if touched.is_none() && bell.answers() {
                while beside.try_recv().is_ok() {}
                doubted = true;
                continue;
            }
        }

        if let Some(Touched { inbox, starred, tabs }) = touched {
            while beside.try_recv().is_ok() {}
            if inbox || !lists {
                catch_up(follower, &mut session, true, on_event).await?;
            }
            if tabs && let Some(news) = follower.sort_again(&mut session).await? {
                on_event(WatchEvent::Caught(news));
            }
            around = false;
            if lists {
                look_around(follower, &mut session, &starred, on_event).await?;
            }
        } else if changed {
            // All that was said so far is in the answer to come.
            while beside.try_recv().is_ok() {}
            catch_up(follower, &mut session, true, on_event).await?;
            around = lists;
        } else {
            if std::mem::take(&mut doubted) {
                while beside.try_recv().is_ok() {}
                catch_up(follower, &mut session, false, on_event).await?;
            }
            around = false;
            if lists {
                look_around(follower, &mut session, &HashSet::new(), on_event).await?;
            }
        }
    }
}

/// Asks after every other folder, and looks into those that changed and those
/// with one of the `starred` messages in them. The inbox is selected after.
async fn look_around(
    follower: &mut Follower,
    session: &mut Session,
    starred: &HashSet<u64>,
    on_event: &mut impl FnMut(WatchEvent),
) -> Result<()> {
    let found = follower.look_around(session, starred).await?;
    // Nothing new as well: it says that the server no longer keeps its answers
    // back.
    on_event(WatchEvent::Caught(found.news));
    if found.folders_changed {
        on_event(WatchEvent::FoldersChanged);
    }
    if found.moved {
        let beside = session.unsolicited_responses.clone();
        while beside.try_recv().is_ok() {}
        catch_up(follower, session, false, on_event).await?;
    }
    Ok(())
}

/// Selects the inbox and brings what is new in it. `changed`: the server spoke
/// of something, so that a sync is asked for where this cannot do it.
async fn catch_up(
    follower: &Follower,
    session: &mut Session,
    changed: bool,
    on_event: &mut impl FnMut(WatchEvent),
) -> Result<()> {
    let news = follower
        .catch_up(session, &mut |mail, count| on_event(WatchEvent::Arrived { mail, count }))
        .await?;
    match news {
        Some(news) => on_event(WatchEvent::Caught(news)),
        None => {
            session.select("INBOX").await?;
            if changed {
                on_event(WatchEvent::Changed);
            }
        }
    }
    Ok(())
}

/// Whether anything put aside is about the messages in the folder. Goes through
/// all of it.
fn says_of_mail(beside: impl Iterator<Item = async_imap::types::UnsolicitedResponse>) -> bool {
    use async_imap::types::UnsolicitedResponse as Said;

    let mut mail = false;
    for said in beside {
        mail |= match said {
            Said::Exists(_) | Said::Expunge(_) => true,
            Said::Other(data) => matches!(
                data.parsed(),
                async_imap::imap_proto::Response::Fetch(..)
                    | async_imap::imap_proto::Response::Expunge(_)
            ),
            _ => false,
        };
    }
    mail
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mail_spoken_of_between_two_waits_is_not_missed() {
        use async_imap::types::UnsolicitedResponse as Said;

        assert!(!says_of_mail(std::iter::empty()));
        assert!(!says_of_mail([Said::Recent(0)].into_iter()));
        assert!(says_of_mail([Said::Expunge(3), Said::Recent(0)].into_iter()), "one deleted elsewhere");
        assert!(says_of_mail([Said::Recent(1), Said::Exists(4)].into_iter()), "one that arrived");
    }

    #[test]
    fn the_first_pause_is_short_because_the_usual_failure_is_brief() {
        // A laptop that has just woken has no network for a second, not for
        // five minutes.
        assert_eq!(backoff(None), BACKOFF_FIRST);
    }

    #[test]
    fn each_failure_waits_twice_as_long_up_to_a_limit() {
        let mut waited = backoff(None);
        for _ in 0..20 {
            let next = backoff(Some(waited));
            assert!(next >= waited);
            waited = next;
        }
        assert_eq!(waited, BACKOFF_LIMIT, "and stops there rather than growing for ever");
    }

    #[test]
    fn a_refused_login_waits_an_hour_instead_of_backing_off() {
        // The failure that gets a whole machine banned from a shared host:
        // a password the server will keep refusing, retried every five
        // minutes for ever.
        let refused = anyhow::Error::new(crate::imap::LoginRefused {
            message: "wes@example.com: [AUTHENTICATIONFAILED] Authentication failed.".into(),
        })
        .context("connecting the watcher");
        let mut waited = Some(Duration::from_secs(40));
        match after_failure(&refused, &mut waited) {
            WatchEvent::Refused { after, reason } => {
                assert_eq!(after, REFUSED_PAUSE);
                assert!(reason.contains("AUTHENTICATIONFAILED"), "the server's own words survive: {reason}");
            }
            other => panic!("a refused login is not a network blip: {other:?}"),
        }
        assert_eq!(waited, None, "the backoff starts over once the password is fixed");
        assert!(REFUSED_PAUSE >= Duration::from_secs(30 * 60), "rare enough to stay under a ban threshold");
    }

    #[test]
    fn a_dropped_connection_still_backs_off_as_before() {
        let dropped = anyhow::anyhow!("connection timed out");
        let mut waited = None;
        assert_eq!(
            after_failure(&dropped, &mut waited),
            WatchEvent::Retrying { after: BACKOFF_FIRST, reason: "connection timed out".into() }
        );
        assert!(matches!(after_failure(&dropped, &mut waited), WatchEvent::Retrying { after, .. } if after == BACKOFF_FIRST * 2));
    }

    #[test]
    fn the_idle_interval_stays_under_what_the_rfc_allows() {
        // Past 29 minutes a server is entitled to hang up, and there is
        // nothing to be gained from the last minute of it.
        assert!(IDLE_INTERVAL < Duration::from_secs(29 * 60));
        // The transport gives up on a socket that has gone quiet, and IDLE is
        // a command that is quiet on purpose. If this ever inverts, every
        // watcher is torn down and rebuilt on a timer instead of idling.
        assert!(
            IDLE_SILENCE > IDLE_INTERVAL,
            "a watcher would time out mid-IDLE: {IDLE_SILENCE:?} <= {IDLE_INTERVAL:?}",
        );
    }
}
