//! Being the app that opens email links.
//!
//! macOS keeps one handler per URL scheme, and whichever app holds `mailto:`
//! is the one a click on an address in a browser, a PDF or a calendar invite
//! opens. PeakMail declares the scheme in its Info.plist, which makes it a
//! candidate; this is what makes it the choice, and what answers the link when
//! it is.
//!
//! The switch is made through `NSWorkspace` rather than by writing
//! LaunchServices' preferences: the system owns that decision, and on recent
//! versions of macOS it may ask the person to confirm it. What comes back is
//! therefore checked rather than trusted — the answer to "did it work" is
//! whoever holds the scheme afterwards.

use crate::i18n::{tr, trf};
use crate::ui::prelude::*;
use crate::ui::{AnyElement, Context, FontWeight, SharedString, div, px};
use peakmail_core::mailto::Mailto;

use crate::{theme::Theme, workspace::Workspace};

#[cfg(windows)]
#[path = "default_mail_windows.rs"]
mod windows;

#[cfg(windows)]
pub use windows::{claim, current, register, repair, unregister};

/// Who opens `mailto:` links.
// Windows never answers with the last two.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handler {
    /// Not asked yet. The question is put once the window is up, so a
    /// LaunchServices lookup is never part of what start-up waits on.
    Unknown,
    /// PeakMail does.
    PeakMail,
    /// Another app, by the name it shows in Finder, when there is one.
    Other(Option<String>),
    /// The question has no answer from here: this process is not running as
    /// PeakMail.app — `cargo run`, say — so there is no app for macOS to point
    /// the scheme at. On Linux, the same for a PeakMail with no desktop entry.
    Unbundled,
    /// Chosen in the system's own settings, and not something an app can
    /// change: inside a Flatpak.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    System,
}

impl Handler {
    /// Whether making PeakMail the default is something that can be offered.
    pub fn can_claim(&self) -> bool {
        matches!(self, Handler::Other(_))
    }
}

/// Asks LaunchServices who holds `mailto:` now.
#[cfg(target_os = "macos")]
pub fn current() -> Handler {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSString, NSURL};

    let Some(ours) = NSBundle::mainBundle().bundleIdentifier() else {
        return Handler::Unbundled;
    };
    // Any address will do: the handler is chosen by the scheme.
    let Some(probe) = NSURL::URLWithString(&NSString::from_str("mailto:someone@example.com")) else {
        return Handler::Other(None);
    };
    let Some(app) = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&probe) else {
        return Handler::Other(None);
    };

    // By bundle identifier rather than by path, so a copy built into
    // `target/` and the one in Applications count as the same app.
    let theirs = NSBundle::bundleWithURL(&app).and_then(|bundle| bundle.bundleIdentifier());
    if theirs.is_some_and(|theirs| theirs.to_string() == ours.to_string()) {
        return Handler::PeakMail;
    }
    let name = app.path().and_then(|path| {
        std::path::Path::new(&path.to_string()).file_stem().map(|stem| stem.to_string_lossy().into_owned())
    });
    Handler::Other(name)
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn current() -> Handler {
    linux::current()
}

/// Asks macOS to make this app the handler for `mailto:`.
///
/// The answer arrives on whatever queue LaunchServices finishes on, so it is
/// sent back over a channel rather than acted on where it lands. An error is
/// either a refusal or the person saying no to the system's prompt; either
/// way the caller re-reads [`current`] for what actually happened.
#[cfg(target_os = "macos")]
pub fn claim() -> smol::channel::Receiver<Result<(), String>> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSError, NSString};

    let (done, answer) = smol::channel::bounded(1);
    let handler = block2::RcBlock::new(move |error: *mut NSError| {
        // SAFETY: LaunchServices passes either nil or a valid NSError, alive
        // for the duration of this call.
        let result = match unsafe { error.as_ref() } {
            None => Ok(()),
            Some(error) => Err(error.localizedDescription().to_string()),
        };
        let _ = done.try_send(result);
    });

    let app = NSBundle::mainBundle().bundleURL();
    NSWorkspace::sharedWorkspace().setDefaultApplicationAtURL_toOpenURLsWithScheme_completionHandler(
        &app,
        &NSString::from_str("mailto"),
        Some(&handler),
    );
    answer
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn claim() -> smol::channel::Receiver<Result<(), String>> {
    linux::claim()
}

