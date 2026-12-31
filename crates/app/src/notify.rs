//! Telling you about mail you were not watching arrive.
//!
//! Worth having only because the watcher exists. Before IDLE, every message
//! this could announce arrived during a sync you asked for and were already
//! looking at — a banner about the thing on your screen. Now mail lands while
//! the app is in the background, which is the moment a notification is the
//! only way you would know.
//!
//! Inbox only, and capped, both decided upstream in the sync: the folders mail
//! is *filed* into are not the folder it arrives in, and a first sync of two
//! thousand messages must not become two thousand banners.

use std::path::PathBuf;

use peakmail_core::MessageId;
use peakmail_net::Arrival;

/// What one banner says.
///
/// Split out from the delivery so the wording can be tested, which is where
/// the judgement is — the API call underneath has no decisions in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    pub title: String,
    pub body: String,
    pub opens: Opens,
    /// The address it is from, when it is from one: whose logo goes with it.
    pub sender: Option<String>,
}

/// What pressing a notification leads to, besides PeakMail itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opens {
    Mailbox,
    Message(Notified),
    /// The Updates page of Settings.
    Updates,
}

/// Which message a notification is about. It can be pressed days later, when
/// the row may be another message's: see [`peakmail_store::Store::notified`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notified {
    pub id: MessageId,
    pub date: i64,
    pub rfc_message_id: String,
}

/// Turns what arrived into what to show.
///
/// One banner per message up to a handful, and a single counted one past
/// that: five notifications is a glance, twenty is a wall, and the number is
/// the news by then anyway.
pub fn banners(arrived: &[Arrival], total: usize) -> Vec<Banner> {
    const INDIVIDUALLY: usize = 3;

    if arrived.is_empty() {
        return Vec::new();
    }

    // More arrived than were described, or more than is worth describing.
    if total > INDIVIDUALLY {
        return vec![Banner {
            title: crate::i18n::trf("{total} new messages", &[("total", &total)]),
            body: summarize_senders(arrived),
            opens: Opens::Mailbox,
            sender: None,
        }];
    }

    arrived
        .iter()
        .map(|arrival| Banner {
            title: arrival.from.clone(),
            body: match arrival.subject.trim().is_empty() {
                true => crate::i18n::tr("(no subject)").to_string(),
                false => arrival.subject.clone(),
            },
            opens: Opens::Message(Notified {
                id: arrival.message,
                date: arrival.date,
                rfc_message_id: arrival.rfc_message_id.clone(),
            }),
            sender: Some(arrival.from_addr.clone()),
        })
        .collect()
}

/// "Ana Ruiz, Bo Chen and 3 others" — who it was, in one line.
fn summarize_senders(arrived: &[Arrival]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for arrival in arrived {
        let name = arrival.from.trim();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }

    match names.len() {
        0 => String::new(),
        1 => names[0].to_string(),
        2 => crate::i18n::trf("{one} and {two}", &[("one", &names[0]), ("two", &names[1])]),
        n => crate::i18n::trf(
            "{one}, {two} and {n} others",
            &[("one", &names[0]), ("two", &names[1]), ("n", &(n - 2))],
        ),
    }
}

