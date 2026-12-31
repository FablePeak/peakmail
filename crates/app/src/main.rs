//! PeakMail — an email client drawn with Longbridge's Native Shell (nsh).
//!
//! Usage:
//!   peakmail                    open the store at ~/.local/share/peakmail
//!   peakmail --demo 100000      generate a synthetic mailbox and open it
//!   peakmail --db path.db       use a specific store

// A release build on Windows is a window, not a console program.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod badge;
#[cfg(windows)]
mod badge_windows;
mod folder_menu;
mod peek;
mod notify;
mod accounts_ui;
mod actions;
mod assist;
mod activity;
mod chrome;
mod client_sync;
mod clients;
mod clients_board;
mod clients_import;
mod clients_mail;
mod clients_profile;
mod clients_window;
mod crash;
mod date_menu;
mod dates;
mod default_mail;
#[cfg(windows)]
#[path = "install_windows.rs"]
mod install;
#[cfg(windows)]
#[path = "registry_windows.rs"]
mod registry;
mod demo;
mod drafts;
mod extension_flow;
mod extension_ui;
mod extensions;
mod clock;
mod compose;
mod frame;
mod folder_tree;
mod folder_ui;
mod i18n;
mod icons;
mod images;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod instance;
#[cfg(windows)]
#[path = "instance_windows.rs"]
mod instance;
mod keys;
mod links;
mod logos;
mod message_list;
mod message_rows;
mod menus;
mod message_view;
mod page_view;
mod palette;
mod perf;
mod folds;
mod popup;
#[cfg(debug_assertions)]
mod scroll_stress;
mod priority;
mod follow_up;
mod query_worker;
mod recipients;
mod settings;
mod settings_ui;
mod settings_window;
mod about_window;
mod sidebar;
mod sidebar_nav;
mod sync_flow;
mod text_area;
mod text_input;
mod theme;
mod thread_folds;
mod unsubscribe;
mod ui;
// Most of it is how a Mac replaces itself, and on Windows only its tests use it.
#[cfg_attr(windows, allow(dead_code))]
mod update;
mod workspace;

use anyhow::{Context as _, Result};
use peakmail_store::Store;
use std::{path::PathBuf, sync::Mutex, time::Instant};

use nsh_core::element::{self, Component, IntoElement as _, NoEvent, Scope};
use platform::{AppOptions, AppSource, Root};

#[cfg(windows)]
use nsh_platform_windows as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use nsh_platform_linux as platform;

use crate::{
    settings::{Settings, WindowState},
    theme::{ActiveTheme, Theme},
    ui::{App, Window},
    workspace::Workspace,
};

struct Args {
    db: Option<PathBuf>,
    demo: Option<usize>,
    write_config: bool,
    /// Open Clients at launch: `Some(true)` on the board.
    clients: Option<bool>,
    /// `mailto:` links to write to, which is how Linux hands one over: the
    /// desktop entry runs `peakmail %u`.
    links: Vec<String>,
}

fn parse_args() -> Result<Args> {
    parse(std::env::args().skip(1))
}

fn is_mailto(arg: &str) -> bool {
    arg.get(..7).is_some_and(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
}

fn parse(mut argv: impl Iterator<Item = String>) -> Result<Args> {
    let mut args = Args { db: None, demo: None, write_config: false, clients: None, links: Vec::new() };

    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--db" => {
                args.db = Some(
                    argv.next().context("--db needs a path")?.into(),
                );
            }
            "--demo" => {
                let n = argv.next().context("--demo needs a message count")?;
                args.demo = Some(n.parse().context("--demo needs a number")?);
            }
            "--write-config" => args.write_config = true,
            "--clients" => args.clients = Some(false),
            "--board" => args.clients = Some(true),
            "-h" | "--help" => {
                println!("{}", help());
                std::process::exit(0);
            }
            // How Windows hands over a link that was pressed. Whoever wrote
            // the link wrote what follows, and a quote mark in it can end the
            // argument it was put in, so nothing after this is an option.
            "--mailto" => args.links.extend(argv.by_ref().filter(|arg| is_mailto(arg))),
            // A notification was pressed with no PeakMail open. Windows adds
            // the second of its own accord.
            "-ToastActivated" | "-Embedding" => {}
            link if is_mailto(link) => args.links.push(link.to_string()),
            other => anyhow::bail!("unrecognized argument: {other}"),
        }
    }
    Ok(args)
}