/// Linux keeps the choice in `mimeapps.list`, by desktop entry, and
/// `xdg-mime` reads and writes it the way each desktop expects.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::Handler;

    /// PeakMail's desktop entry: the app's id, as the windows carry it.
    const ENTRY: &str = "com.fablepeak.peakmail.desktop";
    const SCHEME: &str = "x-scheme-handler/mailto";

    pub fn current() -> Handler {
        // A Flatpak declares what it opens in its entry, and the person
        // chooses in the system's settings. It cannot see `mimeapps.list`.
        if Path::new("/.flatpak-info").exists() {
            return Handler::System;
        }
        // No entry, nothing for the desktop to point at.
        if find(ENTRY).is_none() {
            return Handler::Unbundled;
        }
        let Ok(output) = Command::new("xdg-mime").args(["query", "default", SCHEME]).output() else {
            return Handler::Other(None);
        };
        let theirs = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if theirs == ENTRY {
            return Handler::PeakMail;
        }
        if theirs.is_empty() {
            return Handler::Other(None);
        }
        let name = find(&theirs)
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| name(&text))
            .or_else(|| theirs.strip_suffix(".desktop").map(str::to_string));
        Handler::Other(name)
    }

    pub fn claim() -> smol::channel::Receiver<Result<(), String>> {
        let (done, answer) = smol::channel::bounded(1);
        std::thread::spawn(move || {
            // Where the choice is written, which xdg-mime will not make itself.
            if let Some(config) = config_home() {
                let _ = std::fs::create_dir_all(config);
            }
            let result = match Command::new("xdg-mime").args(["default", ENTRY, SCHEME]).output() {
                Ok(output) if output.status.success() => Ok(()),
                Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Err(tr("xdg-mime is not installed; it comes with xdg-utils.").to_string())
                }
                Err(e) => Err(e.to_string()),
            };
            let _ = done.send_blocking(result);
        });
        answer
    }

    fn config_home() -> Option<PathBuf> {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    }

    /// Where a desktop entry is installed, looked for where the desktop
    /// looks: the user's own first, then the system's.
    fn find(entry: &str) -> Option<PathBuf> {
        let home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
        let system = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
        home.into_iter()
            .chain(system.split(':').map(PathBuf::from))
            .map(|dir| dir.join("applications").join(entry))
            .find(|path| path.is_file())
    }

    /// The name an entry gives its app, untranslated.
    pub(super) fn name(entry: &str) -> Option<String> {
        let mut in_entry = false;
        for line in entry.lines().map(str::trim) {
            if line.starts_with('[') {
                in_entry = line == "[Desktop Entry]";
            } else if in_entry && let Some(name) = line.strip_prefix("Name=") {
                return Some(name.trim().to_string());
            }
        }
        None
    }
}

impl Workspace {
    /// Asks again who opens email links, and repaints if the answer changed.
    ///
    /// Cheap — LaunchServices answers from memory — so it is asked whenever
    /// the window comes forward, which is how a change made in Mail's own
    /// settings while PeakMail was running shows up here.
    pub(crate) fn refresh_default_mail(&mut self, cx: &mut Context<Self>) {
        if self.claiming_default_mail {
            return;
        }
        let now = current();
        if now != self.default_mail {
            self.default_mail = now;
            cx.notify();
        }
    }