/// Posts the banners.
///
/// Silent about its own failures on purpose. A notification that could not be
/// delivered — permission withheld, an unbundled build, a system that has
/// notifications off — is not something to interrupt someone about a second
/// time, and the mail is in the list either way.
///
/// `logo` finds the file of a sender's logo, from their address. Only Windows
/// shows one so far.
#[cfg(target_os = "macos")]
pub fn post(banners: &[Banner], _logo: impl Fn(&str) -> Option<PathBuf>) {
    use objc2_foundation::NSString;
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest,
        UNUserNotificationCenter,
    };

    if banners.is_empty() {
        return;
    }

    // Raises rather than returns an error in a process with no bundle
    // identifier, and an Objective-C exception here is an abort. The app is
    // bundled — see `scripts/bundle.sh` — but it is still run straight out of
    // `target/` during development, and that must not crash it.
    if !bundled() {
        log::debug!("not a bundled app; skipping {} notification(s)", banners.len());
        return;
    }

    let center = UNUserNotificationCenter::currentNotificationCenter();

    // Asked every time rather than once: the answer is the system's to keep,
    // this only has to not post before it has been given. A refusal makes the
    // posts below no-ops, which is the behaviour wanted.
    center.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
        &block2::RcBlock::new(
            |_granted: objc2::runtime::Bool, _error: *mut objc2_foundation::NSError| {},
        ),
    );

    for banner in banners {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&banner.title));
        content.setBody(&NSString::from_str(&banner.body));

        // A fresh identifier each time: a repeated one replaces the banner
        // already on screen, which would mean two messages arriving showed one.
        let id = NSString::from_str(&format!(
            "mail-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));

        // No trigger: deliver now.
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
        center.addNotificationRequest_withCompletionHandler(&request, None);
    }
}

/// Whether this process has a bundle identifier, which is what the
/// notification centre insists on.
#[cfg(target_os = "macos")]
fn bundled() -> bool {
    use objc2_foundation::NSBundle;
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

/// Posts the banners through the desktop's notification service, which GNOME,
/// KDE and the rest all answer to. Silent about failing, as on the Mac.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn post(banners: &[Banner], _logo: impl Fn(&str) -> Option<PathBuf>) {
    if banners.is_empty() {
        return;
    }
    let banners = banners.to_vec();
    // Off the frame thread: a session bus slow to answer is not worth a frame,
    // and nothing waits on the answer.
    std::thread::spawn(move || {
        if let Err(e) = smol::block_on(post_over_dbus(&banners)) {
            log::debug!("could not post {} notification(s): {e}", banners.len());
        }
    });
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
async fn post_over_dbus(banners: &[Banner]) -> zbus::Result<()> {
    use std::collections::HashMap;
    use zbus::zvariant::Value;

    let bus = zbus::Connection::session().await?;
    for banner in banners {
        // Which app it is from, so the desktop can show the right name and
        // icon and group them; and what kind of thing it is.
        let hints: HashMap<&str, Value> = HashMap::from([
            ("desktop-entry", Value::from(crate::frame::APP_ID)),
            ("category", Value::from("email.arrived")),
        ]);
        bus.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "PeakMail",
                // Nothing to replace: each message is a banner of its own.
                0u32,
                crate::frame::APP_ID,
                banner.title.as_str(),
                escape_markup(&banner.body),
                Vec::<&str>::new(),
                hints,
                // However long the desktop keeps them.
                -1i32,
            ),
        )
        .await?;
    }
    Ok(())
}

/// The body of a notification is read as markup by GNOME and others, so a
/// subject with `<` or `&` in it would arrive mangled, or not at all.
#[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Posts the banners as Windows' own notifications, which stay in the
/// notification centre until they are seen to.
///
/// Also while PeakMail is in front. They were held back then, as the Mac does,
/// and that was taken for notifications that did not work.
#[cfg(windows)]
pub fn post(banners: &[Banner], logo: impl Fn(&str) -> Option<PathBuf>) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static POSTED: AtomicU32 = AtomicU32::new(0);

    if banners.is_empty() {
        return;
    }
    let banners: Vec<(Banner, Option<PathBuf>)> =
        banners.iter().map(|b| (b.clone(), b.sender.as_deref().and_then(&logo))).collect();
    crate::ui::spawn_local(async move {
        for (banner, logo) in banners {
            // One with the name of another takes its place, so each has its
            // own: this run, and how many it has shown.
            let nth = POSTED.fetch_add(1, Ordering::Relaxed);
            let id = pressed_id(&banner.opens, std::process::id(), nth);
            let shown = nsh_core::element::show_notification(notification(id, banner, logo));
            if !shown.await {
                log::debug!("Windows did not show a notification");
            }
        }
    })
    .detach();
}