/// `--help`, with the keys this platform has.
fn help() -> std::borrow::Cow<'static, str> {
    let help = include_str!("../help.txt");
    if cfg!(target_os = "macos") {
        return help.into();
    }
    // The ones that are not just `cmd` becoming `ctrl`, first; see `keys`.
    // Padded to what they replace, so the columns still line up.
    let help = help
        .replace("ctrl-n/p ", "alt-down/up ")
        .replace("cmd-alt-d         ", "ctrl-shift-l      ")
        .replace("cmd-", "ctrl-");
    if cfg!(windows) {
        return help
            .replace("~/.local/share/peakmail/", "%LOCALAPPDATA%\\peakmail\\")
            .replace("~/.config/peakmail/", "%APPDATA%\\peakmail\\")
            .into();
    }
    help.into()
}

/// `mail.db` in PeakMail's data directory.
fn default_db_path() -> PathBuf {
    peakmail_core::paths::data_dir().join("mail.db")
}

/// What the window side of start-up needs, made before NSH runs and picked up
/// on its thread.
struct Start {
    store: Store,
    settings: Settings,
    extensions_root: PathBuf,
    demo: bool,
    open_clients: Option<bool>,
    links: smol::channel::Receiver<Vec<String>>,
    #[cfg(not(target_os = "macos"))]
    other_copies: smol::channel::Receiver<Vec<String>>,
    launched: Instant,
}

static START: Mutex<Option<Start>> = Mutex::new(None);