    /// Makes PeakMail the app that opens email links.
    pub(crate) fn make_default_mail_app(&mut self, cx: &mut Context<Self>) {
        self.refresh_default_mail(cx);
        match &self.default_mail {
            Handler::PeakMail => {
                self.say(tr("PeakMail already opens email links"), cx);
                return;
            }
            Handler::Unbundled if cfg!(target_os = "macos") => {
                self.say(tr("Only PeakMail.app can be the default email app, not a build run from cargo"), cx);
                return;
            }
            Handler::Unbundled => {
                self.say(tr("Only an installed PeakMail can be the default email app; see scripts/install-linux.sh"), cx);
                return;
            }
            Handler::System => {
                self.say(tr("Choose PeakMail for email under Default Apps in your system settings"), cx);
                return;
            }
            Handler::Unknown | Handler::Other(_) => {}
        }
        if self.claiming_default_mail {
            return;
        }
        self.claiming_default_mail = true;
        cx.notify();

        let answer = claim();
        cx.spawn(async move |this, cx| {
            let result = answer.recv().await.unwrap_or_else(|_| Err(tr("no answer from the system").into()));
            this.update(cx, |this, cx| {
                this.claiming_default_mail = false;
                this.default_mail = current();
                match (&this.default_mail, result) {
                    (Handler::PeakMail, _) => this.say(tr("Email links now open in PeakMail"), cx),
                    // On Linux the reason is usually worth reading: a missing
                    // tool, rather than somebody saying no to a prompt.
                    (_, Err(why)) if !cfg!(target_os = "macos") => {
                        this.say(trf("Could not make PeakMail the default email app: {why}", &[("why", &why)]), cx);
                    }
                    (_, Err(why)) => {
                        log::info!("macOS did not make PeakMail the default email app: {why}");
                        this.say(tr("Email links still open in another app"), cx);
                    }
                    (_, Ok(())) if cfg!(windows) => {
                        this.say(tr("In the window that opens, choose PeakMail under Email"), cx);
                    }
                    (_, Ok(())) => this.say(tr("Email links still open in another app"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Puts the sidebar's offer away for good. Settings still has the button.
    pub(crate) fn decline_default_mail(&mut self, cx: &mut Context<Self>) {
        self.settings.default_mail_declined = true;
        self.persist_settings(cx);
        self.say(tr("You can still do this in Settings \u{2192} Accounts"), cx);
    }

    /// Whether the sidebar should be asking.
    ///
    /// Only once there is an account to send from: a link that opens a
    /// composer with nothing to send it from is worse than the app it took
    /// the job from.
    pub(crate) fn offers_default_mail(&self) -> bool {
        // Not from the demo: somebody trying PeakMail out has not decided to
        // keep it yet, and their links should not start opening in it.
        self.default_mail.can_claim()
            && !self.settings.default_mail_declined
            && !self.accounts.is_empty()
            && !self.demo
    }

    /// The offer, at the foot of the sidebar.
    ///
    /// There rather than in a dialog for the same reason an update is: it is
    /// a suggestion, and a modal in front of the mail on launch would make the
    /// one thing nobody asked for the first thing they have to deal with.
    /// Two answers and both are final — yes hands the job over, no puts the
    /// offer away for good.
    pub(crate) fn render_default_mail_offer(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.offers_default_mail() {
            return None;
        }
        let now = match &self.default_mail {
            Handler::Other(Some(name)) => {
                trf("Addresses you click elsewhere open in {name}.", &[("name", &name)])
            }
            _ => tr("Addresses you click elsewhere open in another app.").to_string(),
        };

        let answer = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .cursor_pointer()
                .font_weight(if primary { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                .text_color(if primary { theme.accent } else { theme.text_faint })
                .hover(|s| s.underline())
                .child(label)
        };

        Some(
            div()
                .id("default-mail-offer")
                .flex()
                .flex_col()
                .gap_1()
                .flex_shrink_0()
                .mx_2()
                .mb_1()
                .px_2p5()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.elevated)
                .text_size(theme.small_text_size)
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(tr("Open email links in PeakMail?")),
                )
                .child(div().text_color(theme.text_faint).child(SharedString::from(now)))
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .pt(px(2.))
                        .children(self.claiming_default_mail.then(|| {
                            div().text_color(theme.text_faint).child(match cfg!(target_os = "macos") {
                                true => tr("Waiting for macOS\u{2026}"),
                                false => tr("Waiting for the system\u{2026}"),
                            })
                        }))
                        .when(!self.claiming_default_mail, |row| {
                            row.child(
                                answer("default-mail-yes", tr("Make Default"), true)
                                    .on_click(cx.listener(|this, _, _, cx| this.make_default_mail_app(cx))),
                            )
                            .child(
                                answer("default-mail-no", tr("No Thanks"), false)
                                    .on_click(cx.listener(|this, _, _, cx| this.decline_default_mail(cx))),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    /// Answers a URL macOS handed over — a `mailto:` link somebody clicked
    /// elsewhere, now that PeakMail is the app that opens them.
    pub(crate) fn open_link(&mut self, url: &str, cx: &mut Context<Self>) {
        match Mailto::parse(url) {
            Some(mail) => self.compose_mailto(mail, cx),
            None => log::warn!("asked to open a link that is not mailto: {url}"),
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "freebsd")))]
mod tests {
    #[test]
    fn an_entry_is_named_by_its_own_name_and_not_a_translation_or_an_action() {
        let entry = "[Desktop Entry]\nType=Application\nName[de]=Post\nName=Thunderbird\n\n\
                     [Desktop Action ComposeMessage]\nName=Write a message\n";
        assert_eq!(super::linux::name(entry).as_deref(), Some("Thunderbird"));
        assert_eq!(super::linux::name("[Desktop Action X]\nName=No\n"), None);
    }
}