/// One banner as Windows is given it.
///
/// Pressing a button brings PeakMail to the front, whatever the button says.
/// So the one there is leads somewhere: "Mark as read" would put a window in
/// front of somebody who asked not to be bothered.
#[cfg(windows)]
fn notification(
    id: String,
    banner: Banner,
    logo: Option<PathBuf>,
) -> nsh_core::notifications::Notification {
    let mut shown = nsh_core::notifications::Notification::new(id, banner.title, banner.body);
    if let Some(logo) = logo {
        shown = shown.icon(logo.to_string_lossy().into_owned());
    }
    match banner.opens {
        Opens::Message(_) => shown.action(REPLY, crate::i18n::tr("Reply")),
        Opens::Mailbox | Opens::Updates => shown,
    }
}

/// What the button that answers a message is called when it is pressed.
#[cfg(windows)]
const REPLY: &str = "reply";

/// Whether what was pressed is the button that answers the message.
#[cfg(windows)]
pub fn is_reply(press: &nsh_core::notifications::NotificationPress) -> bool {
    press.action.as_deref() == Some(REPLY)
}

/// What a notification is called, which comes back when it is pressed. So it
/// says what to open.
#[cfg(windows)]
fn pressed_id(opens: &Opens, run: u32, nth: u32) -> String {
    match opens {
        Opens::Mailbox => format!("mail-0-{run}-{nth}"),
        Opens::Message(Notified { id, date, rfc_message_id }) => {
            format!("mail-{}-{run}-{nth} {date} {rfc_message_id}", id.0)
        }
        Opens::Updates => format!("update-{run}-{nth}"),
    }
}