/// Joins the console the app was started from, if there was one. A release
/// build on Windows is not a console program, so without this `--help` and a
/// mistyped option would say nothing at all.
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // Failing is the ordinary case: started from Explorer, or already in one.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn main() -> Result<()> {
    // The clock start-up is measured against. Taken first so that everything
    // between here and the first frame is inside it, including the parts that
    // are nobody's code — reading preferences, opening a database whose pages
    // may or may not still be in the page cache.
    //
    // Start-up is the one timing this app did not measure, and the one users
    // notice first: it is a number that swings by a factor of thirty between
    // a cold page cache and a warm one, and without the phases broken out
    // there is no way to tell which phase swung. `RUST_LOG=peakmail=debug` prints
    // them.
    let launched = Instant::now();
    peakmail_store::search::use_local_time(clock::local_offset);

    // Before anything else: most of this app runs inside Cocoa callbacks,
    // where a panic cannot unwind and the process aborts with the message
    // lost. The hook is the last place it exists.
    crash::install();

    #[cfg(windows)]
    attach_console();

    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("peakmail=info,warn"),
    )
    .init();

    #[cfg(windows)]
    if let Ok(program) = std::env::current_exe()
        && let Some(job) = install::job(&program, &std::env::args_os().skip(1).collect::<Vec<_>>())
    {
        return install::run(job);
    }

    let args = parse_args()?;

    if args.write_config {
        return write_example_config();
    }

    // Preferences are read before the window exists, so the first frame is
    // already painted in the chosen theme rather than flashing the default —
    // and before the store, because they say whether that is the demo.
    let mut settings = Settings::load();

    // The demo somebody chose on the welcome screen is where PeakMail opens until
    // they leave it, unless a store was asked for by name.
    let named = args.db.is_some() || args.demo.is_some();
    if !named && settings.demo && !demo::store_path().exists() {
        // Deleted from under it: back to the real mailbox, not an empty demo.
        settings.demo = false;
        if let Err(e) = settings.save() {
            log::warn!("could not forget the missing demo: {e:#}");
        }
    }
    let tried_demo = !named && settings.demo;
    if !named && !tried_demo {
        demo::clear_away_later();
    }

    // A demo corpus goes to its own database so it can never be confused with,
    // or write into, real mail.
    let (path, seed_with) = match args.demo {
        Some(count) => (
            args.db.unwrap_or_else(|| std::env::temp_dir().join("peakmail-demo.db")),
            Some(count),
        ),
        None if tried_demo => (demo::store_path(), None),
        None => (args.db.unwrap_or_else(default_db_path), None),
    };

    // Before the store is touched, and before a demo is made afresh over the
    // top of one in use: if a copy of PeakMail already has this store, it gets
    // the links and this one goes. The Mac sees to that itself.
    #[cfg(windows)]
    {
        update::take_over();
        install::keep_listed();
        default_mail::repair();
    }
    #[cfg(not(target_os = "macos"))]
    let other_copies = match instance::claim(&path, &args.links) {
        instance::Start::HandedOver => {
            // Said for whoever started it from a terminal, who might otherwise
            // wonder why nothing happened there: a `--demo` asked for while
            // that demo is open is not made afresh, for one.
            println!("PeakMail is already open on {}; handed over to it.", path.display());
            return Ok(());
        }
        instance::Start::First(arrivals) => arrivals,
    };

    let store = if let Some(count) = seed_with {
        // Regenerating is the point of the flag, so it starts from empty.
        let started = Instant::now();
        let (store, clients) = if cfg!(debug_assertions)
            && std::env::var("PEAKMAIL_STRESS_SCROLL").as_deref() == Ok("1")
        {
            let tabs = std::env::var_os("PEAKMAIL_STRESS_TABS").is_some();
            settings.messages.conversations = tabs;
            let made = peakmail_store::demo::create_scroll_demo(&path, count)?;
            if tabs {
                peakmail_store::demo::sort_into_tabs(&made.0, count)?;
            }
            made
        } else {
            peakmail_store::demo::create(&path, count, |_| {})?
        };
        let elapsed = started.elapsed();
        println!(
            "generated {count} messages and {clients} clients in {:.2}s ({:.0} msg/s) -> {}",
            elapsed.as_secs_f64(),
            count as f64 / elapsed.as_secs_f64(),
            path.display(),
        );
        store
    } else {
        let opening = Instant::now();
        let store = Store::open(&path)?;
        log::debug!("store opened in {:?}", opening.elapsed());
        store
    };

    // Before anything can sync: mail stored from here on is indexed by who is
    // on it only if Clients has been added, and not at all otherwise.
    store.set_people_index(settings.clients)?;

    if seed_with.is_none() && !tried_demo && store.is_empty()? {
        println!(
            "The store at {} is empty. Try:\n    peakmail --demo 100000",
            path.display()
        );
    }

    // Where extensions are installed, worked out from the store's own path so
    // that `--db somewhere/else.db` gets that directory's extensions rather
    // than the ones belonging to the real mailbox.
    let extensions_root = extensions::directory(&path);

    let open_clients = args.clients;
    if open_clients.is_some() && !settings.clients {
        println!("Clients is not added. Add it in Settings \u{2192} Extensions, then try again.");
    }

    log::debug!("ready to open a window {:?} after launch", launched.elapsed());

    // Links handed over on the command line, which is how they come on
    // Windows and Linux: a `mailto:` clicked in a browser starts PeakMail with
    // the address as an argument.
    let (links, arrived_links) = smol::channel::unbounded::<Vec<String>>();
    if !args.links.is_empty() {
        let _ = links.try_send(args.links);
    }

    crate::i18n::set_language(settings.language);
    *START.lock().expect("start-up state") = Some(Start {
        store: store.clone(),
        settings,
        extensions_root,
        demo: seed_with.is_some() || tried_demo,
        open_clients,
        links: arrived_links,
        #[cfg(not(target_os = "macos"))]
        other_copies,
        launched,
    });

    let icon = icons::app_icon_path();
    let code = platform::run_app(
        AppSource::Rust(Root::of::<PeakMail>()),
        AppOptions {
            title: "PeakMail".into(),
            app_id: if named { frame::OTHER_APP_ID } else { frame::APP_ID }.into(),
            size: (1280, 820),
            icon,
            ..Default::default()
        },
    );

    // Tidy the write-ahead log away, so the next launch opens a database
    // rather than recovering one. Failure is not worth reporting: nothing is
    // lost by skipping it, the mail is already committed, and the only cost is
    // that the next start is the slow kind.
    if let Err(e) = store.checkpoint() {
        log::debug!("could not check the write-ahead log in: {e:#}");
    }

    #[cfg(debug_assertions)]
    anyhow::ensure!(!scroll_stress::failed(), "scroll stress test failed");
    if code == std::process::ExitCode::SUCCESS {
        Ok(())
    } else {
        anyhow::bail!("the window could not be run")
    }
}

/// NSH's root: nothing to show of its own — PeakMail's windows are opened from
/// here, on NSH's thread.
struct PeakMail;

impl Component for PeakMail {
    type Props = ();
    type Event = NoEvent;

    fn view(_: (), _: Scope<NoEvent>) -> impl element::IntoElement {
        if let Some(start) = START.lock().expect("start-up state").take() {
            ui::install();
            ui::with_app(|cx| run(start, cx));
        }
        element::view().into_element()
    }
}

/// Opens the mailbox and wires what works from any window.
fn run(start: Start, cx: &mut App) {
    let Start {
        store,
        settings,
        extensions_root,
        demo,
        open_clients,
        links: arrived_links,
        #[cfg(not(target_os = "macos"))]
        other_copies,
        launched,
    } = start;

    actions::bind_keys(cx);
    menus::bind_keys(cx);
    menus::init(settings.clients, cx);
    let theme = ActiveTheme(Theme::new(settings.theme));
    images::limit_memory();
    ui::set_field_colors(theme.field_colors());
    ui::set_scrollbar_color(theme.0.text);
    ui::set_follow_system(settings.theme_follows_system);
    cx.set_global(theme);
    assist::init(&settings, cx);

    let remembered = settings.window.filter(|state| state.x > -10_000. && state.y > -10_000.);
    let spec = ui::WindowSpec {
        title: "PeakMail".into(),
        context: "PeakMail",
        size: remembered.map_or((1280., 820.), |w| (w.width.max(760.), w.height.max(480.))),
        min_size: Some((760., 480.)),
        position: remembered.map(|w| (w.x, w.y)),
        // The search field shares a row with the window's buttons, instead of
        // a strip of its own under them.
        title_bar: cfg!(windows).then_some(theme::tokens::TOP_BAR_HEIGHT),
        maximized: remembered.is_some_and(|w| w.maximized),
        fixed: false,
    };
    let mailbox = match ui::open_window(cx, spec, {
        let store = store.clone();
        let settings = settings.clone();
        move |window, cx| Workspace::new(store, settings, extensions_root, demo, window, cx)
    }) {
        Ok(mailbox) => mailbox,
        Err(e) => {
            log::error!("failed to open the window: {e:#}");
            cx.quit();
            return;
        }
    };

    // The end of the part anyone is waiting on. Everything after this line
    // — the sync, the update check, the handlers below — happens with a
    // window already on its way to the screen.
    log::info!("window opened {:?} after launch", launched.elapsed());

    // Only where there is a screen to put it on: off them, NSH has already
    // found it a better place than the one remembered.
    if let Some(place) = remembered.filter(on_a_display) {
        let WindowState { x, y, width, height, maximized } = place;
        let _ = mailbox.update(cx, |_, window, _| {
            window.settle_at(ui::Place {
                x,
                y,
                width: width.max(760.),
                height: height.max(480.),
                maximized,
            })
        });
    }

    let workspace = mailbox.entity(cx).expect("the mailbox window was just opened");
    workspace.update(cx, |workspace, _| workspace.mail_window = Some(mailbox.clone()));
    #[cfg(debug_assertions)]
    if (demo
        || std::env::var_os("PEAKMAIL_STRESS_READER").is_some()
        || std::env::var_os("PEAKMAIL_STRESS_TABS").is_some())
        && std::env::var("PEAKMAIL_STRESS_SCROLL").as_deref() == Ok("1")
    {
        scroll_stress::run(workspace.clone());
    }

    ui::on_surroundings({
        let workspace = workspace.clone();
        move |cx, now| workspace.update(cx, |workspace, cx| workspace.surroundings_changed(now, cx))
    });

    // These work from whichever window is in front: a composer has no
    // workspace in its dispatch chain, and only the mailbox knows how to open
    // the settings window.
    ui::on_action({
        let workspace = workspace.clone();
        move |_: &crate::actions::OpenSettings, cx: &mut App| {
            crate::settings_window::open(workspace.clone(), cx);
        }
    });

    // The client book, beside the store, and its background work: the
    // people index fills in and sources are pulled whether or not the
    // window is open. Only once Clients has been added; otherwise none of
    // it exists, and the handlers below have nothing to open.
    if settings.clients {
        clients::init(store.clone(), cx);
    }
    workspace.update(cx, |_, cx| {
        // The mailbox draws a client's stage beside their name, so it
        // repaints when the book changes.
        cx.observe_global::<clients::ClientBook>(|_, cx| cx.notify()).detach();
    });

    // Clients, like Settings, from whichever window is in front — on the
    // sender of the message being read in the mailbox.
    ui::on_action({
        let workspace = workspace.clone();
        move |_: &crate::actions::OpenClients, cx: &mut App| {
            let (clients, person) = {
                let workspace_now = workspace.read(cx);
                (workspace_now.settings.clients, workspace_now.selected_person())
            };
            if clients {
                crate::clients_window::open(workspace.clone(), person, false, cx);
            }
        }
    });
    ui::on_action({
        let workspace = workspace.clone();
        move |_: &crate::actions::OpenClientBoard, cx: &mut App| {
            if workspace.read(cx).settings.clients {
                crate::clients_window::open(workspace.clone(), None, true, cx);
            }
        }
    });

    if let Some(board) = open_clients.filter(|_| settings.clients) {
        crate::clients_window::open(workspace.clone(), None, board, cx);
    }

    // A link handed over opens a composer from the mailbox, whichever window
    // is in front.
    cx.spawn({
        let workspace = workspace.clone();
        async move |cx| {
            while let Ok(urls) = arrived_links.recv().await {
                workspace.update(cx, |workspace, cx| {
                    for url in &urls {
                        workspace.open_link(url, cx);
                    }
                });
            }
        }
    })
    .detach();

    // What later copies handed over before they went: links to write to, or
    // nothing, which means they were started to bring PeakMail forward. Either
    // way the mailbox comes to the front.
    #[cfg(not(target_os = "macos"))]
    cx.spawn({
        let workspace = workspace.clone();
        let mailbox = mailbox.clone();
        async move |cx| {
            while let Ok(urls) = other_copies.recv().await {
                let _ = cx.update(|cx| mailbox.update(cx, |_, window, _| window.activate_window()));
                workspace.update(cx, |workspace, cx| {
                    for url in &urls {
                        workspace.open_link(url, cx);
                    }
                });
            }
        }
    })
    .detach();

    // Pressing a notification opens the message it was about. Somebody has to
    // be listening for Windows to bring the window forward at all.
    #[cfg(windows)]
    cx.spawn({
        let workspace = workspace.clone();
        let mailbox = mailbox.clone();
        async move |cx| {
            loop {
                let pressed = nsh_core::element::next_notification_press().await;
                let _ = cx.update(|cx| mailbox.update(cx, |_, window, _| window.activate_window()));
                match notify::pressed(&pressed.id) {
                    notify::Opens::Message(message) => {
                        workspace.update(cx, |workspace, cx| match notify::is_reply(&pressed) {
                            true => workspace.reply_to_notified(&message, cx),
                            false => workspace.open_notified(&message, cx),
                        });
                    }
                    notify::Opens::Updates => {
                        let _ = cx.update(|cx| {
                            settings_window::open_at(workspace.clone(), settings_ui::Section::Updates, cx)
                        });
                    }
                    notify::Opens::Mailbox => {}
                }
            }
        }
    })
    .detach();

    // Making PeakMail that app, from the palette, whichever window is in front.
    ui::on_action({
        let workspace = workspace.clone();
        move |_: &crate::actions::MakeDefaultMailApp, cx: &mut App| {
            workspace.update(cx, |workspace, cx| workspace.make_default_mail_app(cx));
        }
    });

    // Who opens email links, asked now that the window is up, and again
    // whenever it comes forward — that is how a change made in another app's
    // settings while this one was running is noticed.
    workspace.update(cx, |workspace, cx| workspace.refresh_default_mail(cx));
    ui::on_window_activated(mailbox.window_id(), {
        let workspace = workspace.clone();
        move |cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.refresh_default_mail(cx);
                workspace.check_for_updates_if_due(cx);
            })
        }
    });

    // About, like Settings, from whichever window is in front.
    ui::on_action({
        let workspace = workspace.clone();
        move |_: &crate::actions::AboutPeakMail, cx: &mut App| {
            crate::about_window::open(workspace.clone(), cx);
        }
    });

    ui::on_action({
        let workspace = workspace.clone();
        let mailbox = mailbox.clone();
        move |_: &crate::actions::Quit, cx: &mut App| {
            // The composers' autosave is debounced, so the last sentence
            // typed before quitting has not necessarily been written yet.
            if workspace.update(cx, |workspace, cx| workspace.held_open(cx)) {
                return;
            }
            workspace.update(cx, |workspace, cx| workspace.save_open_drafts(cx));
            let _ = mailbox.update(cx, |workspace, window, cx| {
                workspace.window_closing(window, cx)
            });
            cx.quit();
        }
    });

    // The close button does not go through this app's close action, and it is
    // the last moment the window can be measured. Closing the mailbox closes
    // PeakMail: there is no way to reopen it from a window left behind.
    let _ = mailbox.update(cx, |_, window, cx| {
        let workspace = workspace.clone();
        window.on_window_should_close(cx, move |window, cx| {
            if workspace.update(cx, |workspace, cx| workspace.held_open(cx)) {
                return false;
            }
            workspace.update(cx, |workspace, cx| {
                workspace.save_open_drafts(cx);
                workspace.window_closing(window, cx);
                remember_window(window);
            });
            cx.defer(|cx| cx.quit());
            true
        });
    });
}