/// What a pressed notification is to open.
#[cfg(windows)]
pub fn pressed(id: &str) -> Opens {
    if id.starts_with("update-") {
        return Opens::Updates;
    }
    // One left by a version before 0.4.0 has only the row, which is no longer
    // taken at its word.
    let message = || {
        let mut parts = id.strip_prefix("mail-")?.splitn(3, ' ');
        let row = parts.next()?.split('-').next()?.parse().ok().filter(|row| *row > 0)?;
        let date = parts.next()?.parse().ok()?;
        Some(Notified { id: MessageId(row), date, rfc_message_id: parts.next()?.into() })
    };
    message().map_or(Opens::Mailbox, Opens::Message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrival(from: &str, subject: &str) -> Arrival {
        Arrival {
            account: "Work".into(),
            from: from.into(),
            from_addr: "ana@example.com".into(),
            subject: subject.into(),
            message: MessageId(7),
            date: -5,
            rfc_message_id: "<a b-1@example.com>".into(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_pressed_notification_says_what_it_was_about() {
        let one = banners(&[arrival("Ana", "One")], 1);
        assert!(matches!(&one[0].opens, Opens::Message(about) if about.id == MessageId(7)));
        assert_eq!(pressed(&pressed_id(&one[0].opens, 4321, 0)), one[0].opens);
        let many = banners(&[arrival("Ana", "One")], 40);
        assert_eq!(pressed(&pressed_id(&many[0].opens, 4321, 1)), Opens::Mailbox);
        assert_eq!(pressed(&pressed_id(&Opens::Updates, 4321, 2)), Opens::Updates);
        assert_eq!(pressed("something else"), Opens::Mailbox);
        assert_eq!(pressed("mail-x-1-2"), Opens::Mailbox);
        assert_eq!(pressed("mail-7-1-2"), Opens::Mailbox, "from before it said which message");
    }

    #[cfg(windows)]
    #[test]
    fn only_a_message_can_be_answered_from_its_notification() {
        let shown = |banner: &Banner| notification("mail-1".into(), banner.clone(), None);
        let one = banners(&[arrival("Ana", "One")], 1);
        let buttons: Vec<_> = shown(&one[0]).actions.into_iter().map(|a| a.id).collect();
        assert_eq!(buttons, [REPLY]);
        assert!(shown(&banners(&[arrival("Ana", "One")], 40)[0]).actions.is_empty());

        let press = |action: Option<&str>| {
            nsh_core::notifications::NotificationPress::new("mail-1", action.map(str::to_owned))
        };
        assert!(is_reply(&press(Some(REPLY))));
        assert!(!is_reply(&press(None)), "the notification itself opens the message");
    }

    #[cfg(windows)]
    #[test]
    fn a_sender_with_a_logo_is_shown_with_it() {
        let one = banners(&[arrival("Ana", "One")], 1);
        assert_eq!(one[0].sender.as_deref(), Some("ana@example.com"));
        let logo = PathBuf::from(r"C:\logos\_example.com.png");
        let shown = notification("mail-1".into(), one[0].clone(), Some(logo));
        assert_eq!(&*shown.icon.expect("a logo").uri, r"C:\logos\_example.com.png");
        assert!(notification("mail-1".into(), one[0].clone(), None).icon.is_none());
    }

    #[test]
    fn one_message_is_named_by_who_sent_it() {
        let banners = banners(&[arrival("Ana Ruiz", "The proposal")], 1);
        assert_eq!(banners.len(), 1);
        assert_eq!(banners[0].title, "Ana Ruiz");
        assert_eq!(banners[0].body, "The proposal");
    }

    #[test]
    fn a_message_with_no_subject_says_so_rather_than_nothing() {
        // An empty body draws a banner with a blank second line, which reads
        // as a rendering fault rather than as a message without a subject.
        let banners = banners(&[arrival("Ana", "   ")], 1);
        assert_eq!(banners[0].body, "(no subject)");
    }

    #[test]
    fn a_handful_becomes_one_banner_with_the_count() {
        // Five banners is a wall. Past a few, the number is the news.
        let arrived = [
            arrival("Ana Ruiz", "One"),
            arrival("Bo Chen", "Two"),
            arrival("Cass", "Three"),
            arrival("Dara", "Four"),
        ];
        let banners = banners(&arrived, 4);

        assert_eq!(banners.len(), 1);
        assert_eq!(banners[0].title, "4 new messages");
        assert_eq!(banners[0].body, "Ana Ruiz, Bo Chen and 2 others");
    }

    #[test]
    fn the_count_is_of_everything_that_arrived_not_of_what_was_described() {
        // The sync only carries the first few; the banner still has to say how
        // many there really were.
        let banners = banners(&[arrival("Ana", "One"), arrival("Bo", "Two")], 2_000);
        assert_eq!(banners[0].title, "2000 new messages");
    }

    #[test]
    fn one_sender_who_sent_several_is_named_once() {
        let arrived = [
            arrival("Ana", "One"),
            arrival("Ana", "Two"),
            arrival("Ana", "Three"),
            arrival("Ana", "Four"),
        ];
        assert_eq!(banners(&arrived, 4)[0].body, "Ana");
    }

    #[test]
    fn nothing_arriving_says_nothing() {
        assert!(banners(&[], 0).is_empty());
    }

    #[test]
    fn a_subject_with_markup_in_it_arrives_as_written() {
        assert_eq!(escape_markup("Q&A: <b>not bold</b>"), "Q&amp;A: &lt;b&gt;not bold&lt;/b&gt;");
    }

    /// Posts a real one. Only with `PEAKMAIL_TEST_NOTIFY=1`, and a desktop to
    /// show it, since it lands on somebody's screen.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn a_banner_reaches_the_desktop() {
        if std::env::var_os("PEAKMAIL_TEST_NOTIFY").is_none() {
            return;
        }
        let banner = Banner {
            title: "Ana Ruiz".into(),
            body: "Q&A <tomorrow>".into(),
            opens: Opens::Mailbox,
            sender: None,
        };
        smol::block_on(post_over_dbus(&[banner])).expect("the notification service answered");
    }
}