/// Whether a remembered place is on one of the displays there are now.
fn on_a_display(state: &WindowState) -> bool {
    element::desktop::displays().iter().any(|display| {
        let bounds = display.bounds;
        state.is_usable_on(settings::Bounds {
            x: bounds.origin.x.0,
            y: bounds.origin.y.0,
            width: bounds.size.width.0,
            height: bounds.size.height.0,
        })
    })
}

/// Writes down where the mailbox window is.
pub(crate) fn remember_window(window: &Window) {
    let Some(geometry) = window_state(window) else { return };
    let mut settings = Settings::load();
    if settings.window != Some(geometry) {
        settings.window = Some(geometry);
        if let Err(e) = settings.save() {
            log::warn!("could not remember the window position: {e:#}");
        }
    }
}

/// A window's geometry, in the form it is remembered in.
pub(crate) fn window_state(window: &Window) -> Option<WindowState> {
    window
        .window_bounds()
        .map(|(x, y, width, height, maximized)| WindowState { x, y, width, height, maximized })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Args> {
        parse(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn nothing_in_a_link_is_taken_for_an_option() {
        let args =
            parsed(&["--mailto", "mailto:ana@example.com", "--db", "x.db", "--write-config"]).unwrap();
        assert_eq!(args.links, ["mailto:ana@example.com"]);
        assert!(args.db.is_none() && !args.write_config);
        assert!(parsed(&["--mailto", "--demo", "5"]).unwrap().demo.is_none());
    }

    #[test]
    fn a_pressed_notification_starts_it_like_any_other_way() {
        assert!(parsed(&["-ToastActivated", "-Embedding"]).unwrap().links.is_empty());
        assert_eq!(parsed(&["MAILTO:a@example.com"]).unwrap().links.len(), 1);
        assert!(parsed(&["--no-such-thing"]).is_err());
    }
}

/// Writes a commented example `accounts.toml`, without clobbering a real one.
fn write_example_config() -> Result<()> {
    let path = peakmail_net::Config::default_path();

    if path.exists() {
        println!("{} already exists; leaving it alone.", path.display());
        return Ok(());
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&path, peakmail_net::Config::example())
        .with_context(|| format!("writing {}", path.display()))?;

    println!("Wrote {}. Edit it, then run peakmail and press {}.", path.display(), keys::native("cmd-shift-n"));
    Ok(())
}

