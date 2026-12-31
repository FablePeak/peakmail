//! The root view: all application state, and the actions that change it.
//!
//! There is one entity for the whole window rather than an entity per pane.
//! Panes here are pure functions of this state (see the sibling modules), which
//! means there is exactly one place a message can be selected, one place a
//! query is issued, and no cross-pane synchronization to get wrong.
//!
//! The rule that keeps it fast: **`render` never touches the database.** Every
//! query runs on a background thread and writes its result back into this
//! struct, so painting only ever walks data that is already in memory.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nsh_core::element::Signal;

use crate::ui::prelude::*;
use crate::ui::{
    AnyElement, App, Context, Enter, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, ListHandle, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, ScrollStrategy, SharedString,
    Hsla, Subscription, Task, Window, app_signal, div, pane, panes, px,
};
use peakmail_core::{folder_name, Account, Envelope, Flags, InboxTab, Mailbox, MailboxId, MailboxRole, MessageId, TabCount, ThreadId, html};
use anyhow::Context as _;
use peakmail_net::{Config, Progress, SyncMode};
use peakmail_store::changes::{ListChanges, ListMark};
use peakmail_store::{Query, Scope, Store, search::Search};

use crate::{
    activity::{Activities, ActivityKind},
    actions::*,
    folder_ui::{FolderAction, FolderPrompt},
    i18n::{tr, trf, trn},
    images::{Embedded, ImageStore, Remote},
    menus::CloseWindow,
    message_rows::MessageRows,
    palette::{Destination, PaletteMode, PaletteState},
    perf::Perf,
    query_worker::QueryWorker,
    settings::{Settings, WindowState},
    settings_ui::SettingsState,
    text_input::{InputChanged, TextInput},
    theme::{ActiveTheme, Theme, ThemeAccess, ThemeId, tokens},
    update::{Stage, UpdateState},
};

/// How many envelopes are pulled into memory for the list.
///
/// The list is virtualized, so this bounds memory rather than frame time: at
/// roughly 200 bytes per envelope, 200k rows is about 40 MB, and scrolling
/// through all of them costs the same as scrolling through ten.
pub(crate) const LIST_LIMIT: usize = 200_000;

/// How often a copy left open asks whether there is a newer one. It is one
/// small file from the releases page.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(60 * 60);

/// How soon it asks again when no answer came: a computer that has just woken
/// may be without a network for a minute, and an hour is long to wait for that.
const UPDATE_RETRY_EVERY: Duration = Duration::from_secs(5 * 60);

/// Whether to look for a newer version, this long after it was last looked for.
fn update_due(since_asked: Option<Duration>, unanswered: bool) -> bool {
    let every = if unanswered { UPDATE_RETRY_EVERY } else { UPDATE_CHECK_EVERY };
    // A little early is on time: the timer is not exact, and one that found it
    // a moment short would wait another turn.
    since_asked.is_none_or(|since| since >= every - Duration::from_secs(60))
}

/// How long a search of a letter or two waits for the next one.
const SEARCH_PAUSE: Duration = Duration::from_millis(150);

/// Whether the word being typed in the search box is too short to have been
/// finished. Its answer is most of the mailbox, and cannot be interrupted once
/// asked for: the index gathers every word that begins that way first.
fn only_begun(text: &str) -> bool {
    text.split_whitespace().next_back().is_some_and(|word| word.chars().count() <= 2)
}

/// What the search box says it will search.
fn mail_search_prompt() -> &'static str {
    tr("Search all mail \u{2014} try from: or is:unread")
}


/// How long a message has to stay in the reader before it counts as read.
///
/// Long enough that cursoring through a list does not mark everything you
/// passed, short enough that actually reading something always beats it. Half
/// a second is about as fast as a held arrow key repeats, which is the case
/// this exists for: stopping on a message is deliberate, scrolling past one is
/// not.
const MARK_READ_AFTER: Duration = Duration::from_millis(500);

/// How many older messages one press of "load older" fetches.
///
/// A batch rather than the rest of the folder: an archive of forty thousand is
/// a download somebody should be able to stop after the first thousand, and
/// pressing again is a cheaper way to say "keep going" than a progress bar
/// with a cancel button.
const BACKFILL_BATCH: usize = 1_000;

/// How many filing operations can be taken back.
///
/// Deep enough that undo is never the thing that ran out, shallow enough that
/// the stack is not a second copy of the mailbox.
const UNDO_DEPTH: usize = 32;

/// What a drag out of the message list carries.
///
/// The ids are behind an `Rc` because the payload is built during render, once
/// per visible row: with the whole mailbox selected, cloning the list into
/// thirty rows a frame would be the one thing in the list that scales with the
/// mailbox rather than with the screen.
#[derive(Debug, Clone)]
pub struct DraggedMessages {
    pub ids: Arc<Vec<MessageId>>,
    /// What the thing under the cursor says.
    pub label: SharedString,
}

/// An account being dragged into a new place in the sidebar.
///
/// Carries the address because that is what the order is written down as: an
/// account id is a local number that a rebuilt store hands out again in a
/// different order, and an arrangement that quietly permuted itself would be
/// worse than none.
#[derive(Debug, Clone)]
pub struct DraggedAccount {
    pub email: SharedString,
    pub label: SharedString,
}

/// One reversible filing operation: where each message was before it moved.
///
/// Only moves are recorded. Deleting out of the Trash removes the row and its
/// body from the store, and no stack can put those back \u{2014} an undo that
/// silently restores nothing would be worse than no undo at all.
#[derive(Debug, Clone)]
pub struct Undoable {
    /// What was moved, phrased for the status bar: a quoted subject, or
    /// `3 messages`.
    pub summary: String,
    /// Each message with the mailbox it came from.
    pub moves: Vec<(MessageId, MailboxId)>,
    /// What it did to the counts, to be done the other way round.
    counted: Vec<Counted>,
    /// The rows it took off the list and which list that was, so that they are
    /// back at once and not when the folder has been read again.
    taken: Option<(Listing, Vec<Envelope>)>,
}

/// One message counted out of a folder and into another.
#[derive(Debug, Clone, Copy)]
struct Counted {
    from: MailboxId,
    to: MailboxId,
    unread: bool,
    /// Whether its conversation counts for one with something unread.
    waiting: bool,
    /// The tab of the inbox it left, or goes back to.
    tab: Option<InboxTab>,
}

/// What a list is of: where, which messages, and whether by conversation.
type Listing = (Scope, Query, bool);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Unread,
    Flagged,
    /// What the Priority sort says needs you: see `priority`.
    Priority,
}

impl Filter {
    pub fn label(self) -> &'static str {
        match self {
            Filter::All => tr("All"),
            Filter::Unread => tr("Unread"),
            Filter::Flagged => tr("Flagged"),
            Filter::Priority => tr("Priority"),
        }
    }

    fn next(self) -> Self {
        match self {
            Filter::All => Filter::Unread,
            Filter::Unread => Filter::Flagged,
            Filter::Flagged => Filter::Priority,
            Filter::Priority => Filter::All,
        }
    }
}

/// Which way the list is ordered by date.
///
/// Only by date: a mailbox is a timeline, and the columns that are not the
/// date — sender, subject — sort into orders nobody reads mail in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    /// Newest first. What a mail client means by "the top of the list".
    Newest,
    Oldest,
}

impl SortOrder {
    /// The header chip's label: the column, and the way it currently runs.
    pub fn label(self) -> &'static str {
        match self {
            SortOrder::Newest => tr("Date \u{2193}"),
            SortOrder::Oldest => tr("Date \u{2191}"),
        }
    }

    fn flipped(self) -> Self {
        match self {
            SortOrder::Newest => SortOrder::Oldest,
            SortOrder::Oldest => SortOrder::Newest,
        }
    }
}

/// Which divider is being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Divider {
    /// Between the sidebar and the message list.
    Sidebar,
    /// Between the message list and the reader.
    List,
}

/// A drag in progress.
#[derive(Debug, Clone, Copy)]
pub struct Drag {
    pub divider: Divider,
    /// Pointer x when the drag began.
    start_x: Pixels,
    /// The pane's width when the drag began, so the pane follows the pointer
    /// exactly rather than drifting by the offset within the divider.
    start_width: f32,
}

/// A message opened in the reader, with its body already parsed into blocks so
/// that scrolling it does no work beyond painting.
pub struct OpenMessage {
    pub envelope: Envelope,
    pub body: peakmail_core::Body,
    pub blocks: Vec<html::Block>,
    /// The letter as its sender laid it out, when it is the HTML that is
    /// read. Then there are no blocks.
    pub page: Option<peakmail_core::page::Page>,
    /// Which of the two bodies these blocks came from.
    pub source: html::Source,
    /// Images that arrived with the message, decoded once when it opened.
    pub embedded: Embedded,
    /// Indices of attachments whose bytes are in the store, so the reader can
    /// offer to open the ones it can and say why about the ones it cannot.
    pub stored_attachments: Vec<usize>,
}

/// One attachment being fetched.
pub(crate) struct AttachmentLoad {
    /// Which claim this is. A preview releases its chip when the download
    /// lands rather than when the panel closes, so the same chip can be
    /// claimed again while the first task is still running — and that task
    /// must not clear somebody else's claim on its way out.
    claim: u64,
    /// How much of the message has arrived, 0 to 1.
    pub fraction: f32,
}

/// What just happened to one attachment, for its own chip to say.
pub(crate) struct AttachmentNote {
    pub message: MessageId,
    pub index: usize,
    pub text: String,
    pub tone: NoteTone,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum NoteTone {
    /// Under way. Acknowledges the click while the bytes are still moving.
    Working,
    Done,
    Failed,
}

impl OpenMessage {
    /// Parses a body into what the reader draws.
    ///
    /// Deliberately free of anything to do with the window, so it can be done
    /// on a background thread: `body_to_blocks` on 60KB of marketing HTML is
    /// real work, and doing it on the main thread meant the keystroke that
    /// arrived during it — very often the one deleting the message — waited
    /// for a message the person had already decided they did not want.
    pub(crate) fn new(
        envelope: Envelope,
        body: peakmail_core::Body,
        requested: html::Source,
        stored_attachments: Vec<usize>,
    ) -> Self {
        // What was actually used, not what was asked for: the reader labels
        // this, and a message with only one body ignores the preference.
        let source = html::effective_source(&body.plain, &body.html, requested);
        let page = match source {
            html::Source::Rich => peakmail_core::page::page(&body.html),
            html::Source::Plain => None,
        };
        let blocks = match page {
            Some(_) => Vec::new(),
            None => html::body_to_blocks(&body.plain, &body.html, source),
        };
        let embedded = Embedded::build(&body, &blocks, page.as_ref());
        Self { envelope, body, blocks, page, source, embedded, stored_attachments }
    }

    /// Whether offering the other body would show anything different.
    pub fn has_both_bodies(&self) -> bool {
        html::has_both(&self.body.plain, &self.body.html)
    }

    /// Remote images this message wants, which is what the load bar counts.
    pub fn remote_images(&self) -> Vec<String> {
        match &self.page {
            Some(page) => page.remote_images(),
            None => crate::images::remote_urls(&self.blocks),
        }
    }
}

pub struct Workspace {
    pub store: Store,
    focus_handle: FocusHandle,
    pub list_focus: FocusHandle,
    /// The sidebar's, so it can take the keyboard; see `sidebar_nav`.
    pub(crate) sidebar_focus: FocusHandle,
    /// The sidebar row the keyboard last moved to or clicked. `None` follows
    /// whatever the list is showing.
    pub(crate) sidebar_cursor: Option<crate::sidebar_nav::RowKey>,

    pub accounts: Vec<Account>,
    pub mailboxes: Vec<Mailbox>,
    pub scope: Scope,
    /// The folders a sync is inside right now, as (account address, path).    /// The folders a sync is inside right now, as (account address, path).
    ///
    /// A set rather than one folder: several connections work at once, so
    /// "what is syncing" is a handful of rows rather than a position in a
    /// list. The sidebar shows a spinner where each one's count would be.
    pub(crate) syncing_folders: std::collections::HashSet<(String, String)>,
    /// The queue behind the folders being worked on, for the bar in the
    /// footer. `syncing_folders` is the middle of it; this is the two ends.
    pub(crate) sync_flow: crate::sync_flow::SyncFlow,
    /// When the cursor last moved to a different message.
    ///
    /// Only used to tell a deliberate opening from one the cursor is passing
    /// through on its way somewhere else.
    selection_moved_at: Instant,
    /// A transient message and when it was set, for the toast.
    ///
    /// `status` alone was not enough to tell anyone anything: the status bar
    /// is off by default and is the only place it is drawn, so every message
    /// the app produced about an action it had just taken went into a field
    /// nothing rendered.
    toast: Option<Toast>,
    /// Takes the toast back down.
    toast_task: Option<Task<()>>,
    /// Attachments being fetched right now, and how far along.
    ///
    /// A chip in here is not clickable. A 16 MB fetch takes seconds, and a
    /// chip that still answers during it invites the second press that starts
    /// a second download of the same file.
    pub(crate) attachment_progress: HashMap<(MessageId, usize), AttachmentLoad>,
    /// Numbers the claims, so a finishing one cannot clear a newer one.
    next_attachment_claim: u64,
    /// What the last-touched attachment chip is saying, if anything.
    pub(crate) attachment_note: Option<AttachmentNote>,
    /// Clears that note when it has been up long enough.
    attachment_note_task: Option<Task<()>>,
    /// The unsubscribe being asked about or under way, if any.
    pub(crate) unsubscribe: Option<crate::unsubscribe::Unsubscribing>,
    /// Messages whose list headers have been asked of the server this session.
    pub(crate) list_header_lookups: HashSet<MessageId>,
    /// The recount of the folder list that is on its way, if any.
    folder_counts_task: Option<Task<()>>,
    /// Whether the folders are being counted; see
    /// [`Workspace::refresh_folders_async`].
    folder_counts: FolderCounts,
    /// Drains the five-second window while a sync runs.
    ///
    /// Held rather than detached so that dropping it stops the ticking: the
    /// counts only decay while there is something to decay.
    sync_flow_tick: Option<Task<()>>,
    pub filter: Filter,
    /// Which of an inbox's tabs is open. See [`Workspace::open_tab`].
    pub(crate) inbox_tab: InboxTab,
    /// One of an extension's filters, as `(extension, filter)`, narrowing the
    /// list to the messages it says are that kind. Only while the extension
    /// is switched on for the mailbox being looked at.
    pub(crate) label_filter: Option<(String, String)>,
    /// How many of the loaded messages each of the switched-on extension's
    /// filters holds, as `(filter, count)`, in the manifest's order.
    pub(crate) label_counts: Vec<(String, usize)>,
    /// A backlog being handed to an extension, by `(extension, mailbox)`.
    pub(crate) scans: HashMap<(String, MailboxId), Task<()>>,
    /// How far each of those has got: `(handed over, backlog)`.
    pub(crate) scan_progress: HashMap<(String, MailboxId), (usize, usize)>,
    pub sort: SortOrder,
    pub search: Entity<TextInput>,
    pub search_text: String,

    pub(crate) envelopes: MessageRows,
    /// The cursor: the row keyboard motion moves and the reader follows.
    pub selected: usize,
    /// The message the reader was pointed at, if one was chosen.
    ///
    /// `None` means the cursor is merely *at* the top rather than *on*
    /// anything: nobody has picked a message, so a reload leaves it on
    /// whatever is newest. With a choice recorded, a reload follows that
    /// message instead — mail arriving while you are reading something must
    /// not swap what you are reading, and mail arriving before you have
    /// chosen anything must not drag the cursor down the list away from it.
    pub(crate) chosen: Option<MessageId>,
    /// A message to be shown as soon as the list has its row: a notification
    /// about it was pressed. Until then nothing else is opened in its place.
    pub(crate) revealing: Option<MessageId>,
    /// The message a conversation is to open at, rather than at its oldest.
    pub(crate) thread_at: std::cell::Cell<Option<MessageId>>,
    /// Rows explicitly marked beyond the cursor.
    ///
    /// Empty is the common case and means "just the cursor's message", so
    /// nothing has to be marked for the single-message actions to work.
    pub(crate) marked: crate::message_rows::Marks,
    /// Shared by every marked row. Replaced only when marks or list order change.
    ordered_marks: std::cell::OnceCell<Arc<Vec<MessageId>>>,
    pub(crate) marked_summary: std::cell::OnceCell<crate::message_rows::SelectionSummary>,
    pub(crate) row_revision: u64,
    pub(crate) row_inputs: Signal<Option<crate::message_list::MountedList>>,
    /// Where a shift-range started.
    /// A message rather than a position, so the range still starts where it
    /// was put after new mail has moved the rows.
    anchor: Option<MessageId>,
    pub list_scroll: ListHandle,
    /// The reader's conversation view, to move it from outside. See
    /// `render_reader`.
    pub(crate) reader_list: ListHandle,
    /// Another conversation is up, which `reader_list` has yet to start at.
    pub(crate) reader_list_new: std::cell::Cell<bool>,
    pub(crate) thread_folds: crate::thread_folds::ThreadFolds,

    pub open: Option<OpenMessage>,
    /// When set, the reader shows every message in the conversation.
    pub thread_view: bool,
    pub thread: Vec<OpenMessage>,

    /// Sticky across messages: someone who switches to plain text is usually
    /// telling you something about the mail they read, not about one message.
    pub body_source: html::Source,
    /// Decoded remote images and the consent to fetch them.
    pub images: ImageStore,
    /// The logos of the companies mail comes from.
    pub(crate) logos: crate::logos::Logos,

    /// The draft being written, kept across closes so escape hides rather
    /// than destroys it.
    /// Open composer windows.
    ///
    /// Held so a second reply to the same message can bring the first forward,
    /// and so every draft can be written out when the app quits.
    pub composers: Vec<crate::ui::WindowHandle<crate::compose::Composer>>,
    /// The draft last put down, which is the one "resume draft" goes on with.
    ///
    /// Not opened at launch: a half-written message is something you left, and
    /// a window for it appearing over everything on start-up is not a greeting.
    pub restored_draft: Option<i64>,
    /// The drafts the sidebar's Drafts lists.
    pub drafts: crate::drafts::Drafts,
    /// The account another is being dragged over, and the folder mail is.
    pub drop_account: Option<String>,
    pub drop_folder: Option<peakmail_core::MailboxId>,
    /// The divider being dragged, with where the drag started.
    ///
    /// Held on the workspace rather than the divider element because the
    /// pointer leaves the divider almost immediately — the move events that
    /// matter arrive on the root.
    pub dragging: Option<Drag>,
    pub palette: Option<PaletteState>,
    /// The folder being created, renamed or deleted, and the question on
    /// screen about it.
    pub folder_prompt: Option<FolderPrompt>,
    /// The context menu open on a sidebar row, if any.
    pub folder_menu: Option<crate::folder_menu::FolderMenu>,
    /// The attached picture under the pointer.
    pub(crate) peek: crate::peek::Peek,
    /// A picture of the open message, shown large over the window.
    pub(crate) viewer: Option<crate::peek::Viewer>,
    /// The message whose row is under the pointer.
    pub(crate) hovered_row: Signal<Option<MessageId>>,
    /// The headings whose messages are folded away (see [`crate::folds`]).
    pub(crate) folded: std::collections::HashSet<&'static str>,
    pub(crate) fold_cache: std::cell::RefCell<Option<((u64, i64), crate::folds::Folds)>>,
    /// Held so the server round trip keeps running while the prompt waits.
    pub(crate) folder_task: Option<Task<()>>,
    pub settings: Settings,
    /// The extension host, or `None` where the wasm engine would not start.
    ///
    /// Everything that touches it checks first, so a build or a machine
    /// without extensions runs exactly the code it ran before they existed.
    pub extensions: Option<crate::extensions::Host>,
    /// Decorations the background has filled in since the last frame.
    ///
    /// A generation counter rather than a flag: a decoration pass that
    /// finishes after a newer one started has nothing new to say.
    pub(crate) extensions_task: Option<Task<()>>,
    /// Extensions switched on or off since launch, by id. Applied at the next
    /// launch, and shown in Settings until then.
    pub(crate) extension_switches: HashMap<String, bool>,
    pub settings_ui: Option<SettingsState>,
    /// The settings window, so a second ⌘, brings it forward rather than
    /// opening a rival copy of the same state.
    pub settings_window: Option<crate::ui::WindowHandle<crate::settings_window::SettingsWindow>>,
    /// The window this mailbox is in, for the others to bring forward.
    pub mail_window: Option<crate::ui::WindowHandle<Workspace>>,
    /// The About window, so asking for it again brings it forward.
    pub about_window: Option<crate::ui::WindowHandle<crate::about_window::AboutWindow>>,
    pub sidebar_visible: bool,
    /// How wide the mail window is, which the panes share.
    pub(crate) window_width: f32,

    /// Whether a message list has landed since launch.
    list_landed: bool,

    pub status: String,
    /// What the window is busy with, shown at the foot of the sidebar.
    ///
    /// Separate from `status`, which says what just happened: this says what
    /// is still happening, and survives the next thing that wants the status
    /// line.
    pub activities: Activities,
    /// Where the search for a newer PeakMail has got to, once there is anything
    /// to say about it. `None` until a check finds something or fails.
    pub update: Option<UpdateState>,
    /// When a newer version was last looked for, and an answer came.
    pub(crate) update_checked: Option<i64>,
    /// When it was last looked for, answer or not.
    update_asked: Option<Instant>,
    /// Whether that time ended without an answer.
    update_unanswered: bool,
    /// The version last announced: each is said once.
    update_announced: Option<crate::update::Version>,
    /// Who opens `mailto:` links — PeakMail, or another app it could offer to
    /// take the job from.
    pub(crate) default_mail: crate::default_mail::Handler,
    /// Waiting on macOS to answer a request to make PeakMail that app.
    pub(crate) claiming_default_mail: bool,
    /// Filing operations that can still be taken back, oldest first.
    pub undo_stack: Vec<Undoable>,
    /// A status line to show once the pending reload lands.
    ///
    /// [`Workspace::reload`] clears the status on success, so a message about
    /// what just happened has to survive the refresh that follows it.
    status_after_reload: Option<String>,
    pub perf: Perf,

    /// Bumped on every reload so a slow query that finishes after a newer one
    /// discards its own result instead of overwriting fresher data.
    generation: u64,
    /// Where list queries run: one at a time, and only the newest of those
    /// waiting. See [`QueryWorker`].
    list_queries: QueryWorker,
    /// The list's own connection to the store, when it has one. See
    /// [`peakmail_store::ListReader`].
    list_reader: Option<Arc<peakmail_store::ListReader>>,
    /// What the list on screen was asked for: scope, query, grouping. A reload
    /// asking for something else is a new list, which `reload` shows a first
    /// page of before the rest.
    landed_query: Option<Listing>,
    /// When the rows on screen were read, if what changed since is enough to
    /// bring them up to date. See [`Store::list_changes`].
    list_mark: Option<ListMark>,
    /// Conversations whose rows were changed here before the store was. They
    /// are read again whatever the store says, which may have refused.
    recheck: HashSet<ThreadId>,
    /// Where the rows on screen are from. Another folder's stay up until those
    /// of the one just opened are read, and nothing may be done to them then.
    rows_of: Option<Scope>,
    /// Whether the rows are only the first page of the list, whose length is
    /// not known yet.
    pub(crate) paged: bool,
    /// Why the rest of such a list is wanted, once something needs it. Until
    /// then it is not read: of most tabs only the top is ever looked at.
    rest: Option<Rest>,
    /// Whether [`Self::watch_for_rest`] is about to look.
    rest_watched: bool,
    /// Whether the next reload is for another tab of the same inbox.
    tab_opened: bool,
    /// Changes made here that the store has not finished writing. What is read
    /// from it meanwhile is how things were.
    writing: usize,
    /// Goes up when such a write begins and when it ends.
    written: u64,
    /// The list was read across one, and is to be read again after it.
    reload_owed: bool,
    /// The newest reload's generation, where the query thread can see it. An
    /// interrupt stops the statement a superseded reload is running, not the
    /// reload: without this, one stopped during its first page went straight
    /// on to read the whole list for a search nobody was making any more.
    newest_reload: Arc<AtomicU64>,
    /// When the list was last re-queried because mail arrived.
    ///
    /// A full sync reports every few hundred messages, and re-querying on
    /// each would put a scan of the whole mailbox between every batch. The
    /// list grows in steps instead.
    last_arrival_reload: Instant,
    reload_task: Option<Task<()>>,
    /// The search waiting to see whether another letter follows.
    search_pause: Option<Task<()>>,
    body_task: Option<Task<()>>,
    /// See [`Self::follow_open_thread`].
    thread_task: Option<Task<()>>,
    /// What `body_task` is loading: the message, and whether as a thread.
    ///
    /// A click selects and then opens, and both ask for the same message.
    /// Without this the second asked a moment after the first, looked like a
    /// cursor travelling, and threw the first load away to start again behind
    /// the travel debounce — 90ms on every click, for nothing.
    pub(crate) loading: Option<(MessageId, bool)>,
    /// Takes the message before off the reader when the next one is slow.
    overstay_task: Option<Task<()>>,
    /// Held so a sync keeps running; dropping the task would cancel it.
    sync_task: Option<Task<()>>,
    /// The backfill in flight, and the flag that stops a second one starting.
    backfill_task: Option<Task<()>>,
    pub backfilling: bool,
    /// One watcher per account, holding an idle IMAP connection. Dropping
    /// these is what stops them.
    watch_tasks: Vec<Task<()>>,
    /// The accounts those are for, as they were set up when each was started.
    watched: Vec<peakmail_net::config::AccountConfig>,
    /// The debounced sync a watcher asked for.
    watch_sync_task: Option<Task<()>>,
    /// Accounts a watcher has said changed, by address, waiting for a sync.
    ///
    /// A set, so a server that pings five times is synced once. Kept across a
    /// sync that is already running rather than dropped: mail that lands in
    /// the middle of one is fetched the moment it ends, where it used to wait
    /// for the next time anything at all happened.
    pending_syncs: std::collections::BTreeSet<String>,
    /// Whether everything is to be synced once the running sync ends: an
    /// account was added while it ran, and it does not know of that one.
    sync_again: bool,
    /// What is wrong with an account, by address, for the sidebar to say.
    ///
    /// Without this a failing account was silent: a sync's failures went to a
    /// status line the next update overwrote, and a watcher's to the log. An
    /// account could stop receiving mail for days with nothing on screen
    /// different from one that simply had none.
    pub(crate) account_problems: HashMap<String, AccountProblem>,
    /// The pending "this has been read". Replaced whenever the reader changes
    /// message, which is what cancels it.
    mark_read_task: Option<Task<()>>,
    /// The debounced send of queued changes. Replacing it cancels the one it
    /// replaces, which is the whole debounce: archiving forty messages one
    /// keystroke at a time is one connection, not forty.
    push_task: Option<Task<()>>,
    pub syncing: bool,
    /// Whether this store is made up — the welcome screen's demo, or one
    /// generated by `peakmail --demo`.
    ///
    /// Nothing in it is anyone's, so nothing about it goes to a server: no
    /// sync, no idle watch, no queued changes pushed, and no send. That last
    /// one matters most. A draft whose sender has no account falls back to
    /// the first account configured, and a demo opened on a Mac with real
    /// accounts would otherwise send from one of them.
    pub demo: bool,
    /// Whether `accounts.toml` lists any account, as of launch or the last
    /// change made in Settings. With no mail stored either, it is what makes
    /// this a first run.
    pub has_accounts: bool,
    /// Going into the demo or coming out of it, while that is under way.
    pub(crate) switching: Option<crate::demo::Switch>,
    /// The Priority sort: what it has counted, and the open message's
    /// verdict and replies.
    pub(crate) priority: crate::priority::Priority,
    pub(crate) follow_ups: crate::follow_up::FollowUps,
    /// What the window's own surface is painted with. The one part of the
    /// view that is bound rather than drawn: it is outside every pane.
    look: Signal<Look>,
    _subscriptions: Vec<Subscription>,
}

/// The colors and type everything in the main window starts from.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    canvas: Hsla,
    text: Hsla,
    font: &'static str,
    size: Pixels,
}

impl Look {
    fn of(theme: &Theme) -> Self {
        Self {
            canvas: theme.canvas,
            text: theme.text,
            font: theme.font,
            size: theme.text_size,
        }
    }
}

impl Workspace {
    pub fn new(
        store: Store,
        settings: Settings,
        extensions_root: std::path::PathBuf,
        demo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            TextInput::new(mail_search_prompt(), cx)
        });

        // Re-query as the user types. Search is fast enough that waiting would
        // only add latency — except for a letter or two, which match most of a
        // mailbox and are nearly always on the way to a longer word.
        let subscription = cx.subscribe(&search, |this: &mut Self, _, event: &InputChanged, cx| {
            this.search_text = event.0.to_string();
            this.selected = 0;
            this.chosen = None;
            // Emptied to show a message, it still leads there.
            if !this.search_text.is_empty() {
                this.revealing = None;
            }
            this.search_pause = None;
            match only_begun(&this.search_text) {
                true => {
                    this.search_pause = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(SEARCH_PAUSE).await;
                        this.update(cx, |this, cx| this.reload(cx)).ok();
                    }));
                }
                false => this.reload(cx),
            }
            // The field's own clear button.
            cx.notify_panes(panes::TOP);
        });
        search.update(cx, |_, cx| cx.shown_in_pane(panes::TOP));
        window.draw_in_panes();

        let list_focus = cx.focus_handle();
        window.focus(&list_focus);

        // A handle, so the clone costs nothing and the host holds one for the
        // background threads it answers extensions on.
        let store_for_extensions = store.clone();
        let list_reader = match store.list_reader() {
            Ok(reader) => reader.map(Arc::new),
            Err(e) => {
                log::warn!("no separate reader for the list ({e:#}); sharing the store's");
                None
            }
        };

        let mut this = Self {
            store,
            focus_handle: cx.focus_handle(),
            list_focus,
            sidebar_focus: cx.focus_handle(),
            sidebar_cursor: None,
            accounts: Vec::new(),
            mailboxes: Vec::new(),
            scope: Scope::Everything,
            syncing_folders: std::collections::HashSet::new(),
            sync_flow: crate::sync_flow::SyncFlow::default(),
            selection_moved_at: Instant::now(),
            attachment_progress: HashMap::new(),
            next_attachment_claim: 0,
            toast: None,
            toast_task: None,
            attachment_note: None,
            attachment_note_task: None,
            unsubscribe: None,
            list_header_lookups: HashSet::new(),
            sync_flow_tick: None,
            folder_counts_task: None,
            folder_counts: FolderCounts::Settled,
            filter: Filter::All,
            inbox_tab: InboxTab::Primary,
            label_filter: None,
            label_counts: Vec::new(),
            scans: HashMap::new(),
            scan_progress: HashMap::new(),
            sort: SortOrder::Newest,
            search,
            search_text: String::new(),
            envelopes: MessageRows::default(),
            selected: 0,
            chosen: None,
            revealing: None,
            thread_at: Default::default(),
            marked: Default::default(),
            ordered_marks: std::cell::OnceCell::new(),
            marked_summary: std::cell::OnceCell::new(),
            row_revision: 0,
            row_inputs: app_signal(None),
            anchor: None,
            list_scroll: ListHandle::new(),
            reader_list: ListHandle::new(),
            reader_list_new: Default::default(),
            thread_folds: Default::default(),
            open: None,
            thread_view: false,
            thread: Vec::new(),
            body_source: html::Source::default(),
            // Seeded from the preference, so a reader who has said yes once
            // is not asked again on every launch.
            images: {
                let mut store = ImageStore::default();
                store.set_always(settings.load_remote_images);
                store.set_domains(settings.image_domains.clone());
                store
            },
            logos: Default::default(),
            composers: Vec::new(),
            restored_draft: None,
            drafts: Default::default(),
            drop_account: None,
            drop_folder: None,
            dragging: None,
            palette: None,
            folder_prompt: None,
            folder_menu: None,
            peek: Default::default(),
            viewer: None,
            hovered_row: app_signal(None),
            folded: Default::default(),
            fold_cache: Default::default(),
            folder_task: None,
            settings,
            settings_ui: None,
            settings_window: None,
            mail_window: None,
            about_window: None,
            sidebar_visible: true,
            window_width: window.width().filter(|&width| width > 0.).unwrap_or(f32::INFINITY),
            list_landed: false,
            status: String::new(),
            activities: Activities::default(),
            update: None,
            update_checked: None,
            update_asked: None,
            update_unanswered: false,
            update_announced: None,
            default_mail: crate::default_mail::Handler::Unknown,
            claiming_default_mail: false,
            undo_stack: Vec::new(),
            status_after_reload: None,
            perf: Perf::default(),
            generation: 0,
            list_queries: QueryWorker::new(),
            list_reader,
            landed_query: None,
            list_mark: None,
            recheck: Default::default(),
            rows_of: None,
            paged: false,
            rest: None,
            rest_watched: false,
            tab_opened: false,
            writing: 0,
            written: 0,
            reload_owed: false,
            newest_reload: Arc::new(AtomicU64::new(0)),
            last_arrival_reload: Instant::now(),
            reload_task: None,
            search_pause: None,
            body_task: None,
            thread_task: None,
            loading: None,
            overstay_task: None,
            sync_task: None,
            backfill_task: None,
            backfilling: false,
            watch_tasks: Vec::new(),
            watched: Vec::new(),
            watch_sync_task: None,
            pending_syncs: std::collections::BTreeSet::new(),
            sync_again: false,
            account_problems: HashMap::new(),
            mark_read_task: None,
            push_task: None,
            syncing: false,
            demo,
            has_accounts: false,
            switching: None,
            priority: Default::default(),
            follow_ups: Default::default(),
            look: app_signal(Look::of(cx.theme())),
            extensions: crate::extensions::Host::open(extensions_root, store_for_extensions),
            extensions_task: None,
            extension_switches: HashMap::new(),
            _subscriptions: vec![
                subscription,
                // Signing in, or connecting a key, is when mail that arrived
                // without an AI to sort it can be sorted.
                cx.observe_global::<crate::assist::Assistant>(|this, cx| {
                    this.sort_new_mail(cx);
                    this.check_follow_ups(cx);
                }),
            ],
        };

        // The one store read still in front of the first frame. It has to be:
        // the sidebar cannot be drawn without knowing what the folders are.
        let folders = Instant::now();
        this.refresh_folders(cx);
        log::debug!("folder list read in {:?}", folders.elapsed());

        this.write_previews_again(cx);

        // Whatever was half-written when the app last closed.
        this.restore_draft(cx);
        // Open on the first account's inbox, the way a mail client should.
        if let Some(inbox) = this.mailboxes.iter().find(|m| m.role == MailboxRole::Inbox) {
            this.scope = Scope::Mailbox(inbox.id);
        }
        // Reading the folders above usually lands on the inbox already, and
        // that started the query for it. A second would replace it with the
        // same query, and the work the first had done would be thrown away.
        if this.reload_task.is_none() {
            this.reload(cx);
        }

        // After the reload is asked for rather than before it: compiling a
        // component is a compiler run, and nothing about it belongs in front
        // of the first list of messages.
        this.start_extensions(cx);
        this.start_follow_ups(cx);

        // A mail client should be current by the time you have finished
        // looking at the window, so start a sync if an account is configured
        // — unless the mail on screen is made up, and there is nothing to
        // sync it with.
        this.has_accounts = Config::load(Config::default_path())
            .is_ok_and(|config| !config.accounts.is_empty());
        this.note_missing_accounts(cx);
        if this.has_accounts && !this.demo {
            // Everything on the way in: a launch is where the folder list
            // gets built and reconciled, and it is the one sync nobody is
            // waiting on a keystroke for.
            this.start_sync(SyncMode::Everything, cx);
            // And from then on the server says when, rather than being asked.
            this.start_watching(cx);
        }

        // Quietly, and only for a copy that could act on the answer: a build
        // running out of `target/` has nothing to replace, and telling its
        // developer that their own working tree is out of date every time
        // they press run would be a notification with no action behind it.
        if crate::update::checks_by_itself() {
            this.check_for_updates_if_due(cx);
            // And again every hour while it stays open, or sooner when no
            // answer came: a copy that is never quit would otherwise never
            // hear of a release. A computer that
            // slept through the hour is asked for when the window comes
            // forward, by `check_for_updates_if_due`.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(UPDATE_RETRY_EVERY).await;
                    if this.update(cx, |this, cx| this.check_for_updates_if_due(cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        this
    }

    /// Makes the preview lines anew that an earlier version made, if there are
    /// any. See [`peakmail_store::previews`].
    fn write_previews_again(&self, cx: &mut Context<Self>) {
        // What a list shows without scrolling, before anything else.
        const FIRST: usize = 2_000;
        const BATCH: usize = 50;

        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            // Not while the window is being drawn for the first time.
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let stale = {
                let store = store.clone();
                cx.background_executor().spawn(async move { store.stale_previews() }).await
            };
            let stale = match stale {
                Ok(stale) if stale.is_empty() => return,
                Ok(stale) => std::sync::Arc::new(stale),
                Err(e) => return log::warn!("previews not looked for: {e:#}"),
            };
            let started = Instant::now();
            let mut done = 0;
            loop {
                let batch = done..stale.len().min(done + BATCH);
                let finished = batch.is_empty();
                done = batch.end;
                let written = {
                    let (store, stale) = (store.clone(), stale.clone());
                    cx.background_executor().spawn(async move { store.refresh_previews(&stale[batch]) }).await
                };
                if let Err(e) = written {
                    return log::warn!("previews not written again: {e:#}");
                }
                if (finished || done == FIRST)
                    && this.update(cx, |this, cx| this.reload_when_written(cx)).is_err()
                {
                    return;
                }
                if finished {
                    return log::info!("{done} previews written again in {:?}", started.elapsed());
                }
                // Room for anything else that wants the store.
                cx.background_executor().timer(Duration::from_millis(5)).await;
            }
        })
        .detach();
    }

    /// The query implied by the current search box and filter chip.
    fn query(&self) -> Query {
        if !self.search_text.trim().is_empty() {
            Query::Text(self.search_text.clone())
        } else {
            let query = match self.filter {
                Filter::All => Query::All,
                Filter::Unread => Query::Unread,
                Filter::Flagged => Query::Flagged,
                Filter::Priority => Query::Priority,
            };
            match self.open_tab() {
                Some(tab) => Query::In(tab, Box::new(query)),
                None => query,
            }
        }
    }

    /// The tab the list shows, when what is open is an inbox that has them.
    ///
    /// Not of a search, which is through everything, and not of Priority: what
    /// needs you may be in any of them.
    pub(crate) fn open_tab(&self) -> Option<InboxTab> {
        let whole = !self.search_text.trim().is_empty() || self.filter == Filter::Priority;
        (!whole && self.tab_counts().is_some()).then_some(self.inbox_tab)
    }

    /// How much is in each tab of what is open, if it has any.
    pub(crate) fn tab_counts(&self) -> Option<[TabCount; 5]> {
        count_tabs(self.scope, &self.mailboxes)
    }

    /// Opens another tab of the inbox.
    pub(crate) fn set_tab(&mut self, tab: InboxTab, cx: &mut Context<Self>) {
        if self.inbox_tab == tab {
            return;
        }
        self.inbox_tab = tab;
        self.label_filter = None;
        self.selected = 0;
        self.chosen = None;
        self.revealing = None;
        self.clear_marks();
        // The rows up are the last tab's until this one's are read, and
        // nothing may be done to them under the name of another.
        self.rows_of = None;
        self.rest = None;
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.tab_opened = true;
        self.reload(cx);
        // The tab answers the press; its rows follow.
        cx.notify_panes(panes::LIST);
    }

    pub(crate) fn toggle_inbox_tabs(&mut self, cx: &mut Context<Self>) {
        self.settings.inbox_tabs = !self.settings.inbox_tabs;
        self.inbox_tab = InboxTab::Primary;
        self.persist_settings(cx);
        self.refresh_folders(cx);
        self.reload(cx);
        cx.notify();
    }

    /// Takes in the folders as the store has them.
    fn set_mailboxes(&mut self, mut mailboxes: Vec<Mailbox>) {
        if !self.settings.inbox_tabs {
            mailboxes.iter_mut().for_each(|m| m.tabs = None);
        }
        self.mailboxes = mailboxes;
    }

    /// Whether the list on screen is the answer to `text`.
    #[cfg(debug_assertions)]
    pub(crate) fn answered(&self, text: &str) -> bool {
        self.landed_query.as_ref().is_some_and(|(_, query, _)| match (query, text.trim().is_empty()) {
            (Query::In(_, query), true) => **query == Query::All,
            (query, true) => *query == Query::All,
            (query, false) => *query == Query::Text(text.to_string()),
        })
    }

    /// Which rows are up, and the tab they are all of once they all are.
    #[cfg(debug_assertions)]
    pub(crate) fn tab_landed(&self) -> (u64, Option<InboxTab>) {
        let tab = self.landed_query.as_ref().and_then(|(_, query, _)| match query {
            Query::In(tab, _) => Some(*tab),
            _ => None,
        });
        (self.row_revision, tab)
    }

    /// What to mark in the rows, while the list shows what a search found.
    pub(crate) fn search_marks(&self) -> Option<peakmail_store::search::Marks> {
        // Asked for every row, and most of the time there is no search.
        (!self.search_text.trim().is_empty()).then(|| Search::parse(&self.search_text, 0).marks()).flatten()
    }

    /// What the search box asks for, when there is something in it.
    ///
    /// For which folders it covers: the relative dates it may hold are not
    /// worked out.
    fn search(&self) -> Option<Search> {
        match self.query() {
            Query::Text(text) if !text.trim().is_empty() => Some(Search::parse(&text, 0)),
            _ => None,
        }
    }

    /// What the list on screen covers: the folder that is open, or while the
    /// search box has something in it every folder, as the box says.
    ///
    /// That leaves out deleted mail and spam, so with one of those two open the
    /// search stays in it: what else would it be looking for. Unless it names
    /// a folder with `in:`, which is the answer to that.
    pub(crate) fn listed_scope(&self) -> Scope {
        let binned = || {
            self.mailboxes.iter().any(|m| {
                Scope::Mailbox(m.id) == self.scope && matches!(m.role, MailboxRole::Trash | MailboxRole::Junk)
            })
        };
        match self.search() {
            Some(search) if !search.folder.is_empty() || !binned() => Scope::Everything,
            _ => self.scope,
        }
    }

    /// Reloads the folder list and its counts. Cheap enough to run
    /// synchronously — it is one grouped query over an indexed column.
    pub fn refresh_folders(&mut self, cx: &mut Context<Self>) {
        match (self.store.accounts(), self.store.mailboxes()) {
            (Ok(accounts), Ok(mailboxes)) => {
                self.accounts = accounts;
                self.set_mailboxes(mailboxes);
                self.leave_hidden_scope(cx);
                // Here rather than in render: the count changes when the
                // folders do, and putting it in the draw path would set it
                // sixty times a second to the same value.
                crate::badge::set(&self.mailboxes);
            }
            (Err(e), _) | (_, Err(e)) => self.status = trf("Could not read folders: {e}", &[("e", &e)]),
        }
    }

    /// Keeps the footer's five-second window draining while a sync runs.
    ///
    /// The counts in the bar are worked out against *now*, and most of what
    /// changes them is an event: a folder opening, a folder finishing. What is
    /// not an event is a completion ageing out, so without a clock the bar
    /// would freeze mid-burst every time the network went quiet — which is the
    /// exact moment it is supposed to show going quiet.
    ///
    /// Slower than a frame on purpose. This is a five-second window; a tick
    /// eight times a second moves each bar by well under a pixel and there is
    /// nothing to be gained by asking for more.
    const SYNC_FLOW_TICK: Duration = Duration::from_millis(125);

    fn start_sync_flow_tick(&mut self, cx: &mut Context<Self>) {
        self.sync_flow_tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Self::SYNC_FLOW_TICK).await;

                // Ends itself when the sync does, so the last tick after a run
                // is one timer rather than a loop nobody turned off.
                let running = this.update(cx, |this, cx| {
                    this.sync_flow.forget_old(Instant::now());
                    // Only what shows a sync: the list and the message have
                    // nothing new to draw eight times a second.
                    cx.notify_panes(panes::SIDEBAR | panes::STATUS | panes::OVERLAY);
                    this.syncing
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Something shown as done is about to be written. [`Self::write_ended`]
    /// follows, whatever became of it.
    fn write_begins(&mut self) {
        self.writing += 1;
        self.written += 1;
    }

    fn write_ended(&mut self, cx: &mut Context<Self>) {
        self.writing = self.writing.saturating_sub(1);
        self.written += 1;
        if self.writing == 0 && self.reload_owed {
            self.reload(cx);
        }
        self.refresh_folders_async(cx);
    }

    /// To be compared with itself once the store has been read: whether what
    /// was read has everything done here in it. `None` never has.
    fn as_written(&self) -> Option<u64> {
        (self.writing == 0).then_some(self.written)
    }

    fn holds_all(&self, since: Option<u64>) -> bool {
        since.is_some() && since == self.as_written()
    }

    fn reload_when_written(&mut self, cx: &mut Context<Self>) {
        match self.writing {
            0 => self.reload(cx),
            _ => self.reload_owed = true,
        }
    }

    /// Moves messages between the counts beside the folders, on this frame.
    /// They are counted properly once the store has them where they are going.
    fn count(&mut self, moved: &[Counted], cx: &mut Context<Self>) {
        for &Counted { from, to, unread, waiting, tab } in moved {
            let (unread, waiting) = (unread as u32, waiting as u32);
            if let Some(from) = self.mailboxes.iter_mut().find(|m| m.id == from) {
                from.count_out(1, unread);
                from.count_in_tab(tab, |tab| tab.leave(1, unread));
                from.count_threads(tab, |threads| threads.saturating_sub(waiting));
            }
            if let Some(to) = self.mailboxes.iter_mut().find(|m| m.id == to) {
                to.total += 1;
                to.unread += unread;
                to.count_in_tab(tab, |tab| tab.arrive(1, unread));
                to.count_threads(tab, |threads| threads + waiting);
            }
        }
        self.counts_changed(cx);
    }

    fn counts_changed(&self, cx: &mut Context<Self>) {
        crate::badge::set(&self.mailboxes);
        cx.notify_panes(FOLDER_COUNTS);
    }

    /// Reloads the folder list off the UI thread.
    ///
    /// The synchronous [`Workspace::refresh_folders`] is fine in response to a
    /// click, but during a sync the store is busy writing and the counts query
    /// walks every message — blocking a frame on that is exactly the thing
    /// this app is supposed not to do.
    pub fn refresh_folders_async(&mut self, cx: &mut Context<Self>) {
        let store = self.store.clone();

        // One recount at a time, and never more than one waiting. Deleting a
        // stack of mail one key at a time asked for a count of every message
        // per keystroke, and those queries queued behind each other on the one
        // store lock — which is most of what made an instant action take
        // seconds.
        //
        // A throttle rather than a debounce, deliberately. A sync asks for
        // this on every progress event, and a debounce that restarts its timer
        // each time would never fire at all while one was running: the folder
        // list would sit frozen for the whole sync, which is the thing that
        // asking on every event was for.
        //
        // One asked for while the store is already being read is not answered
        // by what that reads: a message deleted in that moment would stay in
        // the count until something else asked. It is counted again after.
        match self.folder_counts {
            FolderCounts::Settled => self.folder_counts = FolderCounts::Waiting,
            FolderCounts::Waiting => return,
            FolderCounts::Reading { .. } => {
                self.folder_counts = FolderCounts::Reading { again: true };
                return;
            }
        }

        self.folder_counts_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COUNTS_SETTLE).await;
            let reading = this.update(cx, |this, _| {
                this.folder_counts = FolderCounts::Reading { again: false };
                this.as_written()
            });
            let Ok(since) = reading else { return };
            let loaded = cx
                .background_executor()
                .spawn(async move { (store.accounts(), store.mailboxes()) })
                .await;

            this.update(cx, |this, cx| {
                let again = this.folder_counts == FolderCounts::Reading { again: true };
                this.folder_counts = FolderCounts::Settled;
                // What is shown already has the changes this was read without,
                // and would go back to how it was for a moment.
                let whole = this.holds_all(since);
                if again || !whole {
                    this.refresh_folders_async(cx);
                }
                if !whole {
                    return;
                }
                if let (Ok(accounts), Ok(mailboxes)) = loaded {
                    // Counts only, or folders that came or went: the list and
                    // the reader care about the second.
                    let same = accounts.len() == this.accounts.len()
                        && mailboxes.len() == this.mailboxes.len();
                    let tab = this.open_tab();
                    this.accounts = accounts;
                    this.set_mailboxes(mailboxes);
                    // The first sync that sorts an inbox gives it its tabs,
                    // and the list is then of one of them.
                    if this.open_tab() != tab {
                        this.reload(cx);
                        cx.notify_panes(panes::LIST);
                    }
                    crate::badge::set(&this.mailboxes);
                    this.leave_hidden_scope(cx);
                    this.load_follow_ups(cx);
                    match same {
                        true => cx.notify_panes(FOLDER_COUNTS),
                        false => cx.notify(),
                    }
                }
            })
            .ok();
        }));
    }

    /// Re-runs the message query on a background thread.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.reload_owed = false;
        let since = self.as_written();
        let tab_opened = std::mem::take(&mut self.tab_opened);

        let store = self.store.clone();
        let scope = self.listed_scope();
        let query = self.query();
        let grouped = self.settings.messages.conversations;
        // An extension switched on for this mailbox sorts the list into its
        // filters, which means asking it about every loaded message rather
        // than only the rows on screen. On a launch that is the component
        // compiling and then a call per message in the mailbox: seconds.
        //
        // So only a chosen filter is waited for, because only then are the
        // rows different. With none chosen — always the case at launch — the
        // list goes up first and the counts above it follow.
        let labels = self.active_scanner().and_then(|extension| {
            let host = self.extensions.clone()?;
            Some((host, extension, self.label_filter.clone()))
        });
        let (sort_now, count_after) = match labels {
            Some((host, extension, Some(filter))) if filter.0 == extension => {
                (Some((host, extension, Some(filter))), None)
            }
            Some((host, extension, _)) => (None, Some((host, extension))),
            None => (None, None),
        };
        let counting = count_after.is_some();

        // A new list — launch, another folder, a different search — goes up a
        // page at a time: the top `FIRST_PAGE` rows are a few milliseconds to
        // read, all 150,000 of a large inbox are a few hundred. The rest
        // follows in the same job. A reload of the list already on screen
        // (mail arriving, a flag changing) does not do this, because there the
        // list would shrink to a page under someone scrolled halfway down it.
        // Nor does anything that reorders or regroups what the query returns.
        //
        // Not for a search, either. Its answer is already small — the index
        // has done the narrowing — and two passes over it cost more than one:
        // measured at 250,000 messages, a search went from 131ms to 153ms.
        let asked = (scope, query.clone(), grouped);
        let asked_is_search = query.is_search();
        let same = self.landed_query.as_ref() == Some(&asked);
        if !same {
            self.rest = None;
        }
        let page_first = (self.envelopes.is_empty() || !same || self.paged)
            && self.rest.is_none()
            && !matches!(&query, Query::Text(text) if !text.trim().is_empty())
            && self.sort != SortOrder::Oldest
            && sort_now.is_none()
            && !counting;
        // The list on screen, and nothing about it but its messages can have
        // changed: only those conversations are read.
        // A tab stays at its first page for as long as that is all there is to
        // see of it. See `want_rest`.
        let page_only = page_first && (tab_opened || same && self.paged) && self.revealing.is_none();
        let changes_since = self.list_mark.filter(|_| {
            same
                && self.sort == SortOrder::Newest
                && sort_now.is_none()
                && !counting
                && self.envelopes.len() < LIST_LIMIT
        });
        let recheck = changes_since.map(|_| self.recheck.clone()).unwrap_or_default();
        let (page_tx, page_rx) = smol::channel::bounded::<Vec<Envelope>>(1);

        // Queued here, not from inside the task below: that task first runs
        // when the main thread is next free, and at launch that is 50ms of
        // window set-up later — 50ms the query could have spent running.
        let started = Instant::now();
        // Whatever list query is running now is for a list nobody wants any
        // more — the search box has moved on, or the folder has — so it stops
        // where it is rather than finishing first.
        let reader = self.list_reader.clone();
        self.newest_reload.store(generation, Ordering::Relaxed);
        let newest = self.newest_reload.clone();
        if let Some(reader) = &reader {
            reader.interrupt();
        }
        let query = self.list_queries.run(move || {
            if let Some(since) = changes_since
                && let Some(changes) = store.list_changes(scope, &query, grouped, since, &recheck)?
            {
                return anyhow::Ok(Reading::Changes(changes));
            }
            if page_first {
                let page = match (&reader, grouped) {
                    (Some(reader), true) => reader.conversations_page(scope, &query, FIRST_PAGE),
                    (Some(reader), false) => reader.envelopes(scope, &query, FIRST_PAGE),
                    (None, true) => store.conversations_page(scope, &query, FIRST_PAGE),
                    (None, false) => store.envelopes(scope, &query, FIRST_PAGE),
                };
                if let Ok(page) = page {
                    let full = page.len() >= FIRST_PAGE;
                    let _ = page_tx.try_send(page);
                    if page_only && full {
                        return Ok(Reading::Page);
                    }
                }
                // On the way through the tabs only the page of each is seen,
                // and the rest is most of the work.
                let landed = Instant::now();
                while tab_opened
                    && landed.elapsed() < TAB_RESTS
                    && newest.load(Ordering::Relaxed) == generation
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if newest.load(Ordering::Relaxed) != generation {
                    anyhow::bail!("superseded");
                }
            }
            // Before it is read, so that nothing falls in between.
            let mark = sort_now.is_none().then(|| store.mark_list()).transpose()?;
            let mut envelopes = match (&reader, grouped) {
                (Some(reader), true) => reader.conversations(scope, &query, LIST_LIMIT),
                (Some(reader), false) => reader.envelopes(scope, &query, LIST_LIMIT),
                (None, true) => store.conversations(scope, &query, LIST_LIMIT),
                (None, false) => store.envelopes(scope, &query, LIST_LIMIT),
            }?;
            let counts = match sort_now {
                Some((host, extension, filter)) => {
                    crate::extension_flow::sort_into_filters(&host, &extension, filter, &mut envelopes)
                }
                None => Vec::new(),
            };
            // Copied here rather than on the UI thread, where a whole
            // mailbox of envelopes is a frame's worth of cloning.
            if newest.load(Ordering::Relaxed) != generation {
                anyhow::bail!("superseded");
            }
            let to_count = counting.then(|| envelopes.clone());
            anyhow::Ok(Reading::Whole { rows: envelopes.into(), counts, to_count, mark })
        });

        self.reload_task = Some(cx.spawn(async move |this, cx| {
            // The first page, when there is one. Nothing arriving means the job
            // was superseded or the page failed; either way the full answer
            // below says which.
            if page_first && let Ok(page) = page_rx.recv().await {
                let landed = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return false;
                    }
                    let stays = page_only && page.len() >= FIRST_PAGE;
                    // Read before something done here was written. Nothing
                    // comes after this page to put it right.
                    if stays && !this.holds_all(since) {
                        this.reload_owed = true;
                        if same {
                            this.reload_when_written(cx);
                            return false;
                        }
                    }
                    this.list_landed = true;
                    this.rows_of = Some(scope);
                    this.replace_rows(page.into(), cx);
                    this.paged = true;
                    let shown = this.chosen.and_then(|id| row_for(&this.envelopes, id));
                    this.selected = shown.unwrap_or(0);
                    if stays {
                        this.perf.record_query(started.elapsed(), this.envelopes.len());
                        this.landed_query = Some(asked.clone());
                        this.recheck.clear();
                        this.label_counts = Vec::new();
                        this.status = this.status_after_reload.take().unwrap_or_default();
                        this.decorate_messages(cx);
                        // Further down than this page goes.
                        if this.chosen.is_some() && shown.is_none() {
                            this.want_rest(Rest::Rows, cx);
                        }
                    }
                    let had_open = this.open.is_some();
                    if this.revealing.is_none() {
                        this.sync_open_message(Showing::Landed, cx);
                    }
                    // Another tab is another list, and the rest of the window
                    // is as it was. The message draws itself when it is read.
                    match tab_opened && had_open == this.open.is_some() {
                        true => cx.notify_panes(LIST_LANDED),
                        false => cx.notify(),
                    }
                    if stays && this.reload_owed {
                        this.reload_when_written(cx);
                    }
                    true
                });
                if !matches!(landed, Ok(true)) {
                    return;
                }
            }

            // Superseded by a newer reload before it ran: that one will land.
            let Some(result) = query.await else { return };
            // All of it that was asked for is up already.
            if matches!(result, Ok(Reading::Page)) {
                return;
            }
            let elapsed = started.elapsed();
            let mut to_count = None;

            this.update(cx, |this, cx| {
                // A newer reload has already landed; this result is stale.
                if this.generation != generation {
                    return;
                }
                // Read before something done here was written, it would bring
                // back a message just deleted. The same list is better as it
                // is until it can be read whole; another is shown meanwhile.
                if !this.holds_all(since) {
                    this.reload_owed = true;
                    if this.landed_query.as_ref() == Some(&asked) {
                        this.reload_when_written(cx);
                        return;
                    }
                }
                this.list_landed = true;
                this.rows_of = Some(scope);
                let revealing = this.revealing.take();
                let mut why = Showing::Landed;
                let had_open = this.open.is_some();
                let rest = this.rest.take();
                // Still every row of the page, and nothing else was picked.
                let all_marked = rest == Some(Rest::Marked) && this.all_marked();

                match result {
                    Ok(reading) => {
                        match reading {
                            Reading::Page => {}
                            Reading::Changes(changes) => {
                                this.perf.record_query(elapsed, changes.rows.len());
                                this.envelopes.patch(&changes.threads, changes.rows);
                                this.rows_changed();
                                this.list_mark = Some(changes.mark);
                            }
                            Reading::Whole { rows, counts, to_count: later, mark } => {
                                this.perf.record_query(elapsed, rows.len());
                                this.replace_rows(rows, cx);
                                this.landed_query = Some(asked);
                                this.list_mark = mark;
                                // Counts still to come keep the last ones up
                                // until they land, so a reload after new mail
                                // does not empty the chips for a moment.
                                match later {
                                    Some(later) => to_count = Some(later),
                                    None => this.label_counts = counts,
                                }
                                if this.sort == SortOrder::Oldest {
                                    this.envelopes.reverse();
                                }
                            }
                        }
                        this.recheck.clear();

                        // Keep the cursor on the chosen message where the new
                        // list still has it, so marking something read does
                        // not jump the selection somewhere else. Where nothing
                        // was chosen — at launch, after a filter change — the
                        // top is where it belongs.
                        let shown = revealing
                            .or(this.chosen)
                            .and_then(|id| row_for(&this.envelopes, id));
                        this.selected = shown.unwrap_or(0);
                        if let (Some(at), Some(_)) = (shown, revealing) {
                            this.chosen = this.envelopes.get(at).map(|e| e.id);
                            this.scroll_to_message(at, ScrollStrategy::Center);
                            // Asked for by name, so it is being read.
                            why = Showing::Chosen;
                        }
                        match rest {
                            Some(Rest::Marked) if all_marked => this.select_all_messages(cx),
                            Some(Rest::Last) => this.select(this.envelopes.len().saturating_sub(1), cx),
                            _ => {}
                        }
                        this.status = this.status_after_reload.take().unwrap_or_default();
                    }
                    Err(e) => {
                        this.replace_rows(MessageRows::default(), cx);
                        this.selected = 0;
                        this.status = trf("Query failed: {e}", &[("e", &e)]);
                    }
                }
                // `Landed`, and this is the line the whole distinction
                // exists for. A reload is the list changing underneath the
                // cursor — a background sync fetching mail, most often — and
                // the message that ends up under it was chosen by nobody.
                this.sync_open_message(why, cx);
                // What the rows should carry, worked out in the background
                // against a cache. Costs nothing at all when nothing is
                // installed, and nothing after the first pass over a page.
                this.decorate_messages(cx);
                let only_list = tab_opened && revealing.is_none() && had_open == this.open.is_some();
                match asked_is_search {
                    true => cx.notify_panes(OPEN_MESSAGE | panes::LIST),
                    false if only_list => cx.notify_panes(LIST_LANDED),
                    false => cx.notify(),
                }
                if this.reload_owed {
                    this.reload_when_written(cx);
                }
            })
            .ok();

            let (Some((host, extension)), Some(envelopes)) = (count_after, to_count) else { return };
            let counts = cx
                .background_executor()
                .spawn(async move { crate::extension_flow::count_filters(&host, &extension, &envelopes) })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.label_counts = counts;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Reads the rest of a list that is only its first page, because of `why`.
    pub(crate) fn want_rest(&mut self, why: Rest, cx: &mut Context<Self>) {
        if !self.paged {
            return;
        }
        let asked = self.rest.replace(why).is_some();
        // On its way already, and this is one more thing to do when it lands.
        if !asked {
            self.reload(cx);
        }
    }

    /// Called as rows are drawn: sends for the rest of the list once those on
    /// screen are near the end of its first page.
    pub(crate) fn watch_for_rest(&mut self, cx: &mut Context<Self>) {
        if !self.paged || self.rest.is_some() || self.rest_watched {
            return;
        }
        self.rest_watched = true;
        cx.spawn(async move |this, cx| {
            // Not by which row is drawn: a tab just opened first fills the
            // cells of where the last one was scrolled to. The list says where
            // it is after the frame.
            nsh_core::element::next_frame().await;
            nsh_core::element::next_frame().await;
            this.update(cx, |this, cx| {
                this.rest_watched = false;
                let rows = this.folds().shown(this.envelopes.len());
                let near = this.list_scroll.visible_range().is_some_and(|(_, last)| last + REST_AHEAD >= rows);
                if near && this.rest.is_none() {
                    this.want_rest(Rest::Rows, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn all_marked(&self) -> bool {
        !self.envelopes.is_empty() && self.marked.len() == self.envelopes.len()
    }

    pub fn selected_envelope(&self) -> Option<&Envelope> {
        self.envelopes.get(self.selected)
    }

    fn replace_rows(&mut self, rows: MessageRows, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.envelopes, rows);
        self.list_mark = None;
        self.paged = false;
        self.rows_changed();
        // Freeing the strings of an entire mailbox on the UI thread can
        // stall the first scroll after a search or background refresh.
        if old.len() > FIRST_PAGE {
            cx.background_executor().spawn(async move { drop(old) }).detach();
        }
    }

    fn rows_changed(&mut self) {
        self.ordered_marks.take();
        self.marked_summary.take();
        self.row_revision += 1;
    }

    pub(crate) fn ordered_marks(&self) -> &Arc<Vec<MessageId>> {
        self.ordered_marks.get_or_init(|| self.envelopes.ordered_marks(&self.marked))
    }

    /// The messages an action applies to.
    ///
    /// With nothing marked this is just the cursor's message, which is why
    /// every single-message action works unchanged.
    ///
    /// Nothing, while the rows are still those of the folder that was left:
    /// Delete pressed on the way into the Trash would have deleted the first
    /// message of the inbox, and for good.
    pub fn selection(&self) -> Vec<MessageId> {
        if self.rows_of != Some(self.listed_scope()) {
            return Vec::new();
        }
        if self.marked.is_empty() {
            return self.selected_envelope().map(|e| e.id).into_iter().collect();
        }
        // List order rather than set order, so a bulk move files things in the
        // order they appear rather than in whatever order the hash produced.
        self.ordered_marks().as_ref().clone()
    }

    /// Whether more than one row is marked.
    pub fn is_multi_select(&self) -> bool {
        self.marked.len() > 1
    }

    /// Whether a row should draw as selected.
    pub fn is_selected(&self, index: usize) -> bool {
        if self.marked.is_empty() {
            return index == self.selected;
        }
        self.envelopes.get(index).is_some_and(|e| self.marked.contains_key(&e.id))
    }

    /// Adds or removes one row from the marks — ⌘-click.
    pub fn toggle_mark(&mut self, index: usize, cx: &mut Context<Self>) {
        self.rows_changed();
        // The first ⌘-click has to capture the cursor's row too, or it would
        // silently drop the message that was already selected.
        if self.marked.is_empty()
            && let Some(current) = self.selected_envelope().map(|e| e.id)
        {
            Arc::make_mut(&mut self.marked).insert(current, self.selected);
        }

        if let Some(envelope) = self.envelopes.get(index) {
            let id = envelope.id;
            let marked = Arc::make_mut(&mut self.marked);
            if marked.remove(&id).is_none() {
                marked.insert(id, index);
            }
            self.selected = index;
            self.chosen = Some(id);
            self.anchor = Some(id);
        }
        self.sync_open_message(Showing::Chosen, cx);
        cx.notify();
    }

    /// Ticks one message, or takes its tick away.
    ///
    /// Unlike [`Self::toggle_mark`], the first tick is not joined by the
    /// message that is open: what is ticked is what was pressed, or a press
    /// of Delete would take one more than was asked for.
    pub(crate) fn tick(&mut self, id: MessageId, cx: &mut Context<Self>) {
        let Some(index) = self.envelopes.position_of(id) else { return };
        if !self.marked.is_empty() {
            self.toggle_mark(index, cx);
            return;
        }
        self.rows_changed();
        self.marked = Arc::new([(id, index)].into_iter().collect());
        self.selected = index;
        self.chosen = Some(id);
        self.anchor = Some(id);
        // Ticked, not chosen to be read, so it stays unread.
        self.sync_open_message(Showing::Landed, cx);
        cx.notify();
    }

    /// Marks everything between the anchor and `index` — shift-click and
    /// shift-arrow.
    pub fn extend_to(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.envelopes.is_empty() {
            return;
        }
        let index = index.min(self.envelopes.len() - 1);
        let anchor = self
            .anchor
            .and_then(|id| self.envelopes.position_of(id))
            .unwrap_or(self.selected)
            .min(self.envelopes.len() - 1);

        let (low, high) = if anchor <= index { (anchor, index) } else { (index, anchor) };
        // What is marked has to be on show: the next key may delete it.
        while let Some(at) = (low..=high).find(|&i| self.folds().group(i).is_some()) {
            self.unfold(at);
        }
        self.marked = if low == 0 && high + 1 == self.envelopes.len() {
            self.envelopes.all_marks()
        } else {
            Arc::new((low..=high).map(|i| (self.envelopes[i].id, i)).collect())
        };
        self.rows_changed();
        self.anchor = Some(self.envelopes[anchor].id);
        self.selected = index;
        self.chosen = self.envelopes.get(index).map(|e| e.id);
        self.scroll_to_message(index, ScrollStrategy::Top);

        self.sync_open_message(Showing::Chosen, cx);
        cx.notify();
    }

    pub fn select_all_messages(&mut self, cx: &mut Context<Self>) {
        self.want_rest(Rest::Marked, cx);
        let all = self.envelopes.all_marks();
        if Arc::ptr_eq(&self.marked, &all) {
            return;
        }
        self.rows_changed();
        self.marked = all;
        self.list_scroll.prioritize_visible();
        self.anchor = self.envelopes.get(0).map(|e| e.id);
        cx.notify_panes(OPEN_MESSAGE | panes::LIST);
    }

    /// Drops the marks, leaving the cursor where it is.
    pub fn clear_marks(&mut self) {
        if !self.marked.is_empty() {
            self.rows_changed();
            self.marked = Default::default();
        }
        self.anchor = None;
    }

    /// Makes the web view, once, on the frame after the first message list.
    ///
    /// Loads the body for whatever is selected, unless it is already open.
    /// Whether the reader should show the whole conversation.
    ///
    /// Either because `t` asked for it, or because the row that was opened
    /// *is* a conversation: clicking a row labelled "3" and being shown one
    /// message is the row lying about what it stands for.
    pub fn showing_thread(&self) -> bool {
        self.thread_view || self.selected_envelope().is_some_and(|e| e.conversation_size() > 1)
    }

    fn sync_open_message(&mut self, why: Showing, cx: &mut Context<Self>) {
        let Some(envelope) = self.selected_envelope().cloned() else {
            self.open = None;
            self.thread.clear();
            self.mark_read_task = None;
            return;
        };

        let showing_thread = self.showing_thread();
        let already_open = self.open.as_ref().is_some_and(|open| open.envelope.id == envelope.id);

        // A question about unsubscribing belongs to the message it was asked
        // on. One already under way carries on and reports in the status line.
        if self.unsubscribe.as_ref().is_some_and(|u| u.message != envelope.id) {
            self.unsubscribe = None;
        }

        if starts_reading(why, already_open) {
            self.schedule_mark_read(cx);
        }

        if already_open && !showing_thread {
            return;
        }
        if already_open && showing_thread && !self.thread.is_empty() {
            if why == Showing::Landed {
                self.follow_open_thread(envelope, cx);
            }
            return;
        }
        if self.loading == Some((envelope.id, showing_thread)) {
            return;
        }
        self.load_open_message(envelope, showing_thread, cx);
    }

    /// Reads the open conversation again if it is not made of the messages it
    /// was: an answer has come or gone since, here or somewhere else.
    fn follow_open_thread(&mut self, envelope: Envelope, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let shown: Vec<MessageId> = self.thread.iter().map(|m| m.envelope.id).collect();
        self.thread_task = Some(cx.spawn(async move |this, cx| {
            let asked = envelope.clone();
            let now = cx.background_executor().spawn(async move { store.thread(&asked) }).await;
            let Ok(now) = now else { return };
            // None is one that is on its way to another folder.
            if now.is_empty() || now.iter().map(|e| e.id).eq(shown.iter().copied()) {
                return;
            }
            this.update(cx, |this, cx| {
                let open = this.open.as_ref().is_some_and(|open| open.envelope.id == envelope.id);
                if open && this.loading.is_none() && this.selected_envelope().map(|e| e.id) == Some(envelope.id) {
                    this.load_open_message(envelope, true, cx);
                }
            })
            .ok();
        }));
    }

    fn load_open_message(&mut self, envelope: Envelope, showing_thread: bool, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let thread_view = showing_thread;
        let source = self.body_source;
        let message = envelope.id;

        // Whether the cursor is travelling. Replacing `body_task` cancels the
        // one it replaces, so a load that has not started yet never starts —
        // which is the point: holding backspace down the inbox should not read
        // and parse every message it passes over on the way.
        let moving = self.selection_moved_at.elapsed() < TRAVELLING;
        self.selection_moved_at = Instant::now();
        self.loading = Some((message, showing_thread));

        // The message before stays up while this one is read, which is a few
        // milliseconds and spares the reader a blink. A slow one is another
        // matter: that would be one message under another's row.
        self.overstay_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(OVERSTAY).await;
            this.update(cx, |this, cx| {
                let waiting = this.loading.is_some_and(|(id, _)| id == message);
                if waiting && this.open.as_ref().is_some_and(|open| open.envelope.id != message) {
                    this.open = None;
                    this.thread.clear();
                    cx.notify_panes(OPEN_MESSAGE);
                }
            })
            .ok();
        }));

        self.body_task = Some(cx.spawn(async move |this, cx| {
            if moving {
                cx.background_executor().timer(SETTLE).await;
            }
            let started = Instant::now();
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    // In conversation mode the reader shows every message in
                    // the thread, so fetch them in one hop rather than one
                    // round trip per message.
                    let envelopes = if thread_view {
                        store.thread(&envelope).unwrap_or_default()
                    } else {
                        Vec::new()
                    };

                    let body = store.body(envelope.id).unwrap_or_default().unwrap_or_default();
                    let files = store.stored_attachments(envelope.id).unwrap_or_default();
                    // Parsed here rather than on the other side of the await:
                    // this is the expensive half, and the main thread has a
                    // window to keep answering.
                    let primary = OpenMessage::new(envelope, body, source, files);

                    let others = envelopes
                        .into_iter()
                        .map(|e| {
                            let body = store.body(e.id).unwrap_or_default().unwrap_or_default();
                            let files = store.stored_attachments(e.id).unwrap_or_default();
                            OpenMessage::new(e, body, source, files)
                        })
                        .collect::<Vec<_>>();

                    (primary, others)
                })
                .await;
            let elapsed = started.elapsed();

            this.update(cx, |this, cx| {
                this.loading = None;
                // The selection can move while a body is loading, and an
                // early return above can leave an older load in flight: select
                // A, then B, then A again, and B's load would land on top of a
                // selection that has gone back to A. Only the message that is
                // selected right now may be shown.
                if this.selected_envelope().map(|e| e.id) != Some(message) {
                    return;
                }

                let (primary, others) = loaded;
                this.open = Some(primary);
                this.thread = others;
                let messages = this.thread.iter().map(|m| (m.envelope.id, !m.envelope.flags.is_seen()));
                if this.thread_folds.show(messages, this.thread_at.get()) {
                    this.reader_list_new.set(true);
                }
                this.load_open_priority(cx);

                // The preference can be toggled while a body is in flight, and
                // this one was parsed against the older answer.
                if this.body_source != source {
                    this.reparse_open_messages(cx);
                }

                this.perf.record_open(elapsed);
                this.look_up_list_unsubscribe(cx);

                // Permission is not the same as loading. The web view fetches
                // its own images once the sanitizer stops stripping them, but
                // the block renderer draws from what this has already
                // fetched — so with the preference on, opening a message has
                // to go and get them.
                let trusted = this
                    .open
                    .as_ref()
                    .and_then(|open| open.envelope.from.domain())
                    .is_some_and(|domain| this.images.trusts(Some(&domain)));
                if this.images.always() || trusted {
                    this.fetch_remote_images(false, cx);
                }

                cx.notify_panes(OPEN_MESSAGE);
            })
            .ok();
        }));
    }

    pub fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.envelopes.is_empty() {
            return;
        }
        let previous = self.selected_envelope().map(|e| e.id);
        self.selected = index.min(self.envelopes.len() - 1);
        self.chosen = self.selected_envelope().map(|e| e.id);
        self.revealing = None;
        // Somewhere else now than on the way to the end.
        if self.rest == Some(Rest::Last) {
            self.rest = Some(Rest::Rows);
        }
        self.thread_at.set(None);
        // Moving without a modifier collapses the selection: the alternative
        // is a set that silently outlives the intent that built it.
        let was_multi_select = self.is_multi_select();
        // Even one mark can be on a row that is neither the old cursor nor
        // the new one, and that row has to be drawn again too.
        let had_marks = !self.marked.is_empty();
        self.clear_marks();
        self.scroll_to_message(self.selected, ScrollStrategy::Top);
        self.sync_open_message(Showing::Chosen, cx);
        // Collapsing onto the message that was already open: it was never
        // put on the fuse while other rows were marked, so start it now.
        if was_multi_select && self.mark_read_task.is_none() {
            self.schedule_mark_read(cx);
        }
        if had_marks {
            cx.notify();
        } else {
            // The row left and the row arrived at, and what shows the message.
            cx.touch_rows([previous, self.chosen].into_iter().flatten().map(|id| id.0 as u64));
            cx.notify_panes(OPEN_MESSAGE);
        }
    }

    pub fn select_mailbox(&mut self, id: MailboxId, cx: &mut Context<Self>) {
        // Reached from the palette or ctrl-n as well as from the row, and
        // those two can land on a folder that is folded out of sight. The
        // sidebar has to show you where you now are.
        self.reveal_mailbox(id, cx);
        self.select_scope(Scope::Mailbox(id), cx);
    }

    /// Puts a dragged account where another one is.
    ///
    /// The whole arrangement is written down, not just the account that
    /// moved: the order has to survive accounts being added and removed, and
    /// a note saying "this one goes third" would be undefined the moment
    /// another arrived.
    pub fn reorder_account(&mut self, dragged: &DraggedAccount, onto: &str, cx: &mut Context<Self>) {
        if dragged.email.as_ref() == onto {
            return;
        }

        let current: Vec<String> =
            self.sorted_accounts().into_iter().map(|a| a.email.clone()).collect();
        let arranged = crate::sidebar::reorder(&current, &dragged.email, onto);
        if arranged == current {
            return;
        }

        self.settings.sidebar.set_account_order(arranged);
        self.persist_settings(cx);
        cx.notify();
    }

    /// Whether a sync is inside this folder right now.
    ///
    /// Matched on the address and the server path because that is all the
    /// progress callback knows: it runs on a background thread with no row
    /// ids to hand, and the sidebar is the only place that has them.
    pub(crate) fn syncing_folder(&self, email: &str, path: &str) -> bool {
        folder_is_syncing(&self.syncing_folders, email, Some(path))
    }

    /// Whether a sync is inside any of an account's folders.
    pub(crate) fn syncing_account(&self, email: &str) -> bool {
        folder_is_syncing(&self.syncing_folders, email, None)
    }

    /// The accounts in the order the sidebar draws them.
    pub fn sorted_accounts(&self) -> Vec<&Account> {
        arrange_accounts(&self.accounts, self.settings.sidebar.account_order())
    }

    /// Switches the mail to a different scope: one folder, one account, or
    /// everything.
    pub fn select_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        // Another mailbox opens on all its mail. Priority is a look at the
        // one in front of you, turned on there with `p` if it is wanted;
        // Unread and Flagged, which are about the mail rather than about you,
        // carry over.
        if self.filter == Filter::Priority && self.scope != scope {
            self.filter = Filter::All;
        }
        if self.scope != scope {
            self.inbox_tab = InboxTab::Primary;
        }
        self.scope = scope;
        self.label_filter = None;
        self.label_counts.clear();
        self.selected = 0;
        self.chosen = None;
        self.revealing = None;
        self.thread_at.set(None);
        self.clear_marks();
        self.open = None;
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        if scope == Scope::Drafts {
            // The messages make way at once, not when a query comes back with
            // nothing: the drafts are drawn where they were.
            self.replace_rows(Vec::new().into(), cx);
            self.refresh_drafts(cx);
        }
        self.reload(cx);
        self.load_follow_ups(cx);
    }

    /// Applies a flag change locally and writes it through to the store.
    ///
    /// The in-memory envelope is updated first so the row repaints on this
    /// frame; the write is the slow part and nobody should wait for it.
    /// Sets the flags on a row and on every message it stands for.
    ///
    /// `id` is the row; `ids` is what the row means. They are the same thing
    /// for a single message and differ for a conversation, and keeping them
    /// as two arguments is what stops the list update and the store write
    /// from disagreeing about which.
    ///
    /// The change is said as the bits to turn on and off, never as a whole
    /// set: each message in a conversation keeps its own other flags.
    pub(crate) fn update_flags(
        &mut self,
        id: MessageId,
        ids: &[MessageId],
        set: u32,
        clear: u32,
        cx: &mut Context<Self>,
    ) {
        self.change_row_flags(id, set, clear);
        self.persist_flags(ids.to_vec(), set, clear, cx);
        cx.touch_rows([id.0 as u64]);
    }

    fn change_row_flags(&mut self, id: MessageId, set: u32, clear: u32) {
        let change = |flags: Flags| Flags((flags.0 | set) & !clear);
        let seen_changes = (set | clear) & Flags::SEEN != 0;
        let tab = self.open_tab();
        if let Some(envelope) = self.envelopes.by_id_mut(id) {
            self.recheck.insert(envelope.thread_id);
            let was = unread_in(envelope);
            let flags = change(envelope.flags);
            envelope.flags = flags;
            // The row's own summary of the conversation has to move with it,
            // or a thread just marked read still draws as unread.
            if seen_changes && let Some(group) = envelope.group.as_mut() {
                group.unread = match flags.is_seen() {
                    true => 0,
                    false => group.ids.len() as u32,
                };
            }
            let now = unread_in(envelope);
            let folder = envelope.mailbox_id;
            if now != was && let Some(folder) = self.mailboxes.iter_mut().find(|m| m.id == folder) {
                folder.unread = (folder.unread + now).saturating_sub(was);
                folder.count_in_tab(tab, |tab| tab.unread = (tab.unread + now).saturating_sub(was));
                let (now, was) = (u32::from(now > 0), u32::from(was > 0));
                folder.count_threads(tab, |threads| (threads + now).saturating_sub(was));
            }
        }
        if let Some(open) = self.open.as_mut().filter(|o| o.envelope.id == id) {
            open.envelope.flags = change(open.envelope.flags);
        }
        // Its card in the conversation is a copy of its own.
        if let Some(card) = self.thread.iter_mut().find(|m| m.envelope.id == id) {
            card.envelope.flags = change(card.envelope.flags);
        }
    }

    /// One job and one folder refresh, even for Select All. Only a small
    /// selection needs individual stamps; a large one redraws the live cells.
    fn change_selected_flags(&mut self, set: u32, clear: u32, cx: &mut Context<Self>) -> usize {
        let selection = self.selection();
        if selection.is_empty() {
            return 0;
        }
        let mut ids = Vec::with_capacity(selection.len());
        for &id in &selection {
            if let Some(group) = self.envelopes.by_id(id).and_then(|e| e.group.as_ref())
                && !group.ids.is_empty()
            {
                ids.extend_from_slice(&group.ids);
            } else {
                ids.push(id);
            }
            self.change_row_flags(id, set, clear);
        }
        self.persist_flags(ids, set, clear, cx);
        if selection.len() > self.perf.visible_rows {
            self.row_revision += 1;
            cx.notify_panes(panes::LIST);
        } else {
            cx.touch_rows(selection.iter().map(|id| id.0 as u64));
        }
        selection.len()
    }

    fn persist_flags(&mut self, ids: Vec<MessageId>, set: u32, clear: u32, cx: &mut Context<Self>) {
        self.write_begins();
        self.counts_changed(cx);
        let store = self.store.clone();
        // After the write, so the unread count in the sidebar agrees with the
        // row that just changed rather than lagging one action behind.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    // Bound the time the writer holds the store lock.
                    for chunk in ids.chunks(256) {
                        if let Err(e) = store.change_flags_batch(chunk, set, clear) {
                            log::error!("failed to persist flags for {} messages: {e}", chunk.len());
                        }
                    }
                })
                .await;

            this.update(cx, |this, cx| this.write_ended(cx)).ok();
        })
        .detach();

        self.schedule_push(cx);
        cx.notify_panes(OPEN_MESSAGE);
    }

    /// Removes rows from the list without a full reload, keeping the cursor
    /// near where it was.
    ///
    /// The cursor is placed by *position* rather than kept on its message:
    /// after archiving what you were looking at, the next message is where
    /// attention already is.
    ///
    /// Returns the rows, unless there are more than a page of them: what puts
    /// those back is reading the list again.
    fn remove_messages(
        &mut self,
        ids: &[MessageId],
        land: Landing,
        cx: &mut Context<Self>,
    ) -> Vec<Envelope> {
        if ids.is_empty() {
            return Vec::new();
        }
        // A full selection shares the row index. Release that reference
        // before compacting so a delete does not copy the whole map.
        let reading = self.selected_envelope().map(|e| e.id);
        let all = Arc::ptr_eq(&self.marked, &self.envelopes.all_marks());
        if all {
            self.marked = Default::default();
        }
        let removed = self.envelopes.remove(ids);
        if all {
            self.marked = self.envelopes.all_marks();
        }
        let Some((first_removed, mut removed)) = removed else { return Vec::new() };
        self.recheck.extend(removed.iter().take(FIRST_PAGE).map(|row| row.thread_id));
        if removed.len() > FIRST_PAGE {
            self.list_mark = None;
            let many = std::mem::take(&mut removed);
            cx.background_executor().spawn(async move { drop(many) }).detach();
        }
        self.rows_changed();
        if !all {
            let marks = Arc::make_mut(&mut self.marked);
            for id in ids {
                marks.remove(id);
            }
        }
        self.anchor = None;

        // Another row went — by its own buttons, or dragged away — and the
        // message being read has only moved up. It stays open where it is.
        if let Some(index) = reading.and_then(|id| self.envelopes.position_of(id)) {
            self.selected = index;
            cx.notify();
            return removed;
        }

        self.selected = cursor_after_removal(first_removed, self.envelopes.len(), land);
        self.chosen = self.selected_envelope().map(|e| e.id);
        // The cursor moved, so the list follows it — the same rule as an
        // arrow key, and for the same reason. Deleting a run of messages
        // walks the cursor backwards a row at a time, and without this it
        // walks straight off the top of the viewport and keeps going: you are
        // then deleting mail you cannot see, from a list that looks still.
        self.scroll_to_message(self.selected, ScrollStrategy::Top);
        self.open = None;
        // `Landed`. Archiving a message moves the cursor onto the next one,
        // which is a message the filing chose rather than the reader did.
        self.sync_open_message(Showing::Landed, cx);
        cx.notify();
        removed
    }

    // ---- action handlers ----

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        // While the palette is open the same keys walk its list instead, so
        // arrow keys never move two cursors at once.
        if self.move_palette_selection(1, cx) || self.step_draft(1, cx) {
            return;
        }
        self.select(self.step(true), cx);
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        if self.move_palette_selection(-1, cx) || self.step_draft(-1, cx) {
            return;
        }
        self.select(self.step(false), cx);
    }

    /// Moves the palette cursor. Returns whether the palette consumed the key.
    fn move_palette_selection(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let count = self.palette_row_count();
        let Some(palette) = self.palette.as_mut() else { return false };

        if count > 0 {
            let next = (palette.selected as isize + delta).rem_euclid(count as isize);
            palette.selected = next as usize;
        }
        cx.notify();
        true
    }

    /// How many rows the palette is showing, whichever list it is showing.
    fn palette_row_count(&self) -> usize {
        let Some(palette) = self.palette.as_ref() else { return 0 };
        let all = match palette.mode {
            PaletteMode::Commands => {
                crate::palette::matching_in(self.palette_commands(), &palette.filter).len()
            }
            PaletteMode::Folders => {
                crate::palette::matching_folders(&self.move_destinations(), &palette.filter).len()
            }
        };
        all.min(crate::palette::VISIBLE)
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder_prompt.is_some() {
            self.confirm_folder_prompt(cx);
            return;
        }

        let Some(palette) = self.palette.as_ref() else {
            self.open_selected(cx);
            return;
        };

        let chosen = match palette.mode {
            PaletteMode::Commands => {
                crate::palette::matching_in(self.palette_commands(), &palette.filter)
                    .into_iter()
                    .nth(palette.selected)
                    .map(|(command, _)| Chosen::Command(command.action))
            }
            PaletteMode::Folders => {
                crate::palette::matching_folders(&self.move_destinations(), &palette.filter)
                    .into_iter()
                    .nth(palette.selected)
                    .map(|(folder, _)| Chosen::Folder(folder.id))
            }
        };

        self.palette = None;
        window.focus(&self.list_focus);

        match chosen {
            // Dispatching rather than calling keeps one path from intent to
            // behaviour, whether it was typed, clicked or picked here.
            Some(Chosen::Command(action)) => window.dispatch_action(action, cx),
            Some(Chosen::Folder(target)) => self.move_selection_to(target, cx),
            None => {}
        }
        cx.notify();
    }

    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| input.clear(cx));
        window.focus(&self.list_focus);
        cx.notify();
    }

    /// Reports how much disk the local store occupies. Wired to the status
    /// bar, because "where did my mail go" deserves an answer.
    pub fn report_store_size(&mut self, cx: &mut Context<Self>) {
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let measured = cx
                .background_executor()
                .spawn(async move { (store.size_on_disk(), store.message_count()) })
                .await;

            this.update(cx, |this, cx| {
                if let (Ok(bytes), Ok(count)) = measured {
                    this.status = trf(
                        "{count} messages in {size}",
                        &[
                            ("count", &crate::i18n::grouped(count as usize)),
                            ("size", &peakmail_core::format_size(bytes.min(u32::MAX as u64) as u32)),
                        ],
                    );
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select(0, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.to_last(cx);
    }

    pub(crate) fn to_last(&mut self, cx: &mut Context<Self>) {
        if self.paged {
            self.want_rest(Rest::Last, cx);
            return;
        }
        self.select(self.envelopes.len().saturating_sub(1), cx);
    }

    fn page_down(&mut self, _: &PageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected + self.perf.visible_rows.max(1), cx);
    }

    fn page_up(&mut self, _: &PageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.saturating_sub(self.perf.visible_rows.max(1)), cx);
    }

    fn open_message(&mut self, _: &OpenSelected, _: &mut Window, cx: &mut Context<Self>) {
        if self.open_draft_at_cursor(cx) {
            return;
        }
        self.open_selected(cx);
    }

    /// Opens whatever is selected and marks it read. Reached from `enter`, a
    /// click on a row, and the command palette.
    pub fn open_selected(&mut self, cx: &mut Context<Self>) {
        // Reading is what `sync_open_message` starts the clock on. Nothing is
        // marked here: pressing enter and archiving a second later should
        // leave the message unread, the same as cursoring past it.
        self.sync_open_message(Showing::Chosen, cx);
    }

    /// Starts the clock on the open message being read.
    ///
    /// Not marked on arrival, which is what it used to do: holding `j` down a
    /// list marks twenty messages read on the way past, and an unread count
    /// that empties because you scrolled is a count that has stopped meaning
    /// anything. [`MARK_READ_AFTER`] is long enough to be a glance rather than
    /// a scroll.
    ///
    /// Only ever reached for a message somebody moved to — see [`Showing`].
    /// Mail that arrives under a stationary cursor is shown and left unread,
    /// however long the app sits there with it on screen.
    ///
    /// The task is replaced whenever the reader changes message, and dropping
    /// a task cancels it — so moving on before the deadline is the whole of
    /// "changed my mind".
    fn schedule_mark_read(&mut self, cx: &mut Context<Self>) {
        let Some(envelope) = self.selected_envelope() else {
            self.mark_read_task = None;
            return;
        };
        // Already read, by hand or by having been read before — or one of
        // several rows marked, which is a selection being gathered for a
        // bulk action, not a message being read. Nothing to wait for.
        if !envelope.any_unread() || self.is_multi_select() {
            self.mark_read_task = None;
            return;
        }

        let id = envelope.id;
        self.mark_read_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MARK_READ_AFTER).await;

            this.update(cx, |this, cx| {
                // Half a second is a long time in a mailbox. The selection
                // may have moved, the message may have been marked read by
                // hand, or the list may have reloaded under it — and in each
                // case this has nothing left to say.
                let Some(current) = this.selected_envelope().cloned() else { return };
                if current.id != id || !current.any_unread() || this.is_multi_select() {
                    return;
                }

                // A conversation is read as a whole: the reader shows every
                // message in the thread, so leaving the older ones unread
                // would be a count for mail that is on screen.
                let ids = current.message_ids();
                this.update_flags(current.id, &ids, Flags::SEEN, 0, cx);
            })
            .ok();
        }));
    }

    fn toggle_read(&mut self, _: &ToggleRead, _: &mut Window, cx: &mut Context<Self>) {
        // Inverted from what the row *shows*, not from the flags on the
        // message the row happens to be headed by. A conversation draws as
        // unread when any message in it is, so a thread whose newest reply
        // has been read but whose older ones have not would otherwise read
        // "unread" on screen and be marked unread again by this — the one
        // press that visibly does nothing.
        let Some(current) = self.selected_envelope() else { return };
        self.set_read_on_selection(current.any_unread(), cx);
    }

    fn mark_read(&mut self, _: &MarkRead, _: &mut Window, cx: &mut Context<Self>) {
        self.set_read_on_selection(true, cx);
    }

    fn mark_unread(&mut self, _: &MarkUnread, _: &mut Window, cx: &mut Context<Self>) {
        self.set_read_on_selection(false, cx);
    }

    /// Sets read or unread across the selection, rather than flipping each.
    ///
    /// Set rather than toggle, because a toggle over a mixed selection has no
    /// good answer: whatever it does, half the rows go the way you did not
    /// mean. "Mark these read" is unambiguous however they started.
    fn set_read_on_selection(&mut self, read: bool, cx: &mut Context<Self>) {
        // The message being looked at is on a two-second fuse to be marked
        // read. Saying so by hand — in either direction — is the answer, so
        // the fuse goes out. Without this, marking something unread and
        // watching it turn itself back read a second later is the whole
        // feature undoing itself in front of you.
        self.mark_read_task = None;

        let (set, clear) = if read { (Flags::SEEN, 0) } else { (0, Flags::SEEN) };
        let count = self.change_selected_flags(set, clear, cx);

        self.status = match (read, count) {
            (_, 0) => return,
            (true, 1) => tr("Marked read").into(),
            (false, 1) => tr("Marked unread").into(),
            (true, n) => trf("Marked {n} read", &[("n", &n)]),
            (false, n) => trf("Marked {n} unread", &[("n", &n)]),
        };
        cx.notify_panes(panes::COMMAND | panes::STATUS | panes::OVERLAY);
    }

    /// Flips one flag over everything selected.
    ///
    /// The cursor's message decides the direction, so a mixed selection all
    /// ends up the same rather than each message inverting independently —
    /// pressing `u` on ten messages should mean one thing, not ten.
    fn toggle_flag_across_selection(&mut self, bit: u32, cx: &mut Context<Self>) {
        let Some(current) = self.selected_envelope() else { return };
        let target = !current.flags.has(bit);

        let (set, clear) = if target { (bit, 0) } else { (0, bit) };
        self.change_selected_flags(set, clear, cx);
    }

    fn toggle_flag(&mut self, _: &ToggleFlag, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_flag_on_selected(cx);
    }

    /// The flag on a card of a conversation: that message's, where it is not
    /// the one the row stands for.
    pub(crate) fn toggle_flag_on_card(&mut self, id: MessageId, cx: &mut Context<Self>) {
        let selected = self.selected_envelope().is_none_or(|e| e.id == id);
        let card = self.thread.iter().find(|m| m.envelope.id == id);
        let Some(card) = card.filter(|_| !selected) else {
            return self.toggle_flag_on_selected(cx);
        };
        let (set, clear) = match card.envelope.flags.is_flagged() {
            true => (0, Flags::FLAGGED),
            false => (Flags::FLAGGED, 0),
        };
        self.update_flags(id, &[id], set, clear, cx);
        cx.notify_panes(OPEN_MESSAGE);
    }

    pub fn toggle_flag_on_selected(&mut self, cx: &mut Context<Self>) {
        self.toggle_flag_across_selection(Flags::FLAGGED, cx);
    }

    /// Opens the menu for the selection at the row that was right-clicked,
    /// which becomes the selection unless it is part of it.
    pub(crate) fn open_message_menu(
        &mut self,
        index: usize,
        at: crate::ui::Position,
        cx: &mut Context<Self>,
    ) {
        if !self.is_selected(index) {
            self.select(index, cx);
        }
        self.open_folder_menu(crate::folder_menu::MenuTarget::Messages, at, cx);
    }

    /// Does what a button on a message's row says, to that row alone and
    /// leaving the selection where it is.
    pub(crate) fn use_row_tool(
        &mut self,
        tool: crate::message_list::RowTool,
        id: MessageId,
        cx: &mut Context<Self>,
    ) {
        use crate::message_list::RowTool;
        let Some(envelope) = self.envelopes.by_id(id) else { return };
        let (role, verb) = match tool {
            RowTool::Flag => {
                let ids = envelope.message_ids();
                let (set, clear) = match envelope.flags.is_flagged() {
                    true => (0, Flags::FLAGGED),
                    false => (Flags::FLAGGED, 0),
                };
                self.update_flags(id, &ids, set, clear, cx);
                return;
            }
            RowTool::Archive => (MailboxRole::Archive, tr("Archived")),
            RowTool::Delete => (MailboxRole::Trash, tr("Moved to Trash \u{2014}")),
        };
        let account = envelope.account_id;
        match self.mailboxes.iter().find(|m| m.account_id == account && m.role == role) {
            Some(target) => {
                let target = target.id;
                self.apply_moves(vec![(id, target)], verb, Landing::Replacement, cx);
            }
            None => self.say(trf("No {role} folder for that account", &[("role", &role.as_str())]), cx),
        }
    }

    /// Whether a message is filed as spam, and can only be said not to be.
    pub(crate) fn is_in_junk(&self, envelope: &Envelope) -> bool {
        self.mailboxes.iter().any(|m| m.id == envelope.mailbox_id && m.role == MailboxRole::Junk)
    }

    fn archive(&mut self, _: &Archive, _: &mut Window, cx: &mut Context<Self>) {
        self.file_selection(MailboxRole::Archive, tr("Archived"), Landing::Replacement, cx);
    }

    fn mark_as_spam(&mut self, _: &MarkAsSpam, _: &mut Window, cx: &mut Context<Self>) {
        self.file_selection(MailboxRole::Junk, tr("Marked as spam \u{2014}"), Landing::Replacement, cx);
    }

    /// The inverse, which is the one that has to exist: a client that can only
    /// mark spam is a client whose mistakes are permanent.
    fn not_spam(&mut self, _: &NotSpam, _: &mut Window, cx: &mut Context<Self>) {
        self.file_selection(MailboxRole::Inbox, tr("Moved to Inbox \u{2014}"), Landing::Replacement, cx);
    }

    /// Opens the palette as a folder picker for the selection.
    fn move_to_folder(&mut self, _: &MoveToFolder, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection().is_empty() {
            self.say(tr("Select a message first"), cx);
            return;
        }
        if self.move_destinations().is_empty() {
            // Said here rather than as an empty picker: the reason is almost
            // always a selection spanning two accounts, and mail cannot cross
            // accounts.
            self.say(tr("Nowhere to move these \u{2014} a selection cannot span accounts"), cx);
            return;
        }

        self.palette = Some(crate::palette::PaletteState::folders(window, cx));
        cx.notify();
    }

    /// The folders the current selection could be filed into.
    pub(crate) fn move_destinations(&self) -> Vec<Destination> {
        move_destinations(&self.mailboxes, &self.envelopes, &self.selection(), &self.accounts)
    }

    /// Files the selection into one specific folder, from the picker.
    pub(crate) fn move_selection_to(&mut self, target: MailboxId, cx: &mut Context<Self>) {
        let Some(destination) = self.mailboxes.iter().find(|m| m.id == target).cloned() else {
            return;
        };

        let moves: Vec<(MessageId, MailboxId)> = self
            .selection()
            .into_iter()
            .filter(|id| {
                self.envelopes.by_id(*id).is_some_and(|e| e.account_id == destination.account_id)
            })
            .map(|id| (id, target))
            .collect();

        self.apply_moves(
            moves,
            &trf("Moved to {name} \u{2014}", &[("name", &destination.name)]),
            Landing::Replacement,
            cx,
        );
    }

    /// Moves everything selected into a role's mailbox.
    ///
    /// The destination is resolved per message, within that message's own
    /// account, so a bulk archive from the unified view does not file work
    /// mail into a personal folder.
    fn file_selection(
        &mut self,
        role: MailboxRole,
        verb: &str,
        land: Landing,
        cx: &mut Context<Self>,
    ) {
        let selection = self.selection();
        if selection.is_empty() {
            return;
        }

        let mut moves: Vec<(MessageId, MailboxId)> = Vec::with_capacity(selection.len());
        let mut missing = 0usize;

        for id in &selection {
            let Some(envelope) = self.envelopes.by_id(*id) else { continue };
            let target = self
                .mailboxes
                .iter()
                .find(|m| m.account_id == envelope.account_id && m.role == role)
                .map(|m| m.id);

            match target {
                Some(target) => moves.push((*id, target)),
                None => missing += 1,
            }
        }

        if moves.is_empty() && missing > 0 {
            // Where it can be seen: the status bar starts hidden, and a key
            // that does nothing and says nothing looks broken.
            self.say(trf("No {role} folder for that account", &[("role", &role.as_str())]), cx);
            return;
        }

        self.apply_moves(moves, verb, land, cx);
    }

    /// Applies resolved moves: updates the list, records the undo, writes to
    /// the store, and says what happened.
    ///
    /// Messages already in the destination are dropped rather than moved — a
    /// no-op that still costs the row its place in the list.
    pub(crate) fn apply_moves(
        &mut self,
        moves: Vec<(MessageId, MailboxId)>,
        verb: &str,
        land: Landing,
        cx: &mut Context<Self>,
    ) {
        let mut pending: Vec<(MessageId, MailboxId)> = Vec::with_capacity(moves.len());
        // What the store is told, as opposed to what the list is told. A row
        // standing for a conversation moves every message in it; the list
        // still treats the row as one thing.
        let mut writes: Vec<(MessageId, MailboxId)> = Vec::with_capacity(moves.len());
        // Where each message came from, so the move can be taken back.
        let mut origins: Vec<(MessageId, MailboxId)> = Vec::with_capacity(moves.len());
        let mut counted: Vec<Counted> = Vec::with_capacity(moves.len());
        // Rows this view no longer holds.
        let mut leaving: Vec<MessageId> = Vec::new();
        let mut staying: Vec<(usize, MailboxId)> = Vec::new();
        let mut last_subject = String::new();
        let search = self.search();
        let tab = self.open_tab();
        let listed = self.listed_scope();
        let asked = moves.first().map(|&(_, target)| target);

        for (id, target) in moves {
            let Some(index) = self.envelopes.position_of(id) else { continue };
            let envelope = &self.envelopes[index];
            // Every message of a conversation has a folder of its own to go
            // back to, and one already where it is going stays put.
            let members = envelope.message_ids();
            if members.len() == 1 && envelope.mailbox_id == target {
                continue;
            }
            let before = writes.len();
            // Which of a conversation's messages are the unread ones is not
            // known here, and makes a difference only if some stay behind.
            let mut unread = unread_in(envelope);
            let mut waiting = unread > 0;
            // Asked of the store only where they can be in several folders.
            // Mail being synced holds it, and this is the thread that draws.
            let together = members.len() == 1
                || search.is_none() && matches!(listed, Scope::Mailbox(_));
            for member in &members {
                let home = match together {
                    true => envelope.mailbox_id,
                    false => match self.home_of(*member) {
                        Ok(Some(home)) => home,
                        Ok(None) => continue,
                        Err(e) => {
                            log::warn!("no folder known for {member}: {e}");
                            envelope.mailbox_id
                        }
                    },
                };
                // One conversation can hold mail from two accounts, and each
                // message is filed in its own.
                let Some(target) = own_folder(&self.mailboxes, home, target) else { continue };
                if home != target
                    && (members.len() == 1 || goes_along(&self.mailboxes, home, target))
                {
                    counted.push(Counted { from: home, to: target, unread: unread > 0, waiting, tab });
                    unread = unread.saturating_sub(1);
                    waiting = false;
                    origins.push((*member, home));
                    writes.push((*member, target));
                }
            }
            if writes.len() == before {
                continue;
            }
            last_subject = envelope.subject.clone();
            pending.push((id, target));

            if scope_holds(listed, search.as_ref(), &self.mailboxes, target) {
                staying.push((index, target));
            } else {
                leaving.push(id);
            }
        }

        if pending.is_empty() {
            let folder = asked.and_then(|id| self.mailboxes.iter().find(|m| m.id == id));
            match folder.map(|m| m.name.clone()) {
                Some(name) => self.say(trf("Nothing here to move to {name}", &[("name", &name)]), cx),
                None => self.status.clear(),
            }
            cx.notify();
            return;
        }

        let moved = pending.len();

        // Filing inside a search of All Mail moves a message between folders
        // without taking it out of what the search covers, so the row stays
        // and only its folder changes. Dropping it would be a lie the next
        // reload corrects.
        for (index, target) in staying {
            self.envelopes.set_mailbox(index, target);
            self.recheck.insert(self.envelopes[index].thread_id);
        }
        let listing = self.landed_query.clone();
        let rows = self.remove_messages(&leaving, land, cx);
        let taken = listing.filter(|_| !rows.is_empty()).map(|listing| (listing, rows));
        self.count(&counted, cx);
        self.write_begins();

        let store = self.store.clone();
        // The counts are refreshed *after* the writes, not alongside them.
        // Reading them first is reading the store as it was a moment ago: the
        // row leaves the list and the sidebar goes on claiming the folder
        // still holds it, until something unrelated happens to reload.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    for (id, target) in writes {
                        if let Err(e) = store.move_message(id, target) {
                            log::error!("failed to move {id}: {e}");
                        }
                    }
                })
                .await;

            this.update(cx, |this, cx| this.write_ended(cx)).ok();
        })
        .detach();

        self.schedule_push(cx);
        let summary = summarize(&last_subject, moved);
        self.status = format!("{verb} {summary}");
        self.push_undo(Undoable { summary, moves: origins, counted, taken });
        self.raise_toast(self.status.clone(), true, cx);
        cx.notify();
    }

    fn home_of(&self, message: MessageId) -> anyhow::Result<Option<MailboxId>> {
        self.list_reader
            .as_ref()
            .and_then(|reader| reader.mailbox_of(message))
            .unwrap_or_else(|| self.store.mailbox_of(message))
    }

    /// The drop half of drag and drop: messages onto a folder in the sidebar.
    ///
    /// Mail cannot cross accounts. IMAP has no move between servers, and
    /// pretending otherwise would mean uploading a copy under a different
    /// identity, which is not what dragging a row looks like it does.
    pub fn drop_on_mailbox(
        &mut self,
        dragged: &DraggedMessages,
        target: MailboxId,
        cx: &mut Context<Self>,
    ) {
        let Some(destination) = self.mailboxes.iter().find(|m| m.id == target) else { return };
        let account = destination.account_id;
        let name = destination.name.clone();

        let mut moves = Vec::with_capacity(dragged.ids.len());
        let mut foreign = 0usize;
        for id in dragged.ids.iter() {
            let Some(envelope) = self.envelopes.by_id(*id) else { continue };
            if envelope.account_id == account {
                moves.push((*id, target));
            } else {
                foreign += 1;
            }
        }

        if moves.is_empty() {
            if foreign > 0 {
                self.say(tr("Mail cannot move between accounts"), cx);
            }
            return;
        }

        self.apply_moves(moves, &trf("Moved to {name} \u{2014}", &[("name", &name)]), Landing::Replacement, cx);
        if foreign > 0 {
            self.status.push(' ');
            self.status.push_str(&trf(
                "({foreign} from another account stayed put)",
                &[("foreign", &foreign)],
            ));
        }
    }

    /// What dragging a given row carries.
    ///
    /// Dragging a row that is part of the selection takes the whole selection;
    /// dragging one outside it takes just that row, which is what the pointer
    /// is pointing at.
    pub fn drag_payload(&self, index: usize) -> Option<DraggedMessages> {
        let envelope = self.envelopes.get(index)?;
        if self.is_multi_select() && self.marked.contains_key(&envelope.id) {
            let selected = self.ordered_marks();
            if selected.len() > 1 {
                return Some(DraggedMessages {
                    ids: selected.clone(),
                    label: trn(selected.len(), "{n} message", "{n} messages").into(),
                });
            }
        }
        Some(DraggedMessages {
            ids: Arc::new(vec![envelope.id]),
            label: truncate(&envelope.subject, 32).into(),
        })
    }

    /// Sets a status line that survives the reload that follows it.
    ///
    /// [`Workspace::reload`] clears the status when it lands, which would
    /// otherwise swallow anything said just before a re-query.
    pub(crate) fn set_sticky_status(&mut self, text: String) {
        self.status = text.clone();
        self.status_after_reload = Some(text);
    }

    /// Records a move that can be taken back, dropping the oldest once the
    /// stack is full.
    fn push_undo(&mut self, entry: Undoable) {
        self.undo_stack.push(entry);
        if self.undo_stack.len() > UNDO_DEPTH {
            self.undo_stack.remove(0);
        }
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        self.undo_last_move(cx);
    }

    /// Puts the most recent archive, trash or move back where it came from.
    pub fn undo_last_move(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.undo_stack.pop() else {
            self.say(tr("Nothing to undo"), cx);
            return;
        };

        let said = trf("Put {what} back", &[("what", &entry.summary)]);
        self.set_sticky_status(said.clone());
        self.raise_toast(said, false, cx);
        self.show_undone(&entry.moves, entry.taken, cx);
        let back: Vec<Counted> = entry
            .counted
            .iter()
            .map(|&Counted { from, to, unread, waiting, tab }| Counted { from: to, to: from, unread, waiting, tab })
            .collect();
        self.count(&back, cx);
        self.write_begins();
        cx.notify();

        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            // The moves have to finish before the re-query runs, or the list
            // gets rebuilt from rows that have not moved yet.
            cx.background_executor()
                .spawn(async move {
                    for (id, home) in entry.moves {
                        if let Err(e) = store.move_message(id, home) {
                            log::error!("failed to undo the move of {id}: {e}");
                        }
                    }
                })
                .await;

            this.update(cx, |this, cx| {
                // Where the messages belong now depends on which folder you
                // are standing in: what was shown is a good guess, and this is
                // the answer.
                this.reload_owed = true;
                this.write_ended(cx);
                this.schedule_push(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Shows a move as taken back before it is: rows this list lost return to
    /// it, and those that only came to it with the move go.
    fn show_undone(
        &mut self,
        moves: &[(MessageId, MailboxId)],
        taken: Option<(Listing, Vec<Envelope>)>,
        cx: &mut Context<Self>,
    ) {
        let search = self.search();
        let listed = self.listed_scope();
        let mut leaving = Vec::new();
        for &(id, home) in moves {
            if let Some(row) = self.envelopes.by_id_mut(id) {
                row.mailbox_id = home;
                self.recheck.insert(row.thread_id);
                if !scope_holds(listed, search.as_ref(), &self.mailboxes, home) {
                    leaving.push(id);
                }
            }
        }
        self.remove_messages(&leaving, Landing::Replacement, cx);

        let now = (listed, self.query(), self.settings.messages.conversations);
        let Some((listing, rows)) = taken else { return };
        if listing != now || self.landed_query.as_ref() != Some(&now) {
            return;
        }
        self.recheck.extend(rows.iter().map(|row| row.thread_id));
        self.envelopes.put_back(rows);
        self.rows_changed();
        self.selected = self.chosen.and_then(|id| row_for(&self.envelopes, id)).unwrap_or(0);
        self.sync_open_message(Showing::Landed, cx);
    }

    fn delete_message(&mut self, _: &DeleteMessage, _: &mut Window, cx: &mut Context<Self>) {
        if self.discard_draft_at_cursor(cx) {
            return;
        }
        let selection = self.selection();
        if selection.is_empty() {
            return;
        }

        // Deleting from the trash is the only real delete; everywhere else it
        // means "move to trash".
        let in_trash = self
            .mailboxes
            .iter()
            // The list on screen, which during a search is every folder: what
            // it finds beyond the Trash is moved there, never deleted.
            .find(|m| Scope::Mailbox(m.id) == self.listed_scope())
            .is_some_and(|m| m.role == MailboxRole::Trash);

        if !in_trash {
            // The everyday delete: from anywhere but the Trash it *is* a
            // move, so the cursor rule has to travel with it or pressing
            // backspace in the inbox would behave differently from pressing
            // it in the Trash.
            self.file_selection(MailboxRole::Trash, tr("Moved to Trash \u{2014}"), Landing::Previous, cx);
            return;
        }

        let count = selection.len();
        let last_subject = selection.last()
            .and_then(|&id| self.envelopes.by_id(id))
            .map(|e| e.subject.clone())
            .unwrap_or_default();

        // Every message the selected rows stand for, before the rows go.
        let doomed: Vec<MessageId> = selection
            .iter()
            .flat_map(|id| {
                self.envelopes.by_id(*id)
                    .map(Envelope::message_ids)
                    .unwrap_or_else(|| vec![*id])
            })
            .collect();

        // The Trash has no tabs, so there are none to count it out of.
        for id in &selection {
            let Some(row) = self.envelopes.by_id(*id) else { continue };
            let (folder, total, unread) = (row.mailbox_id, row.message_ids().len() as u32, unread_in(row));
            if let Some(folder) = self.mailboxes.iter_mut().find(|m| m.id == folder) {
                folder.count_out(total, unread);
            }
        }
        self.counts_changed(cx);
        self.remove_messages(&selection, Landing::Previous, cx);
        self.write_begins();
        // Nothing brings these back, so any undo entry that mentions them is
        // now a promise the store cannot keep.
        prune_undo(&mut self.undo_stack, &doomed);

        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    for id in doomed {
                        if let Err(e) = store.delete_message(id) {
                            log::error!("failed to delete {id}: {e}");
                        }
                    }
                })
                .await;

            this.update(cx, |this, cx| this.write_ended(cx)).ok();
        })
        .detach();

        self.schedule_push(cx);
        self.status = trf("Deleted {what}", &[("what", &summarize(&last_subject, count))]);
    }

    fn mark_all_read(&mut self, _: &MarkAllRead, _: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let scope = self.scope;
        // Of an inbox in tabs, the one that is open: the others are not on
        // screen, and may hold years of mail that was left unread there.
        let tab = self.tab_counts().map(|_| self.inbox_tab);

        // Only the rows the store is about to mark: a search shows mail from
        // other folders too.
        let mailboxes = &self.mailboxes;
        self.envelopes.mark_read(|e| scope_holds(scope, None, mailboxes, e.mailbox_id));
        self.list_mark = None;
        self.row_revision += 1;
        let read: Vec<bool> =
            mailboxes.iter().map(|m| scope_holds(scope, None, mailboxes, m.id)).collect();
        for (folder, read) in self.mailboxes.iter_mut().zip(read) {
            if read {
                read_in(folder, tab);
            }
        }
        self.counts_changed(cx);
        self.write_begins();

        cx.spawn(async move |this, cx| {
            let changed = cx
                .background_executor()
                .spawn(async move { store.mark_all_read(scope, tab) })
                .await;

            this.update(cx, |this, cx| {
                this.status = match changed {
                    Ok(n) => trn(n, "Marked {n} message read", "Marked {n} messages read"),
                    Err(e) => trf("Could not mark read: {e}", &[("e", &e)]),
                };
                this.write_ended(cx);
                this.schedule_push(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Flips the list between newest-first and oldest-first.
    ///
    /// Reordering in place rather than re-querying: the store hands the list
    /// back newest-first, and which end of the same rows you start from is not
    /// a question worth a round trip to SQLite.
    pub fn toggle_sort(&mut self, cx: &mut Context<Self>) {
        self.sort = self.sort.flipped();
        // The other end of the list has not been read.
        if self.paged {
            self.want_rest(Rest::Rows, cx);
            cx.notify();
            return;
        }
        self.envelopes.reverse();
        if let Some(order) = self.ordered_marks.get_mut() {
            Arc::make_mut(order).reverse();
        }
        self.row_revision += 1;
        // The cursor stays on the message it was on, which has just moved.
        self.selected = self
            .chosen
            .and_then(|id| self.envelopes.position_of(id))
            .unwrap_or(0);
        // With none chosen it is on whatever is on top now, and the reader
        // has to say so: Delete acts on the row, not on what is being read.
        self.sync_open_message(Showing::Landed, cx);
        cx.notify();
    }

    fn cycle_filter(&mut self, _: &CycleFilter, _: &mut Window, cx: &mut Context<Self>) {
        self.cycle_filter_now(cx);
    }

    /// Drops back to the unfiltered list.
    pub fn clear_filter(&mut self, cx: &mut Context<Self>) {
        if self.filter == Filter::All {
            return;
        }
        self.filter = Filter::All;
        self.selected = 0;
        self.chosen = None;
        self.reload(cx);
    }

    /// Shows the list one of its filter tabs names.
    pub fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        self.selected = 0;
        self.chosen = None;
        self.reload(cx);
    }

    pub fn cycle_filter_now(&mut self, cx: &mut Context<Self>) {
        self.filter = self.filter.next();
        // Priority is a stop only while there is a sort to show.
        if self.filter == Filter::Priority && !self.settings.priority {
            self.filter = self.filter.next();
        }
        self.selected = 0;
        // A different list is a different question; the answer starts at the
        // top rather than hunting for where the last message went.
        self.chosen = None;
        self.reload(cx);
    }

    fn toggle_body_source(
        &mut self,
        _: &ToggleBodySource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_toggle_body_source(window, cx);
    }

    /// The body of the action, so a click can reach it too.
    pub fn dispatch_toggle_body_source(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body_source = self.body_source.other();
        self.status = match self.body_source {
            html::Source::Rich => tr("Showing the formatted message").into(),
            html::Source::Plain => tr("Showing the plain-text version").into(),
        };
        self.reparse_open_messages(cx);
    }

    /// Re-lays-out whatever is open, after the chosen body changed.
    ///
    /// Re-parses from the bodies already in memory rather than going back to
    /// the store — the text is already here, and a toggle should be instant.
    fn reparse_open_messages(&mut self, cx: &mut Context<Self>) {
        let source = self.body_source;
        let reparse = |message: &mut OpenMessage| {
            *message = OpenMessage::new(
                message.envelope.clone(),
                std::mem::take(&mut message.body),
                source,
                std::mem::take(&mut message.stored_attachments),
            );
        };

        if let Some(open) = self.open.as_mut() {
            reparse(open);
        }
        for message in &mut self.thread {
            reparse(message);
        }
        cx.notify();
    }

    /// Fetches the open message's remote images, because the reader asked for
    /// this one.
    pub fn load_remote_images(&mut self, cx: &mut Context<Self>) {
        self.fetch_remote_images(true, cx);
    }

    /// Says yes to this sender for good, and loads what is on screen now.
    ///
    /// Narrower than the preference by design: it answers for one sender
    /// rather than for everyone who ever writes, which is the difference
    /// between "I read this newsletter for the pictures" and "track me".
    pub fn always_load_images_from_sender(&mut self, cx: &mut Context<Self>) {
        let Some(domain) = self.open_sender_domain() else {
            // Nothing to key a rule on. Loading this once is still what the
            // press meant, so it is not silently dropped.
            self.load_remote_images(cx);
            return;
        };

        self.images.trust_domain(&domain);
        self.settings.image_domains = self.images.domains();
        self.save_settings(cx);

        self.fetch_remote_images(false, cx);
        self.status = trf("Images will load for {domain}", &[("domain", &domain)]);
        cx.notify();
    }

    /// Takes that back.
    ///
    /// The message on screen goes back to blocked as well as the sender's
    /// future mail: leaving it loaded would make the click look like it did
    /// nothing, and the images are already in the cache should the reader
    /// change their mind.
    pub fn stop_loading_images_from_sender(&mut self, cx: &mut Context<Self>) {
        let Some(domain) = self.open_sender_domain() else { return };

        self.images.forget_domain(&domain);
        self.settings.image_domains = self.images.domains();
        self.save_settings(cx);

        // Every message on screen from that sender, not just the one whose
        // line was clicked: in a conversation they are usually all from the
        // same newsletter.
        let open = self.open.iter().chain(self.thread.iter());
        let theirs: Vec<MessageId> = open
            .filter(|message| message.envelope.from.domain().as_deref() == Some(&domain))
            .map(|message| message.envelope.id)
            .collect();
        for message in theirs {
            self.images.disallow(message);
        }

        self.status = trf("Images will not load for {domain}", &[("domain", &domain)]);
        cx.notify();
    }

    /// Drops a sender from the settings pane's list.
    pub fn forget_image_domain(&mut self, domain: String, cx: &mut Context<Self>) {
        self.images.forget_domain(&domain);
        self.settings.image_domains = self.images.domains();
        self.save_settings(cx);
        self.status = trf("Images will not load for {domain}", &[("domain", &domain)]);
        cx.notify();
    }

    /// The domain of whoever sent the open message.
    fn open_sender_domain(&self) -> Option<String> {
        self.open.as_ref()?.envelope.from.domain()
    }

    /// Fetches the open message's remote images.
    ///
    /// Never called from render. A request to a URL in a message tells the
    /// sender the moment their mail was opened, so this happens on exactly two
    /// triggers: a press of "Load images", or a message opening while the
    /// standing preference says yes. Both are the reader having decided;
    /// neither is the app deciding for them.
    ///
    /// `announce` is what separates them. A press deserves an answer in the
    /// status bar, and a preference that fires on every message opened does
    /// not — it would say "Images loaded" over whatever the status bar was
    /// actually for, once per message, for ever.
    fn fetch_remote_images(&mut self, announce: bool, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref() else { return };
        let message = open.envelope.id;
        let urls = open.remote_images();

        self.images.allow(message);
        let wanted: Vec<String> =
            urls.into_iter().filter(|url| self.images.begin(url)).collect();

        if announce {
            self.status = match wanted.len() {
                0 => tr("Images loaded").into(),
                n => trn(n, "Loading {n} image\u{2026}", "Loading {n} images\u{2026}"),
            };
        }
        cx.notify();

        for url in wanted {
            cx.spawn(async move |this, cx| {
                let fetched = cx
                    .background_executor()
                    .spawn({
                        let url = url.clone();
                        async move {
                            let bytes = peakmail_net::http::get(
                                &url,
                                crate::images::MAX_REMOTE_BYTES,
                            )
                            .await?;
                            // The declared type is not available here without
                            // keeping the headers, and senders mislabel images
                            // anyway; the bytes decide.
                            crate::images::decode("", &bytes)
                                .ok_or_else(|| anyhow::anyhow!("not an image format we can draw"))
                        }
                    })
                    .await;

                this.update(cx, |this, cx| {
                    let outcome = match fetched {
                        Ok(image) => Remote::Ready(image),
                        Err(e) => Remote::Failed(format!("{e:#}")),
                    };
                    this.images.finish(url, outcome);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn toggle_thread_view(&mut self, _: &ToggleThreadView, _: &mut Window, cx: &mut Context<Self>) {
        self.thread_view = !self.thread_view;
        self.thread.clear();
        self.sync_open_message(Showing::Chosen, cx);
        cx.notify();
    }

    fn next_mailbox(&mut self, _: &NextMailbox, _: &mut Window, cx: &mut Context<Self>) {
        self.step_mailbox(1, cx);
    }

    fn prev_mailbox(&mut self, _: &PrevMailbox, _: &mut Window, cx: &mut Context<Self>) {
        self.step_mailbox(-1, cx);
    }

    fn step_mailbox(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.mailboxes.is_empty() {
            return;
        }
        let current = match self.scope {
            Scope::Mailbox(id) => self.mailboxes.iter().position(|m| m.id == id).unwrap_or(0),
            _ => 0,
        };
        let count = self.mailboxes.len() as isize;
        let next = (current as isize + delta).rem_euclid(count) as usize;
        self.select_mailbox(self.mailboxes[next].id, cx);
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.search.read(cx).focus_handle.clone();
        window.focus(&handle);
        self.search.update(cx, |input, cx| input.select_all_text(cx));
        cx.notify();
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        // One key, unwinding one layer at a time: the folder prompt, the
        // context menu, the account editor, then settings, the palette,
        // search, and finally back to the list.
        if self.folder_prompt.is_some() {
            self.close_folder_prompt(window, cx);
            return;
        }
        if self.viewer.is_some() {
            self.close_viewer(cx);
            return;
        }
        if self.folder_menu.take().is_some() {
            cx.notify();
            return;
        }
        if self.palette.take().is_some() {
            window.focus(&self.list_focus);
        } else if !self.search_text.is_empty() {
            self.search.update(cx, |input, cx| input.clear(cx));
            window.focus(&self.list_focus);
        } else {
            window.focus(&self.list_focus);
        }
        cx.notify();
    }

    /// Commits a theme choice and writes it to disk.
    pub fn choose_theme(&mut self, id: ThemeId, cx: &mut Context<Self>) {
        self.settings.theme_follows_system = false;
        crate::ui::set_follow_system(false);
        self.settings.theme = id;
        self.apply_theme(id, cx);
        self.save_theme(cx);
    }

    /// Takes light or dark from the system, now and whenever it changes.
    pub fn follow_system_theme(&mut self, cx: &mut Context<Self>) {
        self.settings.theme_follows_system = true;
        crate::ui::set_follow_system(true);
        // Which one that is, the next drawing of the windows brings back:
        // see `surroundings_changed`.
        self.save_theme(cx);
        cx.refresh_windows();
        cx.notify();
    }

    /// A window's width or its light or dark changed: the command bar's labels
    /// and the panes follow the one, and the theme, while following the
    /// system, the other.
    pub(crate) fn surroundings_changed(&mut self, now: crate::ui::Surroundings, cx: &mut Context<Self>) {
        if self.settings.theme_follows_system {
            let want = if now.dark { ThemeId::Dark } else { ThemeId::Light };
            if cx.theme().id != want {
                self.settings.theme = want;
                self.apply_theme(want, cx);
            }
        }
        cx.notify_panes(panes::COMMAND);

        // A minimized window has no width worth following.
        let ours = self.mail_window.as_ref().is_some_and(|mail| mail.window_id() == now.window);
        if ours && now.width > 400. {
            let before = self.pane_widths();
            self.window_width = now.width;
            if self.pane_widths() != before {
                cx.notify_panes(panes::SIDEBAR | panes::LIST);
            }
        }
    }

    fn save_theme(&mut self, cx: &mut Context<Self>) {

        // Saving touches the filesystem, so it goes to a background thread —
        // the UI has already switched and does not depend on the outcome.
        let settings = self.settings.clone();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move { settings.save() })
                .await;

            if let Err(e) = saved {
                this.update(cx, |this, cx| {
                    this.status = trf("Could not save settings: {e}", &[("e", &e)]);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn choose_density(&mut self, density: crate::settings::Density, cx: &mut Context<Self>) {
        if self.settings.messages.density == density {
            return;
        }
        self.settings.messages.density = density;
        self.save_settings(cx);
    }

    pub fn choose_preview(&mut self, preview: crate::settings::Preview, cx: &mut Context<Self>) {
        if self.settings.messages.preview == preview {
            return;
        }
        self.settings.messages.preview = preview;
        self.save_settings(cx);
    }

    pub fn toggle_column(&mut self, column: crate::settings::Column, cx: &mut Context<Self>) {
        self.settings.messages.columns.toggle(column);
        self.save_settings(cx);
    }

    /// Switches between the two list shapes, for the keymap and the palette.
    fn toggle_density(&mut self, _: &ToggleDensity, _: &mut Window, cx: &mut Context<Self>) {
        use crate::settings::Density;
        let next = match self.settings.messages.density {
            Density::Slim => Density::Detail,
            Density::Detail => Density::Slim,
        };
        self.status = trf("{density} message list", &[("density", &next.label())]);
        self.choose_density(next, cx);
    }

    fn toggle_conversations(
        &mut self,
        _: &ToggleConversations,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on = !self.settings.messages.conversations;
        self.settings.messages.conversations = on;
        self.status = match on {
            true => tr("Grouping into conversations").into(),
            false => tr("Showing every message").into(),
        };

        // The cursor was on a row that is about to mean something else — a
        // conversation becoming its newest message, or the reverse — so it
        // goes back to the top rather than to whatever now sits at that index.
        self.chosen = None;
        self.selected = 0;
        self.clear_marks();

        self.save_settings(cx);
        self.reload(cx);
        cx.notify();
    }

    /// Persists the current settings, off the UI thread.
    ///
    /// The row height changed the instant the setting did, so the scroll
    /// position now refers to a different offset; re-anchoring on the selected
    /// row is what stops a density switch from teleporting you somewhere else
    /// in the mailbox.
    pub fn save_settings(&mut self, cx: &mut Context<Self>) {
        // A width or a density change moves every row, so the selection is
        // brought back into view; that is not wanted for a preference that
        // changes nothing about the list.
        let row = self.folds().row(self.selected);
        self.list_scroll.scroll_to_item(row, ScrollStrategy::Center);
        cx.notify();
        self.persist_settings(cx);
    }

    /// Writes the settings out without touching anything on screen.
    pub(crate) fn persist_settings(&mut self, cx: &mut Context<Self>) {
        let settings = self.settings.clone();
        cx.spawn(async move |this, cx| {
            let saved = cx.background_executor().spawn(async move { settings.save() }).await;
            if let Err(e) = saved {
                this.update(cx, |this, cx| {
                    this.status = trf("Could not save settings: {e}", &[("e", &e)]);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Everything that has to happen while the mailbox window still exists.
    ///
    /// Both ways out lead here — the red button through
    /// `on_window_should_close`, ⌘W through [`Self::close_action`] — because
    /// the two are the same event as far as the drafts and the geometry are
    /// concerned, and only one of them is an action.
    pub fn window_closing(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.save_open_drafts(cx);
        self.remember_window(window);
    }

    /// Writes down where the window is, now, before it goes.
    ///
    /// Saved synchronously: closing the last window quits, and a write handed
    /// to the background executor at that point is a write that may not
    /// happen.
    fn remember_window(&mut self, window: &Window) {
        let Some((x, y, width, height, maximized)) = window.window_bounds() else {
            return;
        };
        let state = WindowState { x, y, width, height, maximized };

        if self.settings.window == Some(state) {
            return;
        }
        self.settings.window = Some(state);

        // Nothing to tell the user about: the window they would be told in
        // is the one on its way out.
        if let Err(e) = self.settings.save() {
            log::warn!("could not remember the window position: {e:#}");
        }
    }

    /// ⌘W on the mailbox.
    ///
    /// Handled here rather than by the app-wide fallback in `menus` so the
    /// window is measured before it is taken away; the fallback removes the
    /// window and nothing else, which is right for a window with nothing to
    /// remember and wrong for this one.
    fn close_action(&mut self, _: &CloseWindow, window: &mut Window, cx: &mut Context<Self>) {
        if self.held_open(cx) {
            return;
        }
        self.window_closing(window, cx);
        window.remove_window();
    }

    /// Installs a palette as the global and repaints every window.
    pub(crate) fn apply_theme(&mut self, id: ThemeId, cx: &mut Context<Self>) {
        self.look.set(Look::of(&Theme::new(id)));
        // Swapping the global is skipped when it already holds this palette,
        // but the notify is not: clicking a card you were already previewing
        // changes which one is checked even though the colors do not move.
        if cx.theme().id != id {
            let theme = ActiveTheme(Theme::new(id));
            crate::ui::set_field_colors(theme.field_colors());
            crate::ui::set_scrollbar_color(theme.0.text);
            cx.set_global(theme);
            cx.refresh_windows();
            // After the windows have been drawn in the new theme.
            cx.spawn(async move |_, cx| {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                crate::ui::repaint_title_bars();
            })
            .detach();
        }
        cx.notify();
    }

    fn resume_draft_action(&mut self, _: &ResumeDraft, _: &mut Window, cx: &mut Context<Self>) {
        self.resume_draft(cx);
    }

    /// Shows the message a pressed notification was about.
    #[cfg(windows)]
    pub(crate) fn open_notified(&mut self, about: &crate::notify::Notified, cx: &mut Context<Self>) {
        self.reveal_notified(about, cx);
    }

    /// Answers the message of a notification, from the button on it: the
    /// message in the mailbox, and a reply to it in front.
    #[cfg(windows)]
    pub(crate) fn reply_to_notified(&mut self, about: &crate::notify::Notified, cx: &mut Context<Self>) {
        if let Some(envelope) = self.reveal_notified(about, cx) {
            self.reply_to_envelope(envelope, peakmail_core::draft::ReplyKind::Sender, cx);
        }
    }

    fn reveal_notified(
        &mut self,
        about: &crate::notify::Notified,
        cx: &mut Context<Self>,
    ) -> Option<Envelope> {
        match self.store.notified(about.id, about.date, &about.rfc_message_id) {
            Ok(Some(envelope)) => {
                self.reveal_message(&envelope, cx);
                return Some(envelope);
            }
            // Said, or the message that happens to be open would pass for it.
            Ok(None) => self.say(tr("That message is no longer here"), cx),
            Err(e) => log::warn!("could not look for the message of a notification: {e:#}"),
        }
        None
    }

    /// Posts notifications, with the logos of those they are from.
    pub(crate) fn announce(&self, banners: &[crate::notify::Banner]) {
        crate::notify::post(banners, |addr| self.logo_file(addr));
    }

    fn compose_action(&mut self, _: &Compose, _: &mut Window, cx: &mut Context<Self>) {
        self.open_compose(cx);
    }

    fn reply_action(&mut self, _: &Reply, _: &mut Window, cx: &mut Context<Self>) {
        self.open_reply(peakmail_core::draft::ReplyKind::Sender, cx);
    }

    fn reply_all_action(&mut self, _: &ReplyAll, _: &mut Window, cx: &mut Context<Self>) {
        self.open_reply(peakmail_core::draft::ReplyKind::All, cx);
    }

    fn forward_action(&mut self, _: &Forward, _: &mut Window, cx: &mut Context<Self>) {
        self.open_forward(cx);
    }

    /// Picks up whatever was left unsent when the app last closed.
    ///
    /// The draft is not opened — it is held until the next composer, and the
    /// status line says it is there. A half-written message is something you
    /// left, not something to be handed back the instant the window opens, and
    /// now that a composer is a window of its own that would mean one
    /// appearing over everything at start-up.
    fn restore_draft(&mut self, cx: &mut Context<Self>) {
        self.refresh_drafts(cx);
        // The newest is the one to bring back; the rest are listed in Drafts.
        let Some((id, draft)) = self.drafts.local().next() else { return };

        // Sticky, because the first reload of the message list lands moments
        // after this and would otherwise clear it before it was read.
        let key = crate::keys::native("cmd-shift-d");
        self.set_sticky_status(match draft.subject.trim() {
            "" => trf("Unsent draft waiting \u{2014} {key} to keep writing", &[("key", &key)]),
            subject => trf(
                "Unsent draft waiting: \u{201c}{subject}\u{201d} \u{2014} {key} to keep writing",
                &[("subject", &truncate(subject, 40)), ("key", &key)],
            ),
        });
        self.restored_draft = Some(id);
        cx.notify();
    }

    /// Marks a message answered, which is the flag every client shows as a
    /// little arrow.
    ///
    /// Called by a composer window once its send has gone through: the
    /// composer knows the send succeeded and the mailbox owns the row.
    /// Takes a draft off a composer's hands and delivers it.
    ///
    /// The mailbox window owns the send rather than the composer, and that is
    /// the whole point of it: the composer flies off the screen the moment the
    /// button is pressed, and a task belonging to a window that has closed is
    /// a task that gets dropped mid-flight — the message would go nowhere,
    /// silently. This outlives the window it came from.
    ///
    /// The draft row is deliberately left in the store until the server has
    /// taken the message. A send that fails must leave something to send
    /// again, and the draft is that something.
    pub fn send_draft(
        &mut self,
        draft: peakmail_core::draft::Draft,
        draft_id: Option<i64>,
        wait: Option<crate::follow_up::Wait>,
        cx: &mut Context<Self>,
    ) {
        if self.demo {
            self.say(
                trf(
                    "The demo mailbox does not send mail. The draft is kept: {key} to reopen it.",
                    &[("key", &crate::keys::native("cmd-shift-d"))],
                ),
                cx,
            );
            self.keep_unsent(draft_id, draft);
            self.refresh_drafts(cx);
            return;
        }

        let store = self.store.clone();
        let answered = draft.replying_to;
        let forwarded = draft.forwarding;
        let subject = draft.subject.trim().to_string();

        self.activities.begin(ActivityKind::Send, tr("Sending\u{2026}"));
        if let Some(id) = draft_id {
            self.drafts.sending.insert(id);
            self.refresh_drafts(cx);
        }
        cx.notify();

        // Detached, not held: this must run to the end whatever happens to the
        // windows around it, including the one that started it.
        cx.spawn(async move |this, cx| {
            let sending = crate::compose::deliver(store.clone(), draft.clone());
            let sent = cx.background_executor().spawn(sending).await;

            this.update(cx, |this, cx| {
                this.activities.end(ActivityKind::Send);
                if let Some(id) = draft_id {
                    this.drafts.sending.remove(&id);
                }

                match sent {
                    Ok(message_id) => {
                        // Watched for an answer, and whatever it answered
                        // or followed up on let go of.
                        this.remember_sent(message_id, &draft, wait, cx);
                        // Only now: the message is somewhere other than here.
                        if let Some(id) = draft_id
                            && let Err(e) = store.delete_draft(id)
                        {
                            log::error!("sent, but the draft would not delete: {e}");
                        }
                        // The draft's copy on the server goes as well.
                        this.schedule_push(cx);
                        this.status = match subject.as_str() {
                            "" => tr("Message sent").into(),
                            subject => trf("Sent \u{201c}{subject}\u{201d}", &[("subject", &subject)]),
                        };
                        // The copy filed in Sent is on screen only once the
                        // folder counts and the list have caught up with it.
                        this.refresh_folders_async(cx);
                        this.reload(cx);
                        if let Some(id) = answered {
                            this.mark_answered(id, cx);
                        }
                        if let Some(id) = forwarded {
                            this.mark_forwarded(id, cx);
                        }
                    }
                    Err(e) => {
                        // Said in full, and the draft named as still being
                        // here: the window that would have shown this error
                        // has already gone, so this line is the only thing
                        // standing between the sender and believing it went.
                        this.status = trf(
                            "Not sent \u{2014} {error}. The draft is kept: {key} to try again.",
                            &[
                                ("error", &format!("{e:#}")),
                                ("key", &crate::keys::native("cmd-shift-d")),
                            ],
                        );
                        this.keep_unsent(draft_id, draft);
                    }
                }
                this.refresh_drafts(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Holds on to a message that did not go, for "resume draft" to reopen.
    ///
    /// It was written down before it was sent. Where that failed, this is one
    /// more try: the composer it came from has closed.
    fn keep_unsent(&mut self, draft_id: Option<i64>, draft: peakmail_core::draft::Draft) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let id = match draft_id {
            Some(id) => Ok(id),
            None => self.store.save_draft(None, &draft, now, peakmail_store::DraftFiles::Replace),
        };
        match id {
            Ok(id) => self.restored_draft = Some(id),
            Err(e) => log::error!("a message that was not sent could not be kept: {e}"),
        }
    }

    pub fn mark_answered(&mut self, id: MessageId, cx: &mut Context<Self>) {
        self.set_flag(id, Flags::ANSWERED, cx);
    }

    /// Marks a message forwarded, the companion to [`Workspace::mark_answered`].
    ///
    /// Not pushed to the server, and that is why it does not call
    /// `schedule_push`: `$Forwarded` is a keyword rather than an IMAP flag,
    /// and a server that does not take keywords rejects the whole `STORE` —
    /// which would cost every `\Seen` in the same batch. The bit is kept
    /// locally instead, carried across flag syncs by `Flags::LOCAL_ONLY`, and
    /// read back from the server when another client has set it.
    pub fn mark_forwarded(&mut self, id: MessageId, cx: &mut Context<Self>) {
        self.set_flag(id, Flags::FORWARDED, cx);
    }

    /// Turns one flag bit on, in the row on screen and in the store.
    fn set_flag(&mut self, id: MessageId, bit: u32, cx: &mut Context<Self>) {
        let Some(envelope) = self.envelopes.by_id_mut(id) else { return };
        self.recheck.insert(envelope.thread_id);
        let flags = envelope.flags.with(bit, true);
        envelope.flags = flags;
        cx.touch_rows([id.0 as u64]);

        // A local-only bit is written without queueing anything to push: see
        // `Store::set_local_flags` for why an entry nobody drains is worse
        // than no entry at all.
        let local = bit & Flags::LOCAL_ONLY != 0;
        let store = self.store.clone();
        cx.background_executor()
            .spawn(async move {
                match local {
                    true => store.set_local_flags(id, flags).ok(),
                    false => store.set_flags(id, flags).ok(),
                };
            })
            .detach();
        if !local {
            self.schedule_push(cx);
        }
        cx.notify();
    }

    // ---- updates ----

    /// Looks for a newer PeakMail.
    ///
    /// `asked_for` separates the two callers. A check someone chose from the
    /// menu owes them an answer either way, including "you are up to date".
    /// The one on launch owes them nothing unless it finds something: an app
    /// that reports its own health every time you open it is an app that has
    /// made its maintenance your problem.
    pub fn check_for_updates(&mut self, asked_for: bool, cx: &mut Context<Self>) {
        // A check already running is the answer to a second press.
        if matches!(
            self.update.as_ref().map(|u| &u.stage),
            Some(Stage::Checking | Stage::Downloading(_) | Stage::Installing(_))
        ) {
            return;
        }
        // Replacing a downloaded, verified update with "found" again would
        // throw the download away.
        if !asked_for && matches!(self.update.as_ref().map(|u| &u.stage), Some(Stage::Ready(_))) {
            return;
        }

        self.update_asked = Some(Instant::now());
        if asked_for {
            self.update = Some(UpdateState::new(Stage::Checking));
            cx.notify();
        }

        cx.spawn(async move |this, cx| {
            let found = crate::update::insist(crate::update::check).await;

            this.update(cx, |this, cx| {
                this.update_unanswered = found.is_err();
                match &found {
                    Ok(_) => this.update_checked = Some(crate::clock::now_seconds()),
                    Err(e) => log::warn!("could not check for updates: {e:#}"),
                }
                // What a background check says of an update already offered
                // counts only when it is of a newer one still. And one that
                // was pressed meanwhile is past being found.
                if !asked_for {
                    let offered = match this.update.as_ref().map(|u| &u.stage) {
                        Some(Stage::Found(release)) => Some(release.version),
                        Some(Stage::Checking | Stage::Downloading(_) | Stage::Ready(_) | Stage::Installing(_)) => {
                            return;
                        }
                        _ => None,
                    };
                    if offered.is_some() && !matches!(&found, Ok(Some(r)) if Some(r.version) > offered) {
                        cx.notify();
                        return;
                    }
                }
                this.update = match found {
                    Ok(Some(release)) => Some(UpdateState::new(Stage::Found(release))),
                    Ok(None) if asked_for => Some(UpdateState::new(Stage::UpToDate)),
                    Ok(None) => None,
                    // A background check that could not reach the network is
                    // not worth a word: the machine was asleep, or the wifi
                    // is a captive portal, and either way it will run again.
                    // Nor does it take back what a check that was asked for said.
                    Err(_) if !asked_for => {
                        this.update.take().filter(|u| matches!(u.stage, Stage::Failed(_)))
                    }
                    Err(e) => Some(UpdateState::new(Stage::Failed(trf(
                        "Could not check for updates: {error}",
                        &[("error", &format!("{e:#}"))],
                    )))),
                };
                if !asked_for {
                    this.offer_update(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Looks for a newer PeakMail by itself, when it is time to and that is
    /// wanted.
    pub(crate) fn check_for_updates_if_due(&mut self, cx: &mut Context<Self>) {
        if self.settings.check_updates
            && crate::update::checks_by_itself()
            && update_due(self.update_asked.map(|asked| asked.elapsed()), self.update_unanswered)
        {
            self.check_for_updates(false, cx);
        }
    }

    /// Does what the settings say about an update that was just found:
    /// downloads it, or says that it is there.
    fn offer_update(&mut self, cx: &mut Context<Self>) {
        let Some(state) = &self.update else { return };
        match &state.stage {
            Stage::Found(release) if self.settings.download_updates && state.installable => {
                self.download_update(release.clone(), false, cx);
            }
            Stage::Found(release) | Stage::Ready(release) => {
                let news = (self.update_announced != Some(release.version)).then_some(release.version);
                if self.settings.notify_updates && news.is_some() {
                    self.update_announced = news;
                    self.announce(&[crate::notify::Banner {
                        title: state.label(),
                        body: tr("Press to see what is new and update.").into(),
                        opens: crate::notify::Opens::Updates,
                        sender: None,
                    }]);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn toggle_mail_notifications(&mut self, cx: &mut Context<Self>) {
        self.settings.notify_mail = !self.settings.notify_mail;
        self.persist_settings(cx);
        cx.notify();
    }

    pub(crate) fn toggle_update_notifications(&mut self, cx: &mut Context<Self>) {
        self.settings.notify_updates = !self.settings.notify_updates;
        self.persist_settings(cx);
        cx.notify();
    }

    pub(crate) fn toggle_update_checks(&mut self, cx: &mut Context<Self>) {
        self.settings.check_updates = !self.settings.check_updates;
        self.persist_settings(cx);
        self.check_for_updates_if_due(cx);
        cx.notify();
    }

    pub(crate) fn toggle_update_downloads(&mut self, cx: &mut Context<Self>) {
        self.settings.download_updates = !self.settings.download_updates;
        self.persist_settings(cx);
        // One already found is wanted too.
        if self.settings.download_updates {
            self.offer_update(cx);
        }
        cx.notify();
    }

    /// Pressing the row: downloads and verifies, or installs what is ready.
    pub fn advance_update(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.update.as_ref() else { return };

        let installable = state.installable;

        match state.stage.clone() {
            Stage::Found(release) if !installable => {
                crate::accounts_ui::open_in_browser(&release.page_url);
            }
            Stage::Found(release) => self.download_update(release, true, cx),
            Stage::Ready(release) => self.install_update(release, cx),
            Stage::Failed(_) => self.check_for_updates(true, cx),
            _ => {}
        }
    }

    /// Fetches the disk image and proves it is ours before saying it is ready.
    ///
    /// Downloading and verifying are one step from the outside because they
    /// are one decision: an image that does not verify is not something to
    /// offer, it is a download that failed.
    ///
    /// With `then_install`, a verified download is installed straight away —
    /// what one press of Update Now means. Nothing is installed that did not
    /// verify. Without it nobody asked, so a download that fails goes back to
    /// being an update to press for, rather than an error out of nowhere.
    fn download_update(&mut self, release: crate::update::Release, then_install: bool, cx: &mut Context<Self>) {
        self.update = Some(UpdateState::new(Stage::Downloading(release.clone())));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let dmg = crate::update::insist(|| crate::update::download(&release)).await;

            // Mounting and the three checks are blocking work -- four
            // subprocesses -- and belong off the frame thread.
            let verified = match dmg {
                Ok(path) => {
                    cx.background_executor()
                        .spawn(async move {
                            let mounted = crate::update::verify(&path);
                            // The image is on disk either way and has served
                            // its purpose; what is mounted is what gets
                            // installed.
                            std::fs::remove_file(&path).ok();
                            mounted
                        })
                        .await
                }
                Err(e) => Err(e),
            };

            this.update(cx, |this, cx| {
                let ready = verified.is_ok();
                this.update = Some(match verified {
                    Ok(mounted) => UpdateState {
                        mounted: Some(mounted),
                        ..UpdateState::new(Stage::Ready(release.clone()))
                    },
                    Err(e) if !then_install => {
                        log::warn!("could not download {} by itself: {e:#}", release.version);
                        UpdateState::new(Stage::Found(release.clone()))
                    }
                    Err(e) => UpdateState::new(Stage::Failed(format!("{e:#}"))),
                });
                match ready && then_install {
                    true => this.install_update(release, cx),
                    false if ready => this.offer_update(cx),
                    false => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Puts the new version in place and restarts into it.
    fn install_update(&mut self, release: crate::update::Release, cx: &mut Context<Self>) {
        let Some(mounted) = self.update.as_mut().and_then(|u| u.mounted.take()) else {
            return;
        };

        // Written out first. The quit below is not a request -- the process
        // ends -- and an update is the worst possible moment to lose a draft.
        self.save_open_drafts(cx);
        self.update = Some(UpdateState::new(Stage::Installing(release)));
        cx.notify();

        cx.spawn(async move |this, cx| {
            // Off the frame thread: this copies thirty megabytes with `ditto`
            // and waits on three more subprocesses. Run here, the frame that
            // says "Installing" would never be painted, because the thread
            // that would paint it is the one doing the copying.
            let installed = cx
                .background_executor()
                .spawn(async move { crate::update::install(mounted) })
                .await;

            this.update(cx, |this, cx| match installed {
                // The new copy is already starting. This one is now the old
                // version running out of a bundle that has been replaced, and
                // the sooner it is gone the better.
                Ok(()) => cx.quit(),
                Err(e) => {
                    this.update = Some(UpdateState::new(Stage::Failed(format!("{e:#}"))));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn check_for_updates_action(
        &mut self,
        _: &CheckForUpdates,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.check_for_updates(true, cx);
    }

    /// The widths of the sidebar and the list: as they were dragged to, or
    /// narrower in a window that has no room for that.
    fn pane_widths(&self) -> (f32, f32) {
        let gaps = if self.sidebar_visible { 3. } else { 2. } * tokens::PANE_GAP;
        self.settings.panes.shown(
            self.settings.messages.density,
            self.sidebar_visible,
            self.window_width - tokens::RAIL_WIDTH - gaps,
        )
    }

    /// Current width of the sidebar.
    pub fn sidebar_width(&self) -> f32 {
        self.pane_widths().0
    }

    /// What the sidebar and the list leave for the message.
    pub(crate) fn reader_width(&self) -> f32 {
        let gaps = if self.sidebar_visible { 3. } else { 2. } * tokens::PANE_GAP;
        let (sidebar, list) = self.pane_widths();
        self.window_width - tokens::RAIL_WIDTH - gaps - sidebar - list
    }

    /// Switches the language of everything on screen.
    pub(crate) fn apply_language(&mut self, language: crate::i18n::Language, cx: &mut Context<Self>) {
        if self.settings.language == language {
            return;
        }
        self.settings.language = language;
        crate::i18n::set_language(language);
        self.search.update(cx, |search, cx| search.set_placeholder(mail_search_prompt(), cx));
        crate::menus::refresh(self.settings.clients, cx);
        self.save_settings(cx);
        cx.refresh_windows();
        cx.notify();
    }

    /// Current width of the message list, which depends on the density.
    pub fn list_width(&self) -> f32 {
        self.pane_widths().1
    }

    pub fn begin_drag(&mut self, divider: Divider, at: Pixels, cx: &mut Context<Self>) {
        let start_width = match divider {
            Divider::Sidebar => self.sidebar_width(),
            Divider::List => self.list_width(),
        };
        self.dragging = Some(Drag { divider, start_x: at, start_width });
        cx.notify();
    }

    /// Applies a drag. Called from the root, which is where the pointer is
    /// once it has left the four-pixel divider it grabbed.
    pub fn drag_to(&mut self, at: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = self.dragging else { return };
        let delta = at.0 - drag.start_x.0;
        let width = drag.start_width + delta;

        let density = self.settings.messages.density;
        match drag.divider {
            Divider::Sidebar => self.settings.panes.set_sidebar(width),
            Divider::List => self.settings.panes.set_list(density, width),
        }
        // Not past what the window has room for, or the way back would begin
        // with a stretch in which nothing moves.
        let (sidebar, list) = self.pane_widths();
        match drag.divider {
            Divider::Sidebar => self.settings.panes.set_sidebar(sidebar),
            Divider::List => self.settings.panes.set_list(density, list),
        }
        cx.notify();
    }

    /// Ends a drag and writes the width to disk.
    pub fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.dragging.take().is_none() {
            return;
        }
        self.save_settings(cx);
        cx.notify();
    }

    /// Restores a divider to its default. Bound to a double-click, which is
    /// the gesture every resizable pane has taught people to try.
    pub fn reset_divider(&mut self, divider: Divider, cx: &mut Context<Self>) {
        let defaults = crate::settings::PaneWidths::default();
        let density = self.settings.messages.density;

        match divider {
            Divider::Sidebar => self.settings.panes.sidebar = defaults.sidebar,
            Divider::List => self.settings.panes.set_list(density, defaults.list(density)),
        }
        self.save_settings(cx);
        cx.notify();
    }

    /// A draggable divider between two panes.
    ///
    /// Four pixels wide but with a wider invisible grab area, because a
    /// hairline is the correct thing to draw and the wrong thing to aim at.
    pub(crate) fn render_divider(
        &self,
        divider: Divider,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        let active = self.dragging.map(|d| d.divider) == Some(divider);
        let id = match divider {
            Divider::Sidebar => "divider-sidebar",
            Divider::List => "divider-list",
        };

        div()
            .id(id)
            .w(px(tokens::PANE_GAP))
            .flex_shrink_0()
            .h_full()
            .rounded_full()
            .cursor(nsh_core::Cursor::ColResize)
            .when(active, |s| s.bg(theme.divider_active))
            .when(!active, |s| s.hover(|s| s.bg(theme.divider_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if event.click_count >= 2 {
                        this.reset_divider(divider, cx);
                    } else {
                        this.begin_drag(divider, event.position.x, cx);
                    }
                }),
            )
    }

    /// Whether this attachment is already being fetched.
    pub(crate) fn attachment_busy(&self, message: MessageId, index: usize) -> bool {
        self.attachment_progress.contains_key(&(message, index))
    }

    /// Runs `work` with the chip showing how far along it is.
    ///
    /// Claims the chip first and releases it when `work` finishes, so the
    /// disabled state cannot outlive the download that justified it. Work that
    /// carries on afterwards — a preview panel someone leaves open — releases
    /// the chip itself, at the point the download is actually done. Returns
    /// without doing anything if the chip is already claimed, which is the
    /// whole of "only once": enforced where the state lives rather than by
    /// hoping the button is drawn inert.
    fn with_attachment_progress<F>(
        &mut self,
        message: MessageId,
        index: usize,
        cx: &mut Context<Self>,
        work: F,
    ) where
        F: FnOnce(&mut Context<Self>, Arc<AtomicU64>, u32, u64) -> Task<()>,
    {
        if self.attachment_busy(message, index) {
            log::debug!("attachment {index} of message {} is already loading", message.0);
            return;
        }

        let expected = self
            .store
            .message_origin(message)
            .ok()
            .flatten()
            .map(|origin| origin.size)
            .unwrap_or(0);

        self.next_attachment_claim += 1;
        let claim = self.next_attachment_claim;
        self.attachment_progress.insert((message, index), AttachmentLoad { claim, fraction: 0. });
        cx.notify();

        let meter = Arc::new(AtomicU64::new(0));
        let task = work(cx, meter.clone(), expected, claim);

        // Polled rather than pushed: the meter is written by whichever thread
        // is reading the socket, and a channel per read would cost more than
        // the number it carries is worth.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_POLL).await;
                let running = this.update(cx, |this, cx| {
                    let Some(load) = this.attachment_progress.get_mut(&(message, index)) else {
                        return false;
                    };
                    // Somebody else's download now. Stop rather than drive
                    // their bar from this one's meter.
                    if load.claim != claim {
                        return false;
                    }
                    if expected > 0 {
                        let read = meter.load(Ordering::Relaxed) as f32;
                        // Never quite 1: the message is still being parsed
                        // after the last byte lands, and a bar that sits full
                        // while something is still happening is a lie.
                        load.fraction = (read / expected as f32).clamp(0., 0.99);
                    }
                    cx.notify();
                    true
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();

        cx.spawn(async move |this, cx| {
            task.await;
            this.update(cx, |this, cx| this.release_attachment(message, index, claim, cx)).ok();
        })
        .detach();
    }

    /// Gives a chip back, if this is still the claim holding it.
    fn release_attachment(
        &mut self,
        message: MessageId,
        index: usize,
        claim: u64,
        cx: &mut Context<Self>,
    ) {
        let key = (message, index);
        if self.attachment_progress.get(&key).is_some_and(|load| load.claim == claim) {
            self.attachment_progress.remove(&key);
            cx.notify();
        }
    }

    /// An attachment's bytes, from the store if sync kept them and from the
    /// server if it did not.
    ///
    /// Anything past the size cap arrives with its name and no contents, which
    /// is most of a mail client's large attachments — a 15 MB PDF is exactly
    /// the kind nobody wants to lose and exactly the kind the cap excludes.
    /// Rather than refuse, go and get it.
    ///
    /// Not written back to the store afterwards: the cap is a decision about
    /// disk, and this is what it leaves room for.
    pub(crate) async fn attachment_bytes_anywhere(
        store: Store,
        accounts: Vec<peakmail_net::AccountConfig>,
        message: MessageId,
        index: usize,
        meter: Arc<AtomicU64>,
    ) -> anyhow::Result<Vec<u8>> {
        if let Some(bytes) = store.attachment_bytes(message, index)? {
            return Ok(bytes);
        }

        let origin = store
            .message_origin(message)?
            .context("this message did not come from a server, so its attachment is gone")?;
        let config = accounts
            .into_iter()
            .find(|account| account.email.eq_ignore_ascii_case(&origin.email))
            .with_context(|| {
                trf("{email} is no longer configured", &[("email", &origin.email)])
            })?;

        log::debug!(
            "fetching attachment {index} of message {} from {} uid {}",
            message.0,
            origin.mailbox,
            origin.uid,
        );
        peakmail_net::fetch_attachment(&config, &origin, index, meter)
            .await
            .context("fetching it from the server")
    }

    /// The accounts as configured, for a fetch that has to go to the server.
    pub(crate) fn account_configs(&self) -> Vec<peakmail_net::AccountConfig> {
        peakmail_net::Config::load(peakmail_net::Config::default_path())
            .map(|config| config.accounts)
            .unwrap_or_default()
    }

    /// Says something to whoever is looking, whether or not the status bar is.
    ///
    /// Writes the status line as before — it is still the right place for this
    /// when the bar is on — and additionally raises a toast when it is not. An
    /// action that reports only into hidden chrome is an action that, from the
    /// outside, did nothing.
    pub(crate) fn say(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        self.status = text.clone();
        self.raise_toast(text, false, cx);
    }

    /// Shows `text` at the bottom for a while, with a way to take back what it
    /// says if it can be.
    fn raise_toast(&mut self, text: String, undo: bool, cx: &mut Context<Self>) {
        self.toast = Some(Toast { text: text.into(), at: Instant::now(), undo });
        cx.notify();

        self.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_LINGER).await;
            this.update(cx, |this, cx| {
                if this.toast.as_ref().is_some_and(|toast| toast.at.elapsed() >= TOAST_LINGER) {
                    this.toast = None;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// The toast, when there is one and nothing else is showing it.
    fn render_toast(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<crate::ui::AnyElement> {
        // With the bar on, this would be the same sentence twice, a few
        // pixels apart.
        if self.settings.status_bar {
            return None;
        }
        let Toast { text, undo, .. } = self.toast.as_ref()?;
        Some(
            // The row it is centred in is as wide as the window, and a click
            // beside the toast is meant for what is underneath.
            div()
                .lets_through()
                .absolute()
                .bottom(px(18.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .enters("toast", Enter::Toast)
                        .max_w(px(480.))
                        .min_h(px(38.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl_4()
                        .when(*undo, |s| s.pr_1p5())
                        .when(!*undo, |s| s.pr_4())
                        .rounded(px(tokens::PANE_RADIUS))
                        .shadow(theme.menu_shadow())
                        .bg(theme.elevated)
                        .border_1()
                        .border_color(theme.border_subtle)
                        .text_color(theme.text)
                        // A whole sentence when that is what there is to say.
                        .py_2()
                        .child(div().flex_shrink().min_w_0().overflow_hidden().line_clamp(3).child(text.clone()))
                        .children(undo.then(|| {
                            div()
                                .id("toast-undo")
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .h(px(28.))
                                .px_2p5()
                                .rounded(px(tokens::CONTROL_RADIUS))
                                .cursor_pointer()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.accent)
                                .hover(|s| s.bg(theme.hover))
                                .pressed(|s| s.bg(theme.selected))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toast = None;
                                    this.undo_last_move(cx);
                                }))
                                .child(tr("Undo"))
                        })),
                )
                .into_any_element(),
        )
    }

    /// Whether `message` is one of those on screen in the reader.
    pub(crate) fn shows(&self, message: MessageId) -> bool {
        self.open.iter().chain(self.thread.iter()).any(|open| open.envelope.id == message)
    }

    /// The open message's attachments that actually have bytes.
    ///
    /// Embedded images are left out for the same reason the chips leave them
    /// out — they are already in the body — and so is anything past the size
    /// cap, which kept its name and nothing else.
    ///
    /// With a whole conversation in the reader, the files are those of the
    /// newest message that has any: the row shows a paperclip for all of them,
    /// and the message on top is usually a reply without the file.
    fn open_attachments(&self) -> Option<(MessageId, Vec<(usize, String)>)> {
        let open = self.open.as_ref()?;
        let shown: &[OpenMessage] = if self.showing_thread() { &self.thread } else { &[] };
        let open = std::iter::once(open)
            .chain(shown.iter().rev())
            .find(|message| message.body.files().next().is_some())
            .unwrap_or(open);
        let files = open
            .body
            // Not filtered by what is stored any more: an attachment past
            // the size cap can be fetched from the server, and leaving it out
            // here is what made "too large to store" mean "gone".
            .files()
            .map(|(index, attachment)| (index, attachment.name.clone()))
            .collect();
        Some((open.envelope.id, files))
    }

    /// Writes every attachment on the open message to Downloads, and shows
    /// them in Finder.
    ///
    /// Finder coming forward with the files selected is the whole point of the
    /// reveal: it is confirmation that cannot be missed, on a machine where
    /// the status line this used to write to is hidden by default.
    fn save_attachments_action(
        &mut self,
        _: &SaveAttachments,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((message, files)) = self.open_attachments() else {
            self.say(tr("Open a message first"), cx);
            return;
        };
        if files.is_empty() {
            self.say(tr("Nothing to save: this message has no stored attachments"), cx);
            return;
        }

        log::debug!("saving {} attachment(s) of message {}", files.len(), message.0);
        let store = self.store.clone();
        let accounts = self.account_configs();
        let count = files.len();

        // Every chip this touches goes inert for the duration, which is also
        // what stops a second ⌘⇧S starting the same downloads again. No
        // percentage: one meter across several files would be measuring a
        // total nothing on screen represents.
        if files.iter().any(|(index, _)| self.attachment_busy(message, *index)) {
            self.say(tr("Already saving"), cx);
            return;
        }
        self.next_attachment_claim += 1;
        let claim = self.next_attachment_claim;
        for (index, _) in &files {
            self.attachment_progress
                .insert((message, *index), AttachmentLoad { claim, fraction: 0. });
        }
        let claimed: Vec<usize> = files.iter().map(|(index, _)| *index).collect();
        let meter = Arc::new(AtomicU64::new(0));
        if let Some((index, _)) = files.first() {
            self.note_attachment(message, *index, tr("Saving\u{2026}"), NoteTone::Working, cx);
        }

        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let mut paths = Vec::new();
                    let mut failures = Vec::new();
                    for (index, name) in files {
                        let fetched = Self::attachment_bytes_anywhere(
                            store.clone(),
                            accounts.clone(),
                            message,
                            index,
                            meter.clone(),
                        )
                        .await
                        .and_then(|bytes| write_to_downloads(&name, &bytes));
                        match fetched {
                            Ok(path) => paths.push(path),
                            Err(e) => failures.push(format!("{name}: {e:#}")),
                        }
                    }
                    (paths, failures)
                })
                .await;

            let (paths, failures) = saved;
            this.update(cx, |this, cx| {
                // The chip that said it was saving says how that went, or it
                // would go on saying so.
                if let Some(first) = claimed.first() {
                    let (text, tone) = match failures.is_empty() {
                        true => (tr("Saved to Downloads"), NoteTone::Done),
                        false => (tr("Could not save"), NoteTone::Failed),
                    };
                    this.note_attachment(message, *first, text, tone, cx);
                }
                for index in claimed {
                    this.release_attachment(message, index, claim, cx);
                }
                for failure in &failures {
                    log::warn!("could not save attachment — {failure}");
                }
                if paths.is_empty() {
                    this.say(trf("Could not save: {reasons}", &[("reasons", &failures.join("; "))]), cx);
                    return;
                }

                let said = match failures.is_empty() {
                    true => trf("Saved {count} to Downloads", &[("count", &count)]),
                    false => trf(
                        "Saved {saved} of {count} to Downloads",
                        &[("saved", &paths.len()), ("count", &count)],
                    ),
                };
                this.say(said, cx);
                // One reveal for all of them, so Finder opens once with the
                // whole set selected rather than once per file.
                reveal(&paths, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Quick Looks the open message's first attachment.
    fn preview_attachment_action(
        &mut self,
        _: &PreviewAttachment,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((message, files)) = self.open_attachments() else {
            self.say(tr("Open a message first"), cx);
            return;
        };
        let Some((index, name)) = files.into_iter().next() else {
            self.say(tr("Nothing to preview: this message has no stored attachments"), cx);
            return;
        };
        self.preview_attachment(message, index, name, cx);
    }

    /// Says on the chip itself what just happened to an attachment.
    ///
    /// `status` is not enough. It is the only channel these two had, and the
    /// status bar it writes to is off by default — so an attachment that could
    /// not be opened failed in complete silence, which is indistinguishable
    /// from a click that never landed. The note goes where the pointer already
    /// is.
    ///
    /// It also acknowledges the click before the work is done: reading a large
    /// attachment out of the store and writing it to disk takes long enough to
    /// look like nothing happening.
    pub(crate) fn note_attachment(
        &mut self,
        message: MessageId,
        index: usize,
        text: impl Into<String>,
        tone: NoteTone,
        cx: &mut Context<Self>,
    ) {
        self.attachment_note = Some(AttachmentNote {
            message,
            index,
            text: text.into(),
            tone,
        });
        cx.notify();

        // A note that stays forever becomes part of the chip. Failures linger
        // longest, because they are the ones worth reading twice.
        let linger = match tone {
            NoteTone::Working => return,
            NoteTone::Done => Duration::from_secs(4),
            NoteTone::Failed => Duration::from_secs(12),
        };
        self.attachment_note_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(linger).await;
            this.update(cx, |this, cx| {
                if this.attachment_note.as_ref().is_some_and(|n| {
                    n.message == message && n.index == index
                }) {
                    this.attachment_note = None;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Clears a note, if it is still the one this attachment put there.
    fn clear_attachment_note(&mut self, message: MessageId, index: usize, cx: &mut Context<Self>) {
        if self
            .attachment_note
            .as_ref()
            .is_some_and(|n| n.message == message && n.index == index)
        {
            self.attachment_note = None;
            cx.notify();
        }
    }

    /// Shows an attachment in Quick Look.
    ///
    /// The other half of what an attachment is for. Saving answers "I want to
    /// keep this"; most of the time the question is "what is it", and the
    /// answer should not require a trip through the Downloads folder and back.
    ///
    /// Quick Look rather than `open`, which is the distinction the whole of
    /// [`Workspace::save_attachment`] rests on: `qlmanage` renders the file in
    /// the system's own previewer instead of handing it to whichever
    /// application claims the extension. A crafted attachment does not get to
    /// choose what processes it, which is the property worth keeping. It is
    /// not nothing — Quick Look has had its own holes — but it is a far
    /// smaller surface than every installed app that ever registered a type.
    ///
    /// The bytes have to reach the filesystem for this, since Quick Look takes
    /// a path. They go to a private directory this process owns, readable by
    /// nobody else, and are deleted as soon as the preview closes.
    #[cfg(target_os = "macos")]
    pub fn preview_attachment(
        &mut self,
        message: MessageId,
        index: usize,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let store = self.store.clone();
        let accounts = self.account_configs();
        log::debug!("preview attachment {index} of message {}", message.0);
        self.note_attachment(message, index, tr("Opening\u{2026}"), NoteTone::Working, cx);

        self.with_attachment_progress(message, index, cx, move |cx, meter, _, claim| {
        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn(async move {
                    let bytes =
                        Self::attachment_bytes_anywhere(store, accounts, message, index, meter)
                            .await?;
                    write_to_preview_dir(&name, &bytes)
                })
                .await;

            let path = match prepared {
                Ok(path) => path,
                Err(e) => return Self::report_attachment_failure(&this, cx, message, index, e),
            };

            let started = std::process::Command::new(QUICK_LOOK)
                .arg("-p")
                .arg(&path)
                // qlmanage narrates to both streams whatever happens.
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();

            let mut child = match started {
                Ok(child) => child,
                Err(e) => {
                    clear_preview_dir(&path);
                    return Self::report_attachment_failure(
                        &this,
                        cx,
                        message,
                        index,
                        anyhow::Error::new(e).context("could not start Quick Look"),
                    );
                }
            };

            // The download is over and the panel is up, so the chip is done
            // being busy. Released here rather than when this task ends,
            // because this task goes on to outlive the preview window — a bar
            // still sweeping behind a document you are already reading is the
            // chip describing work that finished.
            this.update(cx, |this, cx| {
                this.release_attachment(message, index, claim, cx);
                this.clear_attachment_note(message, index, cx);
            })
            .ok();

            // Polled rather than waited on. Waiting holds a thread for as long
            // as somebody leaves the preview open, which for a long read is
            // minutes — and the executor's threads are how the rest of the app
            // fetches mail.
            loop {
                cx.background_executor().timer(PREVIEW_POLL).await;
                match child.try_wait() {
                    Ok(None) => continue,
                    // Gone, or unwaitable. Either way there is nothing left to
                    // wait for and the file should not outlive it.
                    Ok(Some(_)) | Err(_) => break,
                }
            }
            clear_preview_dir(&path);
        })
        });
    }

    /// Shows a picture over the window, and saves anything else, where there is
    /// no Quick Look to show it with.
    ///
    /// The other way out for a file would be `xdg-open`, and that is exactly the thing
    /// [`Workspace::save_attachment`] is there not to do: it picks a program
    /// by what the attachment says it is. So a click puts the file in front of
    /// you, and opening it stays your decision.
    #[cfg(not(target_os = "macos"))]
    pub fn preview_attachment(
        &mut self,
        message: MessageId,
        index: usize,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let mime = self
            .open
            .iter()
            .chain(self.thread.iter())
            .find(|open| open.envelope.id == message)
            .and_then(|open| open.body.attachments.get(index))
            .map(|file| file.mime.clone())
            .unwrap_or_default();
        if !crate::peek::may_be_picture(&mime, &name) {
            self.save_attachment(message, index, name, cx);
            return;
        }

        // The small one under the pointer, which the large one replaces.
        self.peek.close();
        let store = self.store.clone();
        let accounts = self.account_configs();
        self.note_attachment(message, index, tr("Opening\u{2026}"), NoteTone::Working, cx);
        self.with_attachment_progress(message, index, cx, move |cx, meter, _, claim| {
            cx.spawn(async move |this, cx| {
                let title = name.clone();
                let opened = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes =
                            Self::attachment_bytes_anywhere(store, accounts, message, index, meter).await?;
                        anyhow::Ok(crate::peek::Viewer::open(message, index, &mime, title, bytes))
                    })
                    .await;
                match opened {
                    Ok(viewer) => {
                        this.update(cx, |this, cx| {
                            this.release_attachment(message, index, claim, cx);
                            this.clear_attachment_note(message, index, cx);
                            match viewer {
                                Some(viewer) => {
                                    this.viewer = Some(viewer);
                                    cx.notify_panes(panes::OVERLAY);
                                }
                                // Called a picture, and not one that can be drawn.
                                None => this.save_attachment(message, index, name, cx),
                            }
                        })
                        .ok();
                    }
                    Err(e) => Self::report_attachment_failure(&this, cx, message, index, e),
                }
            })
        });
    }

    /// Says why an attachment did not open, on the chip and in the log.
    ///
    /// Both, because the chip has room for a few words and the reason is
    /// sometimes a chain of them.
    fn report_attachment_failure(
        this: &crate::ui::WeakEntity<Self>,
        cx: &mut crate::ui::AsyncApp,
        message: MessageId,
        index: usize,
        error: anyhow::Error,
    ) {
        log::warn!("attachment {index} of message {}: {error:#}", message.0);
        this.update(cx, |this, cx| {
            this.say(trf("Could not open: {error}", &[("error", &format!("{error:#}"))]), cx);
            this.note_attachment(message, index, tr("Could not open"), NoteTone::Failed, cx);
        })
        .ok();
    }

    /// Writes an attachment to the Downloads folder and reveals it.
    ///
    /// Saving rather than opening: handing bytes that arrived in an email
    /// straight to whatever application claims the extension is how a mail
    /// client becomes an attack surface. Revealing in Finder puts the decision
    /// to open it back where it belongs.
    pub fn save_attachment(
        &mut self,
        message: MessageId,
        index: usize,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let store = self.store.clone();
        let accounts = self.account_configs();
        log::debug!("save attachment {index} of message {}", message.0);
        self.note_attachment(message, index, tr("Saving\u{2026}"), NoteTone::Working, cx);

        // Saving ends when the file is written, so the chip is released by the
        // task finishing and this needs no claim of its own.
        self.with_attachment_progress(message, index, cx, move |cx, meter, _, _claim| {
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let bytes =
                        Self::attachment_bytes_anywhere(store, accounts, message, index, meter)
                            .await?;
                    write_to_downloads(&name, &bytes)
                })
                .await;

            match saved {
                Ok(path) => {
                    this.update(cx, |this, cx| {
                        this.say(trf("Saved to {path}", &[("path", &path.display())]), cx);
                        this.note_attachment(
                            message,
                            index,
                            tr("Saved to Downloads"),
                            NoteTone::Done,
                            cx,
                        );
                        // Reveal rather than open, for the reason above.
                        reveal(std::slice::from_ref(&path), cx);
                    })
                    .ok();
                }
                Err(e) => Self::report_attachment_failure(&this, cx, message, index, e),
            }
        })
        });
    }

    fn select_all_messages_action(
        &mut self,
        _: &SelectAllMessages,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_all_messages(cx);
    }

    fn extend_next(&mut self, _: &ExtendNext, _: &mut Window, cx: &mut Context<Self>) {
        self.extend_to(self.step(true), cx);
    }

    fn extend_prev(&mut self, _: &ExtendPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.extend_to(self.step(false), cx);
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
    }

    fn toggle_status_bar(&mut self, _: &ToggleStatusBar, _: &mut Window, cx: &mut Context<Self>) {
        self.settings.status_bar = !self.settings.status_bar;
        // Remembered, because a readout you turned on to watch something is
        // one you want to still be there next time you look.
        self.persist_settings(cx);
        cx.notify();
    }

    fn toggle_unified_inbox(
        &mut self,
        _: &ToggleUnifiedInbox,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_unified_inbox_now(cx);
    }


    /// Shows or hides the sidebar's "All Mail" row.
    /// Flips the standing answer on remote images.
    ///
    /// Turning it on loads what is on screen straight away rather than at the
    /// next message: the answer to "show me the images" is these images.
    pub fn toggle_remote_images_now(&mut self, cx: &mut Context<Self>) {
        let on = !self.settings.load_remote_images;
        self.settings.load_remote_images = on;
        self.images.set_always(on);

        self.status = match on {
            true => tr("Images in messages will load").into(),
            false => tr("Images will be blocked until asked for").into(),
        };

        if on {
            self.load_remote_images(cx);
        }
        self.persist_settings(cx);
        cx.notify();
    }

    pub fn toggle_unified_inbox_now(&mut self, cx: &mut Context<Self>) {
        self.settings.unified_inbox = !self.settings.unified_inbox;
        self.status = match self.settings.unified_inbox {
            true => tr("All Mail shown").into(),
            false => tr("All Mail hidden").into(),
        };
        self.leave_hidden_scope(cx);
        self.persist_settings(cx);
        cx.notify();
    }

    /// Moves off the unified view when the sidebar no longer offers it.
    ///
    /// Hiding the row you are standing on would leave the list showing every
    /// account with nothing selected and no way back to it — a state the
    /// sidebar cannot explain and the user cannot leave except by picking
    /// another folder, which is what this does for them.
    fn leave_hidden_scope(&mut self, cx: &mut Context<Self>) {
        if self.settings.unified_inbox || self.scope != Scope::Everything {
            return;
        }
        let Some(inbox) = self.mailboxes.iter().find(|m| m.role == MailboxRole::Inbox) else {
            // No inbox yet — a first run, mid-sync. The folders arriving is
            // what calls this again.
            return;
        };
        self.select_scope(Scope::Mailbox(inbox.id), cx);
    }

    /// Opens whatever was folded over a folder, so the sidebar can show it.
    ///
    /// Its ancestors are its own path with the last segment removed, one
    /// segment at a time — the account's other folders are not consulted,
    /// because a container that only exists as a prefix has the same identity
    /// either way.
    fn reveal_mailbox(&mut self, id: MailboxId, cx: &mut Context<Self>) {
        let Some(mailbox) = self.mailboxes.iter().find(|m| m.id == id) else { return };
        let Some(account) = self.accounts.iter().find(|a| a.id == mailbox.account_id) else {
            return;
        };
        let (email, path) = (account.email.clone(), mailbox.path.clone());

        let mut changed = self.settings.sidebar.account_collapsed(&email);
        if changed {
            self.settings.sidebar.toggle_account(&email);
        }

        // Every prefix of the path, however the server spells its delimiter:
        // one of the two characters is the separator and the other cannot
        // appear where this would matter.
        let mut ancestor = path.as_str();
        while let Some((parent, _)) = ancestor.rsplit_once(['/', '.']) {
            if self.settings.sidebar.folder_collapsed(&email, parent) {
                self.settings.sidebar.toggle_folder(&email, parent);
                changed = true;
            }
            ancestor = parent;
        }

        if changed {
            self.persist_settings(cx);
        }
    }

    /// Folds an account's folder list away, or brings it back.
    pub fn toggle_account_collapsed(&mut self, email: &str, cx: &mut Context<Self>) {
        self.settings.sidebar.toggle_account(email);
        self.persist_settings(cx);
        cx.notify();
    }

    /// Folds one folder's children away, or brings them back.
    pub fn toggle_folder_collapsed(&mut self, email: &str, path: &str, cx: &mut Context<Self>) {
        self.settings.sidebar.toggle_folder(email, path);
        self.persist_settings(cx);
        cx.notify();
    }

    fn copy_sender(&mut self, _: &CopySender, _: &mut Window, cx: &mut Context<Self>) {
        let Some(envelope) = self.selected_envelope() else { return };
        let addr = envelope.from.addr.clone();
        cx.write_to_clipboard(crate::ui::ClipboardItem::new_string(addr.clone()));
        self.status = trf("Copied {addr}", &[("addr", &addr)]);
        cx.notify();
    }

    /// Sends what the local store owes the server, a moment from now.
    ///
    /// Called by every action that changes something a server also knows
    /// about. The delay is a debounce, not politeness: mail actions come in
    /// bursts — archive, archive, archive down a list — and each one replacing
    /// the last pending send is what turns the burst into a single connection
    /// carrying a single command.
    ///
    /// Nothing here reports success. A change that reached the server is the
    /// expected outcome and does not deserve to overwrite the status bar; only
    /// a failure interrupts.
    pub fn schedule_push(&mut self, cx: &mut Context<Self>) {
        const DEBOUNCE: Duration = Duration::from_secs(3);

        // The demo's changes have no server to go to. They stay queued in its
        // store, which is thrown away with it.
        if self.demo {
            return;
        }

        self.push_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;

            let store = match this.update(cx, |this, _| this.store.clone()) {
                Ok(store) => store,
                Err(_) => return,
            };

            // Said out loud only once there is something to say. Most
            // presses of `e` owe the server one command and are gone before
            // the eye finds the sidebar; an archive of forty messages over a
            // slow connection is the case this exists for.
            let owed = {
                let store = match this.update(cx, |this, _| this.store.clone()) {
                    Ok(store) => store,
                    Err(_) => return,
                };
                cx.background_executor()
                    .spawn(async move { pending_everywhere(&store) })
                    .await
            };

            if owed > 0 {
                this.update(cx, |this, cx| {
                    this.activities.begin(
                        ActivityKind::Push,
                        match owed {
                            n => trn(n, "Sending {n} change\u{2026}", "Sending {n} changes\u{2026}"),
                        },
                    );
                    cx.notify();
                })
                .ok();
            }

            let failures = cx
                .background_executor()
                .spawn(async move {
                    // Read here rather than held on the workspace: the file is
                    // the truth about which accounts exist, and it can have
                    // changed since launch.
                    let Ok(config) = Config::load(Config::default_path()) else {
                        return Vec::new();
                    };

                    let mut failures = Vec::new();
                    for account in &config.accounts {
                        match peakmail_net::push_account(store.clone(), account).await {
                            Ok(Some(report)) if report.failed > 0 => {
                                failures.push(format!("{}: {}", account.name, describe_push(&report)));
                            }
                            Ok(_) => {}
                            Err(e) => {
                                failures.push(format!("{}: {e:#}", account.name));
                            }
                        }
                    }
                    failures
                })
                .await;

            this.update(cx, |this, cx| {
                this.activities.end(ActivityKind::Push);
                this.refresh_drafts(cx);
                // A draft filed or removed on the server changes its folder.
                this.refresh_folders_async(cx);
                // Not while a sync is talking: it is drawing the same queue
                // down and its own report is the more complete one.
                if !failures.is_empty() && !this.syncing {
                    this.status = failures.join(" \u{00b7} ");
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Everything: the folder list, and every folder in it.
    fn sync(&mut self, _: &Sync, _: &mut Window, cx: &mut Context<Self>) {
        self.start_sync(SyncMode::Everything, cx);
    }

    /// Just the inboxes, which is what "is there anything new" means.
    fn get_new_mail(&mut self, _: &GetNewMail, _: &mut Window, cx: &mut Context<Self>) {
        self.start_sync(SyncMode::Inboxes, cx);
    }

    /// Opens an idle connection per account, so mail arrives without being
    /// asked for.
    ///
    /// Started once, after the configuration is known. Each watcher runs until
    /// its task is dropped, reconnecting and backing off on its own — the
    /// workspace's only job is to sync when one says something changed.
    pub fn start_watching(&mut self, cx: &mut Context<Self>) {
        if self.demo {
            return;
        }
        let Ok(config) = Config::load(Config::default_path()) else { return };

        // Rebuilt when the accounts change rather than started once: one added
        // in Settings has to be watched too, one removed has to stop being, and
        // one that signs in another way now cannot be watched the old way.
        if self.watched == config.accounts {
            return;
        }
        self.watched = config.accounts.clone();
        self.watch_tasks.clear();
        self.watch_sync_task = None;

        for account in config.accounts {
            // By address, which is what a sync is asked for by: an account's
            // name is a label and two accounts may share one.
            let name = account_key(&account.email);
            let host = account.imap_host.clone();
            let store = self.store.clone();
            let (tx, rx) = smol::channel::unbounded::<peakmail_net::WatchEvent>();

            self.watch_tasks.push(cx.spawn(async move |this, cx| {
                let executor = cx.background_executor().clone();
                let watcher = cx.background_executor().spawn(async move {
                    peakmail_net::watch(
                        account,
                        store,
                        move |event| {
                            // Unbounded, so this only fails once the receiver
                            // is gone — which is the app shutting down.
                            let _ = tx.try_send(event);
                        },
                        crate::ui::any_showing,
                        move |after| {
                            let executor = executor.clone();
                            Box::pin(async move { executor.timer(after).await })
                        },
                    )
                    .await;
                });

                while let Ok(event) = rx.recv().await {
                    let handled = this.update(cx, |this, cx| this.watch_event(&name, &host, event, cx));
                    if handled.is_err() {
                        break;
                    }
                }

                // Holds the watcher for as long as this task lives; dropping
                // the task drops both.
                drop(watcher);
            }));
        }
    }

    /// Has every account watched afresh from the next sync on.
    ///
    /// For one that was signed in to again. Its watcher may be an hour from
    /// the next attempt, after a login that was refused, and it would show no
    /// new mail until then.
    pub(crate) fn watch_afresh(&mut self) {
        self.watched.clear();
    }

    /// What to do about something a watcher said.
    fn watch_event(&mut self, account: &str, host: &str, event: peakmail_net::WatchEvent, cx: &mut Context<Self>) {
        use peakmail_net::WatchEvent;

        match event {
            // Connected and logged in, which is the answer to whatever the
            // sidebar was saying was wrong.
            WatchEvent::Watching => {
                if self.account_problems.get(account).is_some_and(|problem| !problem.slowed) {
                    self.account_problems.remove(account);
                    cx.notify();
                }
            }
            WatchEvent::Polling => {}

            // Here already, and announced before the rest is looked into.
            WatchEvent::Arrived { mail, count } => {
                if self.settings.notify_mail {
                    self.announce(&crate::notify::banners(&mail, count));
                }
                self.refresh_folders_async(cx);
                self.reload(cx);
            }
            WatchEvent::Caught(news) => {
                let slowed = self.account_problems.get(account).is_some_and(|problem| problem.slowed);
                if news.slowed {
                    self.account_problems.insert(account.to_string(), AccountProblem::slowed(host.to_string()));
                } else if slowed {
                    self.account_problems.remove(account);
                }
                if news.slowed != slowed {
                    cx.notify();
                }
                if !news.is_empty() {
                    self.refresh_folders_async(cx);
                    self.reload(cx);
                    self.mail_came(news.ingested, cx);
                }
            }
            WatchEvent::FoldersChanged => self.sync_everything_soon(cx),

            WatchEvent::Changed => self.sync_soon(account.to_string(), cx),

            // Logged, and shown only once it has gone on a while. A watcher
            // retrying is normal on any machine that sleeps, and a sidebar
            // reporting every one would be reporting the weather — but by the
            // time the backoff has grown past a minute it has failed four or
            // five times running, and that is an account not getting mail.
            WatchEvent::Retrying { after, reason } => {
                log::info!("{account}: retrying in {}s ({reason})", after.as_secs());
                if after >= Duration::from_secs(60) {
                    self.account_problems.insert(account.to_string(), AccountProblem::unreachable(reason));
                    cx.notify();
                }
            }

            // Shown at once: nothing will change until somebody fixes the
            // password, and the watcher has stopped trying so as not to get
            // the address banned.
            WatchEvent::Refused { after, reason } => {
                log::warn!("{account}: login refused, next try in {}m ({reason})", after.as_secs() / 60);
                self.account_problems.insert(account.to_string(), AccountProblem::refused(reason));
                cx.notify();
            }
        }
    }

    /// What follows once mail, or word of what was done to it elsewhere, is
    /// here: everything besides the list and the folders that is made of it.
    fn mail_came(&mut self, ingested: Vec<MessageId>, cx: &mut Context<Self>) {
        // Some may have been begun, sent or discarded elsewhere.
        self.refresh_drafts(cx);
        // The people index grew in the same transactions as the mail.
        crate::clients::mail_changed(cx);
        // Rules run whether or not the sync was asked for: an extension that
        // classifies mail should classify the mail that arrived while you were
        // watching it arrive.
        self.extensions_on_messages(ingested, cx);
        // And the Priority sort, on whatever came in, and the reminders, some
        // of which it may have answered.
        self.sort_new_mail(cx);
        self.check_follow_ups(cx);
    }

    /// Syncs an account's inbox shortly, once, however many times this is
    /// asked.
    ///
    /// A server that has just taken delivery of five messages says so five
    /// times. The delay is what turns that into one sync — of that account.
    /// It used to sync every account's inbox, which with ten accounts meant
    /// ten logins every time any one of them so much as had a flag change,
    /// including the ones this client made itself. A shared mail host counts
    /// those, and bans an address that makes too many.
    fn sync_soon(&mut self, account: String, cx: &mut Context<Self>) {
        const SETTLE: Duration = Duration::from_secs(2);

        self.pending_syncs.insert(account);
        self.watch_sync_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            this.update(cx, |this, cx| this.run_pending_syncs(cx)).ok();
        }));
    }

    /// Syncs the inboxes watchers have asked about, unless a sync is running
    /// — in which case its end comes back here.
    fn run_pending_syncs(&mut self, cx: &mut Context<Self>) {
        if !self.syncing && std::mem::take(&mut self.sync_again) {
            self.sync_everything_soon(cx);
            return;
        }
        if self.syncing || self.pending_syncs.is_empty() {
            return;
        }
        let accounts = std::mem::take(&mut self.pending_syncs);
        // The server said mail arrived. Mail arrives in an inbox, so that is
        // all this looks at.
        self.start_sync_of(SyncMode::Inboxes, Some(accounts), cx);
    }

    /// Syncs every account now, or as soon as the sync that is running ends.
    pub(crate) fn sync_everything_soon(&mut self, cx: &mut Context<Self>) {
        if self.syncing {
            self.sync_again = true;
            return;
        }
        self.start_sync(SyncMode::Everything, cx);
    }

    /// Why there is nothing to show although an account is set up: its mail is
    /// on the way (`true`, with how far along it is), or could not be had
    /// (`false`, with the reason).
    pub(crate) fn waiting_for_mail(&self) -> Option<(bool, String)> {
        let account = match self.scope {
            Scope::Account(id) => Some(id),
            Scope::Mailbox(id) => {
                self.mailboxes.iter().find(|m| m.id == id).map(|m| m.account_id)
            }
            Scope::Everything => None,
            Scope::Drafts => return None,
        };
        let email = account
            .and_then(|id| self.accounts.iter().find(|a| a.id == id))
            .map(|account| account_key(&account.email));
        let problem = match &email {
            Some(email) => self.account_problems.get(email),
            None => self.account_problems.values().next(),
        };
        match (self.syncing, problem) {
            (true, _) => still_to_come(self.scope, &self.mailboxes).then(|| (true, self.status.clone())),
            // A slow server's mail is here all the same.
            (false, Some(problem)) if !problem.slowed => Some((false, problem.summary())),
            (false, _) => None,
        }
    }

    /// The folder being looked at, when the view is one folder.
    ///
    /// `None` in the unified view and in an account view: "older" only means
    /// something against a single folder's UIDs, and a button that quietly
    /// backfilled whichever folder it guessed would be worse than no button.
    pub fn open_mailbox(&self) -> Option<&Mailbox> {
        match self.scope {
            Scope::Mailbox(id) => self.mailboxes.iter().find(|m| m.id == id),
            _ => None,
        }
    }

    fn load_older_action(&mut self, _: &LoadOlder, _: &mut Window, cx: &mut Context<Self>) {
        self.load_older(cx);
    }

    /// Says which accounts have mail here and no settings to sync it with.
    ///
    /// The two are kept apart, so the settings can be lost and the mail not.
    /// The app then looks as it always did and never hears from the server,
    /// which nothing on screen would otherwise explain.
    pub(crate) fn note_missing_accounts(&mut self, cx: &mut Context<Self>) {
        if self.demo {
            return;
        }
        let Ok(config) = Config::load(Config::default_path()) else { return };
        let missing = accounts_without_settings(&self.accounts, &config.accounts);
        if missing.is_empty() {
            return;
        }
        for email in &missing {
            log::warn!("an account with mail here is not in accounts.toml, so it is not synced");
            self.account_problems.insert(account_key(email), AccountProblem::unreachable(not_set_up(email)));
        }
        self.say(not_set_up(&missing[0]), cx);
    }

    /// Fetches the next batch of mail older than anything stored here.
    pub fn load_older(&mut self, cx: &mut Context<Self>) {
        if self.backfilling {
            return;
        }
        let Some(mailbox) = self.open_mailbox().cloned() else {
            self.say(tr("Open a folder first \u{2014} \"older\" is per folder"), cx);
            return;
        };

        let config = match Config::load(Config::default_path()) {
            Ok(config) => config,
            Err(e) => {
                self.say(trf("Could not read accounts.toml: {e}", &[("e", &e)]), cx);
                return;
            }
        };

        let Some(account) = self.accounts.iter().find(|a| a.id == mailbox.account_id).cloned()
        else {
            return;
        };
        let Some(config) = config
            .accounts
            .into_iter()
            .find(|a| a.email.eq_ignore_ascii_case(&account.email))
        else {
            self.say(not_set_up(&account.email), cx);
            return;
        };

        self.backfilling = true;
        self.activities
            .begin(ActivityKind::Backfill, trf("Fetching older {folder}\u{2026}", &[("folder", &mailbox.name)]));
        self.status = trf("Fetching older {folder}\u{2026}", &[("folder", &mailbox.name)]);
        cx.notify();

        let store = self.store.clone();
        let path = mailbox.path.clone();
        let (mailbox_id, account_id) = (mailbox.id, mailbox.account_id);

        let label = trf("Fetching older {folder}\u{2026}", &[("folder", &mailbox.name)]);
        let (tx, rx) = smol::channel::unbounded::<f32>();

        self.backfill_task = Some(cx.spawn(async move |this, cx| {
            let work = cx.background_executor().spawn(async move {
                peakmail_net::backfill(
                    store,
                    &config,
                    &path,
                    mailbox_id,
                    account_id,
                    BACKFILL_BATCH,
                    move |fraction| {
                        let _ = tx.try_send(fraction);
                    },
                )
                .await
            });

            // The search says exactly how many messages are coming, so this
            // bar fills rather than sweeping. Drained until the sender is
            // dropped, which is when the work has finished.
            while let Ok(fraction) = rx.recv().await {
                this.update(cx, |this, cx| {
                    this.activities.update(
                        ActivityKind::Backfill,
                        label.clone(),
                        Some(fraction),
                    );
                    cx.notify();
                })
                .ok();
            }

            let result = work.await;

            this.update(cx, |this, cx| {
                this.backfilling = false;
                this.activities.end(ActivityKind::Backfill);
                let said = match &result {
                    Ok(report) => describe_backfill(report),
                    Err(e) => trf("Could not fetch older mail: {error}", &[("error", &format!("{e:#}"))]),
                };
                this.say(said, cx);
                // The folder is still short of what the server has, and none
                // of it is older: it is newer, or in between, and a sync is
                // what brings that.
                if result.as_ref().is_ok_and(|report| report.fetched == 0) {
                    this.sync_everything_soon(cx);
                }

                this.refresh_folders_async(cx);
                // The cursor stays where it is: the new mail lands below
                // everything on screen, and jumping to it would move someone
                // away from what they were reading to show them a decade-old
                // message.
                this.reload(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Runs an IMAP sync for every configured account.
    ///
    /// The network work happens on a background thread and reports progress
    /// through a channel; the foreground task does nothing but copy those
    /// messages into the status bar. Nothing here can block a frame.
    pub fn start_sync(&mut self, mode: SyncMode, cx: &mut Context<Self>) {
        self.start_sync_of(mode, None, cx);
    }

    /// Syncs some accounts, by address, or every account with `None`.
    pub(crate) fn start_sync_of(
        &mut self,
        mode: SyncMode,
        only: Option<std::collections::BTreeSet<String>>,
        cx: &mut Context<Self>,
    ) {
        if self.demo {
            // Only ever asked for by a person here — launch and the watchers
            // do not start one in the demo — so it gets an answer they see.
            if only.is_none() {
                self.say(tr("The demo mailbox has no server to check"), cx);
            }
            return;
        }
        if self.syncing {
            self.status = tr("Already syncing").into();
            cx.notify();
            return;
        }

        let mut config = match Config::load(Config::default_path()) {
            Ok(config) => config,
            Err(e) => {
                self.status = trf("Could not read accounts.toml: {e}", &[("e", &e)]);
                cx.notify();
                return;
            }
        };

        if config.accounts.is_empty() {
            self.status =
                trf(
                "No accounts configured \u{2014} press {key} to add one",
                &[("key", &crate::keys::native("cmd-,"))],
            );
            cx.notify();
            return;
        }

        config.accounts = accounts_to_sync(config.accounts, only.as_ref(), &self.account_problems, Instant::now());
        match only {
            Some(_) if config.accounts.is_empty() => return,
            Some(_) => {}
            // Every account is about to be looked at, which covers whatever
            // the watchers were waiting on.
            None => {
                self.pending_syncs.clear();
                // Now rather than once this is over: the first sync of an
                // account just added goes through its whole mailbox, and mail
                // that comes meanwhile would not be seen for as long.
                self.start_watching(cx);
            }
        }

        // Named for what it is doing, because the two take very different
        // amounts of time and the strip at the foot of the sidebar is the
        // only thing that says which one is running.
        let label = match mode {
            SyncMode::Everything => tr("Syncing\u{2026}"),
            SyncMode::Inboxes => tr("Checking for new mail\u{2026}"),
        };
        self.syncing = true;
        self.status = label.into();
        self.activities.begin(ActivityKind::Sync, label);
        self.sync_flow.begin();
        self.start_sync_flow_tick(cx);
        cx.notify();

        let store = self.store.clone();
        let (tx, rx) = smol::channel::unbounded::<SyncUpdate>();

        self.sync_task = Some(cx.spawn(async move |this, cx| {
            let accounts = config.accounts.len();
            // Named in the status line only when there is more than one, and
            // now that there is: the accounts run at the same time, so
            // "Syncing INBOX" on its own no longer says whose inbox.
            let name_them = accounts > 1;

            // One task per account rather than a loop over them. They are
            // different servers with no bearing on each other, and running
            // them one after another means every account waits for the
            // slowest one ahead of it.
            let workers: Vec<_> = config
                .accounts
                .into_iter()
                .enumerate()
                .map(|(index, account)| {
                    let store = store.clone();
                    let tx = tx.clone();

                    cx.background_executor().spawn(async move {
                        let name = account.name.clone();
                        let key = account_key(&account.email);
                        let label = name_them.then(|| name.clone());
                        // Held across the callbacks because a step that cannot
                        // say where it is should leave the bar where the last
                        // one put it, not send it back to sweeping.
                        let mut fraction = None;

                        let email = account.email.clone();
                        let slowed_key = key.clone();

                        let result = peakmail_net::sync_account(store, account, mode, move |progress| {
                            if let Some(within) = fraction_within_account(&progress) {
                                fraction = Some(within);
                            }

                            // `try_send` on an unbounded channel only fails
                            // once the receiver is gone, in which case the UI
                            // has moved on and the update is not wanted.
                            let _ = tx.try_send(SyncUpdate {
                                account: index,
                                label: describe_progress(&progress, label.as_deref()),
                                fraction,
                                changed: matches!(
                                    progress,
                                    Progress::Fetched { .. } | Progress::Changed
                                ),
                                folder: folder_step(&progress, &email),
                                folders: folder_total(&progress),
                                banners: match &progress {
                                    Progress::Arrived { mail, count } => {
                                        crate::notify::banners(mail, *count)
                                    }
                                    _ => Vec::new(),
                                },
                                slowed: match &progress {
                                    Progress::Slowed { host } => {
                                        Some((slowed_key.clone(), host.clone()))
                                    }
                                    _ => None,
                                },
                            });
                        })
                        .await;

                        // Whether the server refused the login is decided
                        // here, while the error still has its type; past this
                        // it is a sentence.
                        let result = result.map_err(|e| {
                            log::warn!("sync failed: {e:#}");
                            SyncFailure {
                                refused: peakmail_net::is_login_refused(&e),
                                message: format!("{name}: {e:#}"),
                            }
                        });
                        (key, result)
                    })
                })
                .collect();

            // The senders left are the workers' own, so the drain below ends
            // when the last of them finishes. Without this it would wait on a
            // sender held by this very task.
            drop(tx);

            // Every account fills its own share of the bar. Held per account
            // rather than summed as it arrives, because updates from the
            // accounts interleave and adding them up would count one account's
            // progress several times.
            let mut fractions: Vec<Option<f32>> = vec![None; accounts];

            // Something changed that the list does not show yet.
            let mut unshown = false;

            while let Ok(update) = rx.recv().await {
                fractions[update.account] = update.fraction;
                let finished = update.folder.as_ref().is_some_and(|step| !step.started);
                let fraction = Some(
                    fractions.iter().flatten().sum::<f32>() / accounts.max(1) as f32,
                );

                this.update(cx, |this, cx| {
                    // The rows that are being worked on, before anything else:
                    // a folder finishing has no label of its own, and this is
                    // the whole of what it is for.
                    if let Some(step) = update.folder {
                        let key = (step.email, step.path);
                        match step.started {
                            true => this.syncing_folders.insert(key),
                            false => this.syncing_folders.remove(&key),
                        };
                        // Counted from the event rather than from the `done`
                        // that rides along with the next folder to open: at
                        // the end of a run the last folders finish and nothing
                        // opens after them, so that number never arrives.
                        if !step.started {
                            this.sync_flow.note_finished(Instant::now());
                        }
                    }
                    if let Some(folders) = update.folders {
                        this.sync_flow.note_total(update.account, folders);
                    }
                    if let Some((key, host)) = update.slowed {
                        this.account_problems.insert(key, AccountProblem::slowed(host));
                        cx.notify();
                    }
                    // Whoever asked for the sync, too: a long one was silent
                    // about everything that arrived until it was over.
                    if this.settings.notify_mail {
                        this.announce(&update.banners);
                    }

                    if !update.label.is_empty() {
                        this.status = update.label.clone();
                        this.activities.update(
                            ActivityKind::Sync,
                            update.label,
                            fraction,
                        );
                    }
                    // The sync registers folders as it discovers them, so the
                    // sidebar has to be re-read to show them. Without this the
                    // folder list stays frozen at whatever it was on launch
                    // until the whole account has finished, which on a first
                    // sync looks like folders are missing.
                    this.refresh_folders_async(cx);

                    // The list grows underneath whoever is reading it. A
                    // download of a whole mailbox takes a long time, and a
                    // list that stays at two thousand rows until the end of
                    // it is a list that looks stuck.
                    //
                    // What the pause held back is shown when its folder is
                    // finished: nothing may follow it for minutes.
                    const AT_MOST_EVERY: Duration = Duration::from_secs(2);
                    unshown |= update.changed;
                    if unshown
                        && (finished || this.last_arrival_reload.elapsed() >= AT_MOST_EVERY)
                    {
                        unshown = false;
                        this.last_arrival_reload = Instant::now();
                        this.reload(cx);
                    }
                    // An empty list says how far along it is, too.
                    let list = if this.envelopes.is_empty() { panes::LIST } else { 0 };
                    cx.notify_panes(panes::SIDEBAR | panes::STATUS | panes::OVERLAY | list);
                })
                .ok();
            }

            let mut fetched = 0usize;
            let mut pushed = peakmail_net::PushReport::default();
            let mut ingested: Vec<MessageId> = Vec::new();
            let mut reconciled = 0usize;
            let mut failures = Vec::new();

            // The accounts have been running all along; this only collects
            // what they came back with, in the order they were configured so
            // that the summary reads the same way twice.
            let mut outcomes: Vec<(String, bool, Option<SyncFailure>)> = Vec::new();
            for worker in workers {
                let (key, result) = worker.await;
                let failure = match &result {
                    Ok(report) => {
                        inbox_skipped(report).map(|message| SyncFailure { refused: false, message })
                    }
                    Err(failure) => Some(failure.clone()),
                };
                let slowed = result.as_ref().is_ok_and(|report| report.slowed);
                outcomes.push((key, slowed, failure));
                match result {
                    Ok(report) => {
                        failures.extend(inbox_skipped(&report));
                        fetched += report.fetched;
                        pushed.done += report.pushed.done;
                        pushed.failed += report.pushed.failed;
                        ingested.extend(report.ingested);
                        reconciled += report.reconciled;
                    }
                    Err(failure) => failures.push(failure.message),
                }
            }

            this.update(cx, |this, cx| {
                this.syncing = false;
                // Whatever the workers were in the middle of, they are not any
                // more. Cleared here rather than trusted to arrive as events:
                // a connection that dies mid-folder sends no ending, and a row
                // left spinning for the rest of the session would be a lie the
                // next sync does not correct.
                this.syncing_folders.clear();
                // Dropping the ticker stops it. The counts go with it: a bar
                // left showing the last five seconds of a sync that is over
                // is describing a window that will never drain.
                this.sync_flow_tick = None;
                this.sync_flow.begin();
                this.activities.end(ActivityKind::Sync);
                // What each account came back with is what the sidebar says
                // about it: a sync that worked clears whatever was wrong, and
                // one that failed says why until one works.
                for (key, slowed, failure) in outcomes {
                    match failure {
                        // It worked, slowly, and that has been said already.
                        None if slowed => {}
                        None => {
                            this.account_problems.remove(&key);
                        }
                        Some(failure) => {
                            let problem = match failure.refused {
                                true => AccountProblem::refused(failure.message),
                                false => AccountProblem::unreachable(failure.message),
                            };
                            this.account_problems.insert(key, problem);
                        }
                    }
                }
                // What was sent leads when there is any of it: after
                // archiving a stack of mail, "did that stick" is the question
                // the status bar is being read for.
                let mail_line = match (fetched, reconciled) {
                    (0, 0) => tr("Up to date").to_string(),
                    (0, n) => trn(n, "{n} message updated", "{n} messages updated"),
                    (n, 0) => trn(n, "Synced {n} new message", "Synced {n} new messages"),
                    (n, r) => [
                        trn(n, "Synced {n} new message", "Synced {n} new messages"),
                        trn(r, "{n} message updated", "{n} messages updated"),
                    ]
                    .join(" \u{00b7} "),
                };
                this.status = if !failures.is_empty() {
                    failures.join(" \u{00b7} ")
                } else if pushed.is_empty() {
                    mail_line
                } else {
                    format!("{} \u{00b7} {mail_line}", describe_push(&pushed))
                };

                this.refresh_folders_async(cx);
                this.reload(cx);
                // Accounts can be added and removed while the app is running,
                // and the watchers have to follow.
                this.start_watching(cx);
                this.mail_came(ingested, cx);

                // Whatever the watchers asked for while this ran.
                this.run_pending_syncs(cx);

                cx.notify();
            })
            .ok();
        }));
    }

    fn toggle_palette(
        &mut self,
        _: &ToggleCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.palette.take() {
            Some(_) => window.focus(&self.list_focus),
            None => self.palette = Some(PaletteState::new(window, cx)),
        }
        cx.notify();
    }

    fn new_mailbox(&mut self, _: &NewMailbox, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.current_account() else {
            self.status = tr("Pick an account in the sidebar first").into();
            cx.notify();
            return;
        };
        self.open_folder_prompt(FolderAction::Create { account }, window, cx);
    }

    fn rename_mailbox(&mut self, _: &RenameMailbox, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mailbox) = self.selected_mailbox() else {
            self.status = tr("Pick the folder to rename in the sidebar").into();
            cx.notify();
            return;
        };
        self.open_folder_prompt(FolderAction::Rename { mailbox }, window, cx);
    }

    fn delete_mailbox(&mut self, _: &DeleteMailbox, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mailbox) = self.selected_mailbox() else {
            self.status = tr("Pick the folder to delete in the sidebar").into();
            cx.notify();
            return;
        };
        self.open_folder_prompt(FolderAction::Delete { mailbox }, window, cx);
    }

}

/// Shows saved files where they are, rather than opening them.
///
/// They are always saved into one folder. `open -R` selects every one of them
/// in it; the other platforms can only point at a single file, and the first
/// brings up the folder the rest are in.
fn reveal(paths: &[std::path::PathBuf], cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let _ = cx;
        std::process::Command::new("/usr/bin/open").arg("-R").args(paths).spawn().ok();
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(first) = paths.first() {
        cx.reveal_path(first);
    }
}

/// Writes bytes into the Downloads folder without overwriting anything.
///
/// A second copy of `report.pdf` becomes `report (2).pdf` rather than
/// replacing the first: mail routinely carries files with identical names, and
/// silently overwriting one is not a recoverable mistake.
fn write_to_downloads(name: &str, bytes: &[u8]) -> anyhow::Result<std::path::PathBuf> {
    use anyhow::Context as _;

    let downloads =
        peakmail_core::paths::downloads_dir().context("no home directory to save into")?;
    std::fs::create_dir_all(&downloads)
        .with_context(|| format!("creating {}", downloads.display()))?;

    let safe = sanitize_filename(name);
    let (stem, extension) = match safe.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (safe.clone(), String::new()),
    };

    let mut path = downloads.join(&safe);
    for attempt in 2..1_000 {
        if !path.exists() {
            break;
        }
        path = downloads.join(format!("{stem} ({attempt}){extension}"));
    }

    std::fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
    #[cfg(windows)]
    mark_from_internet(&path);
    Ok(path)
}

/// Says a file came from outside, the way browsers and other mail programs
/// do, so Windows warns before running it and Office opens it protected.
#[cfg(windows)]
fn mark_from_internet(path: &std::path::Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    // A disk without streams, a FAT stick say, has nowhere to put it. The
    // file itself is saved all the same.
    if let Err(e) = std::fs::write(&stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
        log::warn!("could not mark {} as downloaded: {e}", path.display());
    }
}

/// What needs more of a list than its first page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rest {
    /// Its rows: the list was scrolled down, or turned over.
    Rows,
    /// Every one of them was marked.
    Marked,
    /// The cursor goes to the last.
    Last,
}

/// What reading the list came to.
enum Reading {
    /// The first page, which is up already, and no more was wanted.
    Page,
    Whole {
        rows: MessageRows,
        counts: Vec<(String, usize)>,
        /// The rows again, for counting what filters they fall under.
        to_count: Option<Vec<Envelope>>,
        mark: Option<ListMark>,
    },
    /// The one on screen still stands, but for these.
    Changes(ListChanges),
}

/// How many rows a new list shows before the rest of it has been read. More
/// than any window is tall, few enough to read in a couple of milliseconds.
const FIRST_PAGE: usize = 300;

/// How many rows before the end of the first page the rest is sent for: enough
/// that it is there before a turn of the wheel gets to it.
const REST_AHEAD: usize = 180;

/// How long a tab is stayed on before the rest of it is read, when its first
/// page is not all that is wanted.
const TAB_RESTS: Duration = Duration::from_millis(250);

/// How close together two selections have to be to count as travelling.
///
/// Slower than key repeat, so holding an arrow key or backspace reads as one
/// movement rather than a series of deliberate openings.
const TRAVELLING: Duration = Duration::from_millis(250);

/// How long the message before may stay in the reader while the selected one
/// is being read.
const OVERSTAY: Duration = Duration::from_millis(300);

/// How long the cursor has to stop before the message under it is read.
///
/// Only ever waited when the cursor is already travelling, so a click or a
/// single keypress still opens with nothing added to it. Short enough that
/// arriving somewhere and looking at it does not feel delayed.
const SETTLE: Duration = Duration::from_millis(90);

/// How long a recount of the folder list waits before it runs.
///
/// Long enough that a run of deletes is one count rather than one per message,
/// short enough that the sidebar is not visibly stale after a single one.
const COUNTS_SETTLE: Duration = Duration::from_millis(200);

/// Where a recount of the folders is; see [`Workspace::refresh_folders_async`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderCounts {
    Settled,
    /// One is coming, and will have whatever changes until it begins.
    Waiting,
    /// The store is being read. `again`: something has changed since.
    Reading { again: bool },
}

/// How often a running download's byte count is read.
///
/// Fast enough that the bar moves rather than steps, slow enough that it is
/// not a frame's work per frame.
const PROGRESS_POLL: Duration = Duration::from_millis(120);

/// A passing word at the bottom of the window.
pub(crate) struct Toast {
    text: SharedString,
    at: Instant,
    /// It says a move was made, which can be taken back from there.
    undo: bool,
}

/// How long a toast stays up.
///
/// Long enough to read a sentence, short enough that it is gone before it is
/// in the way.
const TOAST_LINGER: Duration = Duration::from_secs(5);

/// The system previewer. An absolute path, not a name looked up on `PATH`:
/// what this runs on a file that arrived in an email should not be decidable
/// by the environment the app happened to launch with.
#[cfg(target_os = "macos")]
const QUICK_LOOK: &str = "/usr/bin/qlmanage";

/// How often a running preview is checked for having been closed.
///
/// Nobody is waiting on this — it only decides how long a temporary file
/// outlives the window it was for.
#[cfg(target_os = "macos")]
const PREVIEW_POLL: Duration = Duration::from_millis(400);

/// Removes a previewed file and the directory made for it.
#[cfg(any(target_os = "macos", test))]
fn clear_preview_dir(path: &std::path::Path) {
    // The directory as well as the file: one is made per preview, and they
    // would otherwise accumulate for the life of the process.
    match path.parent() {
        Some(dir) => drop(std::fs::remove_dir_all(dir)),
        None => drop(std::fs::remove_file(path)),
    }
}

/// Writes bytes somewhere Quick Look can reach them and nobody else can.
///
/// Not the Downloads folder: previewing is a glance, and a glance should not
/// leave a file behind for the user to tidy up. This is a directory belonging
/// to this process, mode 0700, with the file inside it mode 0600 — an
/// attachment can be a bank statement, and `/tmp` is world-readable.
///
/// The sanitized filename is kept rather than replaced with something unique,
/// because Quick Look chooses its previewer from the extension and names the
/// window after the file. Uniqueness comes from a directory per preview, so
/// two attachments called `scan.pdf` cannot collide.
#[cfg(any(target_os = "macos", test))]
fn write_to_preview_dir(name: &str, bytes: &[u8]) -> anyhow::Result<std::path::PathBuf> {
    use anyhow::Context as _;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    let dir = std::env::temp_dir()
        .join(format!("peakmail-preview.{}", std::process::id()))
        .join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    // Windows has no modes to set: its temporary directory is inside the
    // user's own profile, which other accounts cannot read.
    #[cfg(unix)]
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("securing {}", dir.display()))?;

    let path = dir.join(sanitize_filename(name));
    std::fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("securing {}", path.display()))?;
    Ok(path)
}

/// Reduces a sender-supplied filename to something safe to join onto a path.
///
/// The name came from a stranger. Without this, an attachment called
/// `../../.ssh/authorized_keys` would be written exactly there.
///
/// The rules of the strictest system apply on all of them: a file saved here
/// may be copied to a Windows machine, and one set of rules is one to test.
pub(crate) fn sanitize_filename(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .trim()
        .trim_start_matches('.');

    let cleaned: String = base
        .chars()
        // Marks that turn the direction of writing around can make
        // `invoice_fdp.exe` read as `invoice_exe.pdf`.
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    // Windows drops these from the end by itself, and the file saved would
    // not have the name that was asked for.
    let cleaned = cleaned.trim_end_matches(['.', ' ']);

    if cleaned.is_empty() {
        return "attachment".into();
    }
    // Names Windows keeps for devices, whatever extension follows.
    let stem = cleaned.split('.').next().unwrap_or(cleaned).trim_end().to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{b9}" | "\u{b2}" | "\u{b3}"))
    };
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || numbered("COM")
        || numbered("LPT");
    if device { format!("_{cleaned}") } else { cleaned.to_string() }
}

/// An account that failed to sync, as the worker that ran it saw it.
#[derive(Debug, Clone)]
struct SyncFailure {
    message: String,
    /// The server refused the login, as opposed to not being reachable.
    refused: bool,
}

/// What the sidebar says is wrong with an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AccountProblem {
    pub reason: String,
    /// When the server refused the login, if that is the problem.
    pub refused_at: Option<Instant>,
    /// Mail comes and goes, only slowly: the server is holding its answers
    /// back. `reason` is then the server's name.
    pub slowed: bool,
}

impl AccountProblem {
    /// How long a refused login keeps an account out of automatic syncs.
    /// The watcher waits the same, for the same reason; see
    /// `peakmail_net::idle::REFUSED_PAUSE`.
    const REFUSED_FOR: Duration = peakmail_net::idle::REFUSED_PAUSE;

    fn refused(reason: String) -> Self {
        Self { reason, refused_at: Some(Instant::now()), slowed: false }
    }

    fn unreachable(reason: String) -> Self {
        Self { reason, refused_at: None, slowed: false }
    }

    fn slowed(host: String) -> Self {
        Self { reason: host, refused_at: None, slowed: true }
    }

    fn refused_recently(&self, now: Instant) -> bool {
        self.refused_at.is_some_and(|at| now.duration_since(at) < Self::REFUSED_FOR)
    }

    /// The sidebar's sentence: what is wrong, then what to do.
    pub fn summary(&self) -> String {
        if self.slowed {
            return trf(
                "{host} is slowing this account down: it answers, but keeps every request waiting. \
                 Mail still arrives and what you change is still sent, only later. Mail servers do this to an \
                 account that has been asked for a lot, from any of your devices, and stop by themselves.",
                &[("host", &self.reason)],
            );
        }
        match self.refused_at {
            Some(_) => trf(
                "The server refused the login. Check the password in Settings \u{2014} PeakMail will not retry \
                 on its own for an hour, so a wrong one cannot get this address banned.\n\n{reason}",
                &[("reason", &self.reason)],
            ),
            None => trf("Not syncing: {reason}", &[("reason", &self.reason)]),
        }
    }
}

/// Which accounts a sync visits.
///
/// All of them when somebody asked (`only` is `None`). When a watcher asked,
/// just the ones it named — less any whose login was refused within the hour:
/// that login would be refused again, and every refusal counts towards a ban.
/// A sync somebody asks for still tries; they may just have fixed the password.
fn accounts_to_sync(
    accounts: Vec<peakmail_net::AccountConfig>,
    only: Option<&std::collections::BTreeSet<String>>,
    problems: &HashMap<String, AccountProblem>,
    now: Instant,
) -> Vec<peakmail_net::AccountConfig> {
    let Some(only) = only else { return accounts };
    accounts
        .into_iter()
        .filter(|account| {
            let key = account_key(&account.email);
            only.contains(&key) && !problems.get(&key).is_some_and(|p| p.refused_recently(now))
        })
        .collect()
}

/// What to say of an account that has mail here and no settings.
fn not_set_up(email: &str) -> String {
    trf(
        "{email} is not set up on this computer any more, so it gets no mail. Sign in again in Settings \u{203a} Accounts.",
        &[("email", &email)],
    )
}

/// The addresses of the accounts with mail in the store that `configured`
/// leaves out.
fn accounts_without_settings(
    stored: &[peakmail_core::Account],
    configured: &[peakmail_net::AccountConfig],
) -> Vec<String> {
    stored
        .iter()
        .filter(|account| {
            let key = account_key(&account.email);
            !configured.iter().any(|config| account_key(&config.email) == key)
        })
        .map(|account| account.email.clone())
        .collect()
}

/// Why an account's inbox was left out of a sync that otherwise worked. To the
/// person waiting for mail it is a sync that failed.
fn inbox_skipped(report: &peakmail_net::imap::SyncReport) -> Option<String> {
    report
        .skipped
        .iter()
        .find(|(folder, _)| folder.eq_ignore_ascii_case("INBOX"))
        .map(|(folder, reason)| {
            trf("Skipped {folder}: {reason}", &[("folder", &folder_name::decode(folder)), ("reason", reason)])
        })
}

/// How an account is named in the sync bookkeeping: its address, compared as
/// addresses are.
pub(crate) fn account_key(email: &str) -> String {
    email.trim().to_lowercase()
}

struct SyncUpdate {
    /// Which account it came from, as an index into the configured list.
    ///
    /// Carried because the accounts sync at the same time: the bar has to
    /// keep each one's progress apart to add them up.
    account: usize,
    label: String,
    /// How far through its own account this step is, on a scale of 0 to 1.
    fraction: Option<f32>,
    /// How many folders this account has to walk, when the step says.
    ///
    /// Per account rather than summed, for the same reason `fraction` is: the
    /// accounts interleave, and adding these up as they arrive would count one
    /// account's folders once per step it sends.
    folders: Option<usize>,
    /// Whether mail came, went or was read, as opposed to a step being
    /// announced.
    ///
    /// Only these reload the list. A sync that downloads a hundred thousand
    /// messages sends a great many updates, and re-querying on the ones that
    /// merely say "connecting" would be a query per round trip.
    changed: bool,
    /// A folder starting or finishing, so the sidebar can mark the rows that
    /// are being worked on. `None` for every step that is not about one.
    folder: Option<FolderStep>,
    /// What to say out loud about mail that has just landed in an inbox.
    banners: Vec<crate::notify::Banner>,
    /// The account whose server is holding back its answers, and the server.
    slowed: Option<(String, String)>,
}

/// One folder entering or leaving the set being synced.
#[derive(Debug, Clone)]
struct FolderStep {
    /// The account's address, which is what the sidebar's rows can be matched
    /// against — the progress callback has no row ids to give.
    email: String,
    path: String,
    started: bool,
}

/// Whether the set names this folder, or any folder of this account.
///
/// The address is compared without regard to case, because it comes from a
/// config file somebody typed; the path is compared exactly, because it is the
/// server's own name for the folder and `INBOX` and `Inbox` can be two
/// different folders on the same server.
fn folder_is_syncing(
    syncing: &std::collections::HashSet<(String, String)>,
    email: &str,
    path: Option<&str>,
) -> bool {
    syncing.iter().any(|(account, folder)| {
        account.eq_ignore_ascii_case(email) && path.is_none_or(|path| folder == path)
    })
}

/// The folder a step is about, if it is about one.
///
/// Only the two that bracket the work: a folder being opened and a folder
/// being finished with. What happens in between says how much arrived, not
/// whether anything is still going on.
fn folder_step(progress: &Progress, email: &str) -> Option<FolderStep> {
    match progress {
        Progress::Folder { name, .. } => Some(FolderStep {
            email: email.to_string(),
            path: name.clone(),
            started: true,
        }),
        Progress::FolderDone { name } => Some(FolderStep {
            email: email.to_string(),
            path: name.clone(),
            started: false,
        }),
        _ => None,
    }
}

/// How many folders the account has, when the step happens to say.
///
/// Two steps do. The listing announces the count up front, which is the number
/// the queue is drawn against for most of a first sync; every folder opening
/// repeats it, which is the only source on a run that skipped the listing
/// because it already knew the account's inboxes.
fn folder_total(progress: &Progress) -> Option<usize> {
    match progress {
        Progress::FoldersListed { count } => Some(*count),
        Progress::Folder { total, .. } => Some(*total),
        _ => None,
    }
}

/// How far through one account a step is, on a scale of 0 to 1.
///
/// `None` where the honest answer is unknown, which is most of the early
/// steps: waiting on a connection and waiting on a folder listing take as long
/// as the server takes. A bar that guessed would stall at the same wrong
/// number every sync, and a bar people learn to distrust is worse than none.
fn fraction_within_account(progress: &Progress) -> Option<f32> {
    match progress {
        Progress::Connecting { .. } | Progress::ListingFolders | Progress::Pushing => None,
        Progress::FoldersListed { .. } => Some(0.),
        Progress::Folder { done, total, .. } => {
            Some(*done as f32 / (*total).max(1) as f32)
        }
        // A folder's count arrives without saying which folder number it was,
        // so it moves the label and leaves the bar alone. The same for a
        // folder finishing: the count of finished folders comes with the next
        // one to start.
        Progress::Fetched { .. }
        | Progress::Arrived { .. }
        | Progress::Changed
        | Progress::Slowed { .. }
        | Progress::FolderDone { .. } => None,
        Progress::Done(_) => Some(1.),
    }
}

/// Renders a sync step as a status line.
///
/// `account` names the account when there is more than one syncing, since
/// with all of them running at once "Syncing INBOX" does not say whose. The
/// closing report is left alone: it already names its account.
/// What changes sent to the server came to.
fn describe_push(report: &peakmail_net::outbox::PushReport) -> String {
    let sent = || trn(report.done, "Sent {n} pending change", "Sent {n} pending changes");
    let failed = || trn(report.failed, "{n} change could not be sent", "{n} changes could not be sent");
    match (report.done, report.failed) {
        (0, 0) => String::new(),
        (_, 0) => sent(),
        (0, _) => failed(),
        _ => format!("{} \u{00b7} {}", sent(), failed()),
    }
}

/// What fetching older mail came to.
fn describe_backfill(report: &peakmail_net::imap::BackfillReport) -> String {
    if report.fetched == 0 {
        return tr("No older messages").into();
    }
    let rest = if report.more { tr("more to come") } else { tr("that is all of it") };
    format!("{} \u{00b7} {rest}", trn(report.fetched, "{n} older message", "{n} older messages"))
}

/// What one account's sync came to: what was sent first, then what arrived.
fn describe_sync(report: &peakmail_net::imap::SyncReport) -> String {
    let mail = match report.fetched {
        0 => tr("up to date").to_string(),
        n => trn(n, "{n} new message", "{n} new messages"),
    };
    let mut parts = vec![format!("{}: {mail}", report.account)];
    if !report.pushed.is_empty() {
        parts.insert(0, describe_push(&report.pushed));
    }
    if report.reconciled > 0 {
        parts.push(trn(report.reconciled, "{n} message updated", "{n} messages updated"));
    }
    match report.removed.as_slice() {
        [] => {}
        [one] => parts.push(trf("{folder} is gone from the server", &[("folder", &folder_name::decode(one))])),
        many => parts.push(trn(many.len(), "{n} folder gone from the server", "{n} folders gone from the server")),
    }
    match report.skipped.as_slice() {
        [] => {}
        [(folder, reason)] => {
            parts.push(trf("Skipped {folder}: {reason}", &[("folder", &folder_name::decode(folder)), ("reason", reason)]));
        }
        many => parts.push(trn(many.len(), "Skipped {n} folder (see the log)", "Skipped {n} folders (see the log)")),
    }
    parts.join(" \u{00b7} ")
}

fn describe_progress(progress: &Progress, account: Option<&str>) -> String {
    let line = match progress {
        Progress::Connecting { host } => trf("Connecting to {host}\u{2026}", &[("host", &host)]),
        Progress::ListingFolders => tr("Listing folders\u{2026}").into(),
        Progress::Pushing => tr("Sending your changes\u{2026}").into(),
        Progress::FoldersListed { count } => trn(*count, "Found {n} folder", "Found {n} folders"),
        Progress::Folder { name, done, total } => trf(
            "Syncing {name} ({done}/{total})",
            &[("name", &folder_name::decode(name)), ("done", &(done + 1).min(*total)), ("total", &total)],
        ),
        Progress::Fetched { folder, count } => {
            trf("{folder}: {count} new", &[("folder", &folder_name::decode(folder)), ("count", &count)])
        }
        // Nothing to say: a folder finishing is only interesting to the
        // sidebar, which is watching the set rather than reading the line.
        // Mail that arrived has its banner, what changed is in the list, and a
        // slow server has its mark at the account.
        Progress::Arrived { .. }
        | Progress::Changed
        | Progress::Slowed { .. }
        | Progress::FolderDone { .. } => return String::new(),
        Progress::Done(report) => describe_sync(report),
    };

    match account {
        Some(name) if !matches!(progress, Progress::Done(_)) => format!("{name}: {line}"),
        _ => line,
    }
}

/// Shortens a string for a status message, on a character boundary.
/// Whether a message living in `mailbox` belongs in the view `scope` is
/// showing.
///
/// The unified and per-account views hold every folder, so filing a message
/// from one of them moves it between folders without taking it out of the
/// list. Dropping the row anyway would be a lie the next reload corrects.
/// Where a set of messages could legally be filed.
///
/// Two rules, both of them about not offering something that cannot happen:
///
/// * **Mail cannot cross accounts.** IMAP has no move between servers, and
///   pretending otherwise would mean uploading a copy under a different
///   identity. A selection spanning two accounts therefore has no destinations
///   at all, rather than a list that would fail on use.
/// * **A folder the messages are already in is not a destination.** Offering
///   it costs the row its place in the list for a move that does nothing.
fn move_destinations(
    mailboxes: &[Mailbox],
    envelopes: &MessageRows,
    selection: &[MessageId],
    accounts: &[Account],
) -> Vec<Destination> {
    let mut account = None;
    let mut origins = HashSet::new();

    for id in selection {
        let Some(envelope) = envelopes.by_id(*id) else { continue };
        match account {
            None => account = Some(envelope.account_id),
            Some(existing) if existing != envelope.account_id => return Vec::new(),
            Some(_) => {}
        }
        origins.insert(envelope.mailbox_id);
    }

    let Some(account) = account else { return Vec::new() };
    // Only worth naming when there is more than one, which is exactly the
    // unified view where a folder called "Archive" is ambiguous.
    let show_account = accounts.len() > 1;
    let account_name = accounts
        .iter()
        .find(|a| a.id == account)
        .map(|a| a.name.clone())
        .unwrap_or_default();

    mailboxes
        .iter()
        .filter(|m| m.account_id == account)
        // A single origin is the folder being moved out of. With several,
        // every one of them is still a destination for the messages that came
        // from the others, so nothing is excluded.
        .filter(|m| origins.len() > 1 || !origins.contains(&m.id))
        .map(|m| Destination {
            id: m.id,
            path: m.display_path().into(),
            account: match show_account {
                true => account_name.clone().into(),
                false => SharedString::default(),
            },
        })
        .collect()
}

/// How many changes every account together owes the server.
///
/// Asked before a push rather than after, because the answer is what the
/// readout says and the push is about to make it zero.
fn pending_everywhere(store: &Store) -> usize {
    store
        .accounts()
        .map(|accounts| {
            accounts
                .iter()
                .filter_map(|account| store.pending_count(account.id).ok())
                .sum()
        })
        .unwrap_or(0)
}

/// Where the cursor goes when rows leave the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Landing {
    /// Onto whatever slid up into the gap — the next message down.
    ///
    /// Right for filing: archiving what you were reading moves you on through
    /// the list, which is the direction you were already going.
    Replacement,
    /// Onto the row above the one that went.
    ///
    /// Right for deleting. The replacement row is mail you have not looked at
    /// yet, and landing on it means the message immediately after the one you
    /// threw away is opened — and marked read — by the act of throwing the
    /// first one away.
    Previous,
}

/// Where the cursor lands after rows are taken out of the list.
///
/// `first_removed` is the index the earliest removed row had; `remaining` is
/// how many rows are left. Pure arithmetic, kept out of the method because it
/// is the whole of the behaviour and none of the bookkeeping.
fn cursor_after_removal(first_removed: usize, remaining: usize, land: Landing) -> usize {
    if remaining == 0 {
        return 0;
    }

    let index = match land {
        Landing::Replacement => first_removed,
        // Off the top there is no previous row, so the replacement is the only
        // answer — moving "up" from the first message is not a thing the list
        // can do.
        Landing::Previous => first_removed.saturating_sub(1),
    };

    index.min(remaining - 1)
}

/// What pressing enter in the palette settled on.
enum Chosen {
    Command(Box<dyn crate::ui::Action>),
    Folder(MailboxId),
}

/// Why the reader is pointed at the message it is pointed at.
///
/// The reader follows the cursor, and the cursor moves for two quite different
/// reasons: because somebody moved it, or because the list moved underneath it.
/// Telling them apart is what stops mail marking itself read while nobody is
/// looking — a sync that lands new mail reloads the list, and the newest
/// message arrives under a stationary cursor having never been seen by anyone.
///
/// A required argument rather than a flag with a default, so that adding a new
/// way to point the reader at something forces the question to be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Showing {
    /// The user moved here: an arrow key, a click, enter, a filter. The clock
    /// on reading it starts.
    Chosen,
    /// The message under the cursor changed without anybody choosing it — new
    /// mail landed and the list reloaded, or filing one moved the cursor on.
    /// Show it, load it, and leave it unread.
    Landed,
}

/// Whether pointing the reader at a message should start the clock on reading
/// it.
///
/// Two conditions, and the first is the whole point: only a message somebody
/// moved to is one they are reading. The second stops the redundant calls
/// `sync_open_message` gets — a reload, a switch into thread view — from
/// pushing the deadline back on a message that has been on screen the whole
/// time.
fn starts_reading(why: Showing, already_open: bool) -> bool {
    matches!(why, Showing::Chosen) && !already_open
}

/// The row a message is on, which is not always a row of its own.
///
/// With conversations on, a row stands for a thread and carries the id of its
/// newest message; a message reached from somewhere else — a search result,
/// a jump from elsewhere — is very often one of the older ones. The
/// exact row first, then the row that contains it, so the cursor lands on the
/// conversation rather than falling back to the top of the list.
fn row_for(envelopes: &MessageRows, message: MessageId) -> Option<usize> {
    envelopes.position_of(message)
        .or_else(|| envelopes.iter().position(|e| {
            e.group.as_ref().is_some_and(|group| group.ids.contains(&message))
        }))
}

/// The arrangement first, then any account it does not name, in the order the
/// store gave them.
///
/// An account added after the last drag therefore appears at the bottom,
/// which is where a new thing can be seen — rather than in the middle of an
/// order somebody set.
fn arrange_accounts<'a>(accounts: &'a [Account], order: &[String]) -> Vec<&'a Account> {
    let mut arranged: Vec<&Account> = accounts.iter().collect();
    // Stable, so accounts nobody has dragged keep the store's order among
    // themselves rather than being shuffled by an unstable tie-break.
    arranged.sort_by_key(|account| {
        order
            .iter()
            .position(|email| email.eq_ignore_ascii_case(&account.email))
            .unwrap_or(usize::MAX)
    });
    arranged
}

/// How many of the messages a row stands for are unread.
fn unread_in(row: &Envelope) -> u32 {
    row.group.as_ref().map_or(!row.flags.is_seen() as u32, |group| group.unread)
}

/// Whether a message in `home` moves when its conversation is filed into
/// `target`.
///
/// A search shows a conversation with your own replies in it, and archiving
/// that puts away what was received: sent mail stays in Sent, and what was
/// thrown away is not brought back.
fn goes_along(mailboxes: &[Mailbox], home: MailboxId, target: MailboxId) -> bool {
    let role = |id| mailboxes.iter().find(|m| m.id == id).map(|m| m.role);
    role(target) != Some(MailboxRole::Archive)
        || !matches!(
            role(home),
            Some(MailboxRole::Sent | MailboxRole::Drafts | MailboxRole::Trash | MailboxRole::Junk)
        )
}

/// The folder a message in `home` goes to when its row is filed into `target`:
/// that one, or its own account's folder for the same thing. None if its
/// account has no such folder, and the message stays where it is.
///
/// Mail cannot cross accounts, and a search or the unified inbox shows a
/// conversation held by two of them as one row.
fn own_folder(mailboxes: &[Mailbox], home: MailboxId, target: MailboxId) -> Option<MailboxId> {
    let folder = |id| mailboxes.iter().find(|m| m.id == id);
    let (Some(from), Some(to)) = (folder(home), folder(target)) else { return Some(target) };
    if from.account_id == to.account_id {
        return Some(target);
    }
    mailboxes
        .iter()
        .find(|m| m.account_id == from.account_id && m.role == to.role && to.role != MailboxRole::Other)
        .map(|m| m.id)
}

/// Whether a message filed into `mailbox` is still one of the rows `scope`
/// lists, as the store's list query decides it.
fn scope_holds(scope: Scope, search: Option<&Search>, mailboxes: &[Mailbox], mailbox: MailboxId) -> bool {
    match (scope, search) {
        // A search covers the folders `in:` names, or every folder but the
        // ones for deleted mail and spam.
        (Scope::Everything, Some(search)) => mailboxes.iter().any(|m| {
            m.id == mailbox
                && match search.folder.is_empty() {
                    true => !matches!(m.role, MailboxRole::Trash | MailboxRole::Junk),
                    false => search.covers_folder(&m.name, &m.path, m.role),
                }
        }),
        (scope, _) => scope_lists(scope, mailboxes, mailbox),
    }
}

/// How much is in each tab of the inboxes a view lists. None when none of them
/// is sorted; one that is not beside one that is counts for the first tab,
/// where the store lists its mail.
fn count_tabs(scope: Scope, mailboxes: &[Mailbox]) -> Option<[TabCount; 5]> {
    let listed = || mailboxes.iter().filter(|m| m.role == MailboxRole::Inbox && scope_lists(scope, mailboxes, m.id));
    listed().any(|m| m.tabs.is_some()).then(|| {
        let mut sum = [TabCount::default(); 5];
        for mailbox in listed() {
            match mailbox.tabs {
                Some(tabs) => sum.iter_mut().zip(tabs).for_each(|(sum, tab)| {
                    sum.arrive(tab.total, tab.unread);
                    sum.unread_threads += tab.unread_threads;
                }),
                None => {
                    let first = &mut sum[InboxTab::Primary.index()];
                    first.arrive(mailbox.total, mailbox.unread);
                    first.unread_threads += mailbox.waiting();
                }
            }
        }
        sum
    })
}

/// Counts a folder's mail as read, or only what is in one of its tabs.
fn read_in(folder: &mut Mailbox, tab: Option<InboxTab>) {
    match (tab, &mut folder.tabs) {
        (Some(tab), Some(tabs)) => {
            let tab = &mut tabs[tab.index()];
            folder.unread = folder.unread.saturating_sub(std::mem::take(&mut tab.unread));
            let threads = std::mem::take(&mut tab.unread_threads);
            folder.unread_threads = folder.unread_threads.map(|all| all.saturating_sub(threads));
        }
        // Not sorted, so all of it is listed in the first.
        (Some(tab), None) if tab != InboxTab::Primary => {}
        (_, tabs) => {
            tabs.iter_mut().flatten().for_each(|tab| (tab.unread, tab.unread_threads) = (0, 0));
            folder.unread = 0;
            folder.unread_threads = folder.unread_threads.map(|_| 0);
        }
    }
}

/// Whether a sync may yet bring something into a view that shows nothing.
///
/// Not when the server has said its folders are empty. In a large account a
/// sync is minutes of other folders, and an empty one looked for as long as
/// that as if it were still loading.
fn still_to_come(scope: Scope, mailboxes: &[Mailbox]) -> bool {
    let mut listed = mailboxes.iter().filter(|m| scope_lists(scope, mailboxes, m.id)).peekable();
    listed.peek().is_none() || listed.any(|m| !m.synced || m.not_downloaded().is_some())
}

/// [`scope_holds`] with the search box empty.
fn scope_lists(scope: Scope, mailboxes: &[Mailbox], mailbox: MailboxId) -> bool {
    match scope {
        // All Mail lists every inbox, so archiving or deleting from it takes
        // the row out, as it does from one inbox.
        Scope::Everything => mailboxes.iter().any(|m| m.id == mailbox && m.role == MailboxRole::Inbox),
        Scope::Mailbox(id) => id == mailbox,
        Scope::Drafts => false,
        // The account row lists that account's inbox, so filing a message
        // anywhere else in the same account takes it out of the list — the
        // same way filing out of a folder view does.
        Scope::Account(account) => mailboxes.iter().any(|m| {
            m.id == mailbox && m.account_id == account && m.role == MailboxRole::Inbox
        }),
    }
}

/// How an operation names what it acted on, for the status bar.
///
/// One message is worth naming; a dozen are worth counting.
fn summarize(subject: &str, count: usize) -> String {
    match count {
        1 => format!("\u{201c}{}\u{201d}", truncate(subject, 40)),
        n => format!("{n} messages"),
    }
}

/// Drops undo entries that mention a permanently deleted message.
///
/// The whole entry goes, not just the message: a partial undo would put some
/// of a batch back and claim to have restored all of it.
fn prune_undo(stack: &mut Vec<Undoable>, gone: &[MessageId]) {
    let gone: HashSet<_> = gone.iter().copied().collect();
    stack.retain(|entry| !entry.moves.iter().any(|(id, _)| gone.contains(id)));
}

pub fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((ix, _)) => format!("{}\u{2026}", &text[..ix]),
        None => text.to_string(),
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<()> for Workspace {}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Built once: each pane draws itself again when what it shows changes
        // (see `panes`), so nothing out here may depend on state that does.
        let look = self.look;

        // Each part is drawn on its own, so that a change shown by one does
        // not cost drawing the rest (see `panes`).
        let row = div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(pane(self, window, cx, panes::SIDEBAR, Self::sidebar_pane))
            .child(self.render_message_list(window, cx))
            .child(pane(self, window, cx, panes::LIST, Self::list_divider))
            .child(pane(self, window, cx, panes::READER, Self::reader_pane));

        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(pane(self, window, cx, panes::RAIL, Self::rail_pane))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .gap(px(tokens::PANE_GAP))
                    .pr(px(tokens::PANE_GAP))
                    .child(pane(self, window, cx, panes::COMMAND, Self::command_pane))
                    .child(row),
            );

        div()
            .key_context("PeakMail")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::close_action))
            .on_action(cx.listener(Self::check_for_updates_action))
            .on_action(cx.listener(Self::save_attachments_action))
            .on_action(cx.listener(Self::preview_attachment_action))
            .on_action(cx.listener(Self::toggle_palette))
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::unsubscribe_action))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::sync))
            .on_action(cx.listener(Self::get_new_mail))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::toggle_density))
            .on_action(cx.listener(Self::toggle_conversations))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_status_bar))
            .on_action(cx.listener(Self::toggle_unified_inbox))
            .on_action(cx.listener(Self::compose_action))
            .on_action(cx.listener(Self::resume_draft_action))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::open_message))
            .on_action(cx.listener(Self::toggle_read))
            .on_action(cx.listener(Self::mark_read))
            .on_action(cx.listener(Self::mark_unread))
            .on_action(cx.listener(Self::toggle_flag))
            .on_action(cx.listener(Self::archive))
            .on_action(cx.listener(Self::move_to_folder))
            .on_action(cx.listener(Self::mark_as_spam))
            .on_action(cx.listener(Self::not_spam))
            .on_action(cx.listener(Self::delete_message))
            .on_action(cx.listener(Self::mark_all_read))
            .on_action(cx.listener(Self::cycle_filter))
            .on_action(cx.listener(Self::toggle_priority_filter))
            .on_action(cx.listener(Self::mark_priority))
            .on_action(cx.listener(Self::quick_reply_1))
            .on_action(cx.listener(Self::quick_reply_2))
            .on_action(cx.listener(Self::quick_reply_3))
            .on_action(cx.listener(Self::toggle_thread_view))
            .on_action(cx.listener(Self::toggle_body_source))
            .on_action(cx.listener(Self::load_older_action))
            .on_action(cx.listener(Self::next_mailbox))
            .on_action(cx.listener(Self::focus_sidebar))
            .on_action(cx.listener(Self::focus_message_list))
            .on_action(cx.listener(Self::sidebar_next))
            .on_action(cx.listener(Self::sidebar_prev))
            .on_action(cx.listener(Self::sidebar_expand))
            .on_action(cx.listener(Self::sidebar_collapse))
            .on_action(cx.listener(Self::prev_mailbox))
            .on_action(cx.listener(Self::copy_sender))
            .on_action(cx.listener(Self::reply_action))
            .on_action(cx.listener(Self::reply_all_action))
            .on_action(cx.listener(Self::forward_action))
            .on_action(cx.listener(Self::select_all_messages_action))
            .on_action(cx.listener(Self::extend_next))
            .on_action(cx.listener(Self::extend_prev))
            .on_action(cx.listener(Self::new_mailbox))
            .on_action(cx.listener(Self::rename_mailbox))
            .on_action(cx.listener(Self::delete_mailbox))
            .on_action(cx.listener(Self::run_extension_command_action))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.drag_to(event.position.x, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(cx)),
            )
            // The window's own surface is the canvas the panes sit on.
            .bg(move || look.get().canvas)
            .font_family(move || look.get().font)
            .text_size(move || look.get().size)
            .text_color(move || look.get().text)
            .line_height(px(crate::settings::LINE))
            .child(pane(self, window, cx, panes::TOP, Self::top_pane))
            .child(body)
            .child(pane(self, window, cx, panes::STATUS, Self::status_pane))
            // Last, so that it is drawn over everything.
            .child(pane(self, window, cx, panes::OVERLAY, Self::overlay_pane))
    }
}

/// The parts of the window, each as [`pane`] draws it again.
impl Workspace {
    fn top_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // How many rows fit, so PageDown moves by a screen rather than a guess.
        let height = window.window_bounds().map_or(800., |(.., height, _)| height);
        self.perf.visible_rows =
            (height / self.settings.messages.row_height().0).floor().max(1.) as usize;
        let theme = cx.theme().clone();
        vec![self.render_top_bar(&theme, cx).into_any_element()]
    }

    fn rail_pane(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        vec![self.render_rail(&theme, cx).into_any_element()]
    }

    fn command_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        vec![self.render_command_bar(&theme, window, cx).into_any_element()]
    }

    fn sidebar_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.sidebar_visible {
            return Vec::new();
        }
        let theme = cx.theme().clone();
        vec![
            self.render_sidebar(&theme, window, cx).into_any_element(),
            self.render_divider(Divider::Sidebar, &theme, cx).into_any_element(),
        ]
    }

    fn list_divider(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        vec![self.render_divider(Divider::List, &theme, cx).into_any_element()]
    }

    pub(crate) fn list_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // The timing readout is a development tool; a release build does not
        // time its own drawing.
        let started = cfg!(debug_assertions).then(Instant::now);
        let pane = self.list_header_pane(window, cx);
        if let Some(started) = started {
            let elapsed = started.elapsed();
            self.perf.record_frame(elapsed);
            #[cfg(debug_assertions)]
            crate::scroll_stress::pane(elapsed);
        }
        pane
    }

    fn reader_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        // The messages are cards of their own on this surround.
        let card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(tokens::PANE_RADIUS))
            .bg(theme.surround)
            .child(self.render_reader(&theme, window, cx));
        vec![card.into_any_element()]
    }

    fn status_pane(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.settings.status_bar {
            // The panes keep the same margin under them as beside them.
            return vec![div().h(px(tokens::PANE_GAP)).flex_shrink_0().into_any_element()];
        }
        let theme = cx.theme().clone();
        vec![self.render_status_bar(&theme, cx).into_any_element()]
    }

    fn overlay_pane(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let mut over = Vec::new();
        // Gone with its message: the name under the pointer went without the
        // pointer leaving it.
        if let Some(crate::peek::Of::Message(message, _)) = self.peek.of()
            && !self.shows(message)
        {
            self.peek.close();
        }
        over.extend(self.peek.render(&theme));
        if self.viewer.as_ref().is_some_and(|viewer| !self.shows(viewer.message())) {
            self.viewer = None;
        }
        over.extend(self.render_viewer(&theme, cx));
        over.extend(self.render_toast(&theme, cx));
        over.extend(self.render_palette(&theme, cx).map(|e| e.into_any_element()));
        over.extend(self.render_folder_menu(&theme, cx).map(|e| e.into_any_element()));
        over.extend(self.render_folder_prompt(&theme, cx).map(|e| e.into_any_element()));
        over
    }
}

/// The parts that show which message is open and what is known about it.
pub(crate) const OPEN_MESSAGE: u32 = panes::TOP
    | panes::COMMAND
    | panes::READER
    | panes::STATUS
    | panes::OVERLAY;

/// The parts that show the list, and where in it the selection is.
const LIST_LANDED: u32 = panes::LIST | panes::COMMAND | panes::STATUS;

/// The parts that show how much is unread where.
const FOLDER_COUNTS: u32 = panes::TOP
    | panes::RAIL
    | panes::COMMAND
    | panes::SIDEBAR
    | panes::STATUS
    | panes::OVERLAY;

/// The height of a frame budget at 120 Hz, used to color the perf readout.
pub const FRAME_BUDGET: Duration = Duration::from_micros(8_333);

#[cfg(test)]
mod tests {
    use super::{Duration, Showing, starts_reading, update_due};

    #[test]
    fn a_check_without_an_answer_is_made_again_sooner() {
        let minutes = |n: u64| Some(Duration::from_secs(n * 60));
        assert!(update_due(None, false), "at the start");
        assert!(!update_due(minutes(5), false));
        assert!(update_due(minutes(60), false));
        assert!(update_due(minutes(5), true));
        assert!(!update_due(minutes(1), true), "but not at every turn");
    }

    #[test]
    fn mail_that_arrives_under_the_cursor_is_not_read() {
        // The bug this exists for: PeakMail sits in the background, a sync
        // fetches mail, the list reloads, and the newest message lands under a
        // stationary cursor. Nobody has seen it. Nothing may mark it read.
        assert!(!starts_reading(Showing::Landed, false));
        assert!(!starts_reading(Showing::Landed, true));
    }

    #[test]
    fn a_message_somebody_moved_to_starts_the_clock() {
        assert!(starts_reading(Showing::Chosen, false));
    }

    #[test]
    fn a_message_already_on_screen_does_not_have_its_deadline_pushed_back() {
        // `sync_open_message` is called again for things that are not a change
        // of message — a reload, a switch into thread view. Restarting the
        // clock each time would mean a message being looked at the whole time
        // is never quite finished being read.
        assert!(!starts_reading(Showing::Chosen, true));
    }


    #[test]
    fn a_travelling_cursor_settles_before_it_would_move_again() {
        // The settle has to be shorter than the gap that counts as
        // travelling. Longer, and a cursor moving at exactly the threshold
        // would start a load, be judged still travelling, and wait again —
        // never reading anything until the movement stopped completely.
        assert!(SETTLE < TRAVELLING, "{SETTLE:?} >= {TRAVELLING:?}");
        // And short enough that arriving somewhere deliberately and looking
        // at it does not feel like waiting.
        assert!(SETTLE <= std::time::Duration::from_millis(150), "{SETTLE:?}");
    }

    #[test]
    fn a_previewed_file_is_readable_by_nobody_else() {
        let path = write_to_preview_dir("statement.pdf", b"%PDF-1.4").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"%PDF-1.4");

        // An attachment can be a bank statement and the temp directory is
        // shared with every other account on the machine.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let file = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file, 0o600, "file mode {file:o}");
            let dir =
                std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir, 0o700, "directory mode {dir:o}");
        }

        clear_preview_dir(&path);
        assert!(!path.exists(), "and it does not outlive the preview");
    }

    #[test]
    fn a_previewed_file_keeps_its_extension_but_not_its_path() {
        // Quick Look picks its previewer from the extension, so the name has
        // to survive. What must not survive is the rest of it: this name is a
        // stranger's, and joining it whole would write outside the directory.
        let path = write_to_preview_dir("../../../../etc/passwd", b"x").unwrap();
        assert_eq!(path.file_name().unwrap(), "passwd");
        assert_eq!(path.parent(), path.parent());
        assert!(
            path.starts_with(std::env::temp_dir()),
            "escaped to {}",
            path.display(),
        );
        clear_preview_dir(&path);
    }

    #[test]
    fn two_previews_of_the_same_name_do_not_collide() {
        // Two messages both carrying `scan.pdf` is ordinary, and the second
        // must not overwrite the first while it is still on screen.
        let one = write_to_preview_dir("scan.pdf", b"first").unwrap();
        let two = write_to_preview_dir("scan.pdf", b"second").unwrap();

        assert_ne!(one, two);
        assert_eq!(std::fs::read(&one).unwrap(), b"first");
        assert_eq!(std::fs::read(&two).unwrap(), b"second");

        clear_preview_dir(&one);
        clear_preview_dir(&two);
    }
    use peakmail_core::AccountId;

    use super::{
        Account, Envelope, Landing, Mailbox, MailboxId, MailboxRole, MessageId, Progress, Scope,
        Undoable, arrange_accounts, clear_preview_dir, cursor_after_removal, describe_progress,
        folder_is_syncing, fraction_within_account, move_destinations, prune_undo, row_for,
        SETTLE, TRAVELLING, goes_along, only_begun, own_folder, sanitize_filename, scope_holds, still_to_come, summarize, write_to_preview_dir,
    };

    fn mailbox(id: i64, account: i64) -> Mailbox {
        Mailbox {
            id: MailboxId(id),
            account_id: AccountId(account),
            path: "INBOX".into(),
            name: "Inbox".into(),
            role: MailboxRole::Inbox,
            total: 0,
            unread: 0,
            server_total: 0,
            synced: true,
            tabs: None,
            unread_threads: None,
        }
    }

    fn folder(id: i64, account: i64, path: &str) -> Mailbox {
        // The role comes from the path, the way the store's does: a helper
        // that made everything an inbox would let a test about special
        // folders pass without one.
        Mailbox {
            path: path.into(),
            name: path.into(),
            role: MailboxRole::guess(path),
            ..mailbox(id, account)
        }
    }

    use super::{count_tabs, read_in};
    use peakmail_core::{InboxTab, TabCount};

    fn sorted(id: i64, account: i64, unread: [u32; 5]) -> Mailbox {
        Mailbox {
            unread: unread.iter().sum(),
            total: unread.iter().sum::<u32>() * 2,
            tabs: Some(unread.map(|n| TabCount { total: n * 2, unread: n, unread_threads: n.div_ceil(2) })),
            unread_threads: Some(unread.map(|n| n.div_ceil(2)).iter().sum()),
            ..folder(id, account, "INBOX")
        }
    }

    #[test]
    fn an_inbox_without_tabs_counts_for_the_first_beside_one_that_has_them() {
        let plain = Mailbox { total: 10, unread: 4, ..folder(2, 2, "INBOX") };
        let archive = Mailbox { total: 90, unread: 90, ..folder(3, 1, "Archive") };
        let boxes = [sorted(1, 1, [3, 0, 0, 7, 0]), plain, archive];
        let unread = |scope| count_tabs(scope, &boxes).map(|tabs| tabs.map(|tab| tab.unread));
        let all = count_tabs(Scope::Everything, &boxes).unwrap();
        assert_eq!(all.map(|tab| tab.unread_threads), [2 + 4, 0, 0, 4, 0], "messages, where conversations are not known");

        assert_eq!(unread(Scope::Everything), Some([7, 0, 0, 7, 0]));
        assert_eq!(unread(Scope::Account(AccountId(1))), Some([3, 0, 0, 7, 0]));
        assert_eq!(unread(Scope::Mailbox(MailboxId(1))), Some([3, 0, 0, 7, 0]));
        assert_eq!(unread(Scope::Mailbox(MailboxId(2))), None, "nobody sorts this one");
        assert_eq!(unread(Scope::Mailbox(MailboxId(3))), None);
    }

    #[test]
    fn marking_a_tab_read_leaves_the_others_as_they_are() {
        let left = |mut folder: Mailbox, tab| {
            read_in(&mut folder, tab);
            (folder.unread, folder.tabs.map(|tabs| tabs.map(|tab| tab.unread)))
        };
        let inbox = || sorted(1, 1, [3, 1, 0, 7, 0]);
        assert_eq!(left(inbox(), Some(InboxTab::Updates)), (4, Some([3, 1, 0, 0, 0])));
        assert_eq!(left(inbox(), None), (0, Some([0; 5])));
        let mut some = inbox();
        assert_eq!((some.waiting(), some.unread_threads), (2, Some(7)));
        read_in(&mut some, Some(InboxTab::Updates));
        assert_eq!((some.waiting(), some.unread_threads), (2, Some(3)));
        read_in(&mut some, None);
        assert_eq!((some.waiting(), some.unread_threads), (0, Some(0)));
        let plain = || Mailbox { unread: 4, ..folder(2, 2, "INBOX") };
        assert_eq!(left(plain(), Some(InboxTab::Primary)), (0, None));
        assert_eq!(left(plain(), Some(InboxTab::Updates)), (4, None));
    }

    #[test]
    fn an_empty_folder_is_empty_while_the_others_are_synced() {
        let empty = folder(1, 1, "Spambox");
        let unseen = Mailbox { synced: false, ..folder(2, 1, "Old") };
        let filling = Mailbox { server_total: 40, ..folder(3, 1, "INBOX") };
        let boxes = [empty, unseen, filling];

        assert!(!still_to_come(Scope::Mailbox(MailboxId(1)), &boxes), "the server said it is empty");
        assert!(still_to_come(Scope::Mailbox(MailboxId(2)), &boxes), "nobody has asked yet");
        assert!(still_to_come(Scope::Mailbox(MailboxId(3)), &boxes), "forty are on their way");
        assert!(still_to_come(Scope::Everything, &boxes));
        assert!(still_to_come(Scope::Everything, &[]), "an account that is only now being read");
    }

    #[test]
    fn a_conversation_over_two_accounts_is_filed_in_each_of_them() {
        let boxes = [
            folder(1, 1, "INBOX"),
            folder(2, 1, "Trash"),
            folder(3, 1, "Receipts"),
            folder(4, 2, "INBOX"),
            folder(5, 2, "Trash"),
            folder(6, 3, "INBOX"),
        ];
        let goes = |home, target| own_folder(&boxes, MailboxId(home), MailboxId(target));

        assert_eq!(goes(1, 2), Some(MailboxId(2)));
        assert_eq!(goes(4, 2), Some(MailboxId(5)), "the other account's own Trash");
        assert_eq!(goes(6, 2), None, "an account without one keeps its message");
        assert_eq!(goes(1, 3), Some(MailboxId(3)));
        assert_eq!(goes(4, 3), None, "a folder of one's own has no counterpart");
    }

    fn account(id: i64, name: &str) -> Account {
        Account {
            id: AccountId(id),
            name: name.into(),
            email: format!("{name}@example.com"),
            color: 0,
        }
    }

    fn envelope(id: i64, account: i64, mailbox: i64) -> Envelope {
        Envelope {
            id: MessageId(id),
            account_id: AccountId(account),
            mailbox_id: MailboxId(mailbox),
            thread_id: peakmail_core::ThreadId(id),
            from: peakmail_core::Address::new("Ana", "ana@example.com"),
            subject: "Subject".into(),
            date: 0,
            snippet: String::new(),
            flags: peakmail_core::Flags::default(),
            has_attachments: false,
            size: 0,
            group: None,
        }
    }

    #[test]
    fn changes_go_into_the_list_where_they_belong() {
        let dated = |id: i64, date: i64| Envelope { date, ..envelope(id, 1, 1) };
        let list = || super::MessageRows::from(vec![dated(1, 90), dated(2, 80), dated(3, 70), dated(4, 60)]);
        let ids = |rows: &super::MessageRows| rows.iter().map(|e| e.id.0).collect::<Vec<_>>();
        let thread = |ids: &[i64]| ids.iter().map(|&id| peakmail_core::ThreadId(id)).collect::<Vec<_>>();
        let check = |rows: &super::MessageRows| {
            for (index, row) in rows.iter().enumerate() {
                assert_eq!(rows.position_of(row.id), Some(index));
            }
        };

        let mut rows = list();
        let read = Envelope { flags: peakmail_core::Flags(peakmail_core::Flags::SEEN), ..dated(2, 80) };
        rows.patch(&thread(&[2]), vec![read]);
        assert_eq!(ids(&rows), [1, 2, 3, 4]);
        assert!(rows[1].flags.is_seen());

        rows.patch(&thread(&[9]), vec![dated(9, 95)]);
        assert_eq!(ids(&rows), [9, 1, 2, 3, 4], "new mail");
        rows.patch(&thread(&[3]), Vec::new());
        assert_eq!(ids(&rows), [9, 1, 2, 4], "one that went");
        check(&rows);

        // An answer: the conversation has another newest message, and moves up.
        let answered = Envelope { thread_id: peakmail_core::ThreadId(4), ..dated(12, 99) };
        rows.patch(&thread(&[4, 5]), vec![answered, dated(5, 10)]);
        assert_eq!(ids(&rows), [12, 9, 1, 2, 5]);
        check(&rows);

        let mut none = super::MessageRows::default();
        none.patch(&thread(&[1]), vec![dated(1, 5)]);
        assert_eq!(ids(&none), [1]);
    }

    #[test]
    fn what_is_undone_is_back_where_it_was_whichever_way_the_list_runs() {
        let dated = |id: i64| Envelope { date: 100 - id, ..envelope(id, 1, 1) };
        for reversed in [false, true] {
            let mut rows = super::MessageRows::from((1..=6).map(dated).collect::<Vec<_>>());
            if reversed {
                rows.reverse();
            }
            let before: Vec<_> = rows.iter().map(|e| e.id).collect();

            let ids = [MessageId(1), MessageId(4), MessageId(6)];
            let (_, taken) = rows.remove(&ids).unwrap();
            assert_eq!(rows.len(), 3);
            rows.put_back(taken.clone());
            // A reload that was quicker has them already.
            rows.put_back(taken);

            assert_eq!(rows.iter().map(|e| e.id).collect::<Vec<_>>(), before);
            for (index, id) in before.iter().enumerate() {
                assert_eq!(rows.position_of(*id), Some(index));
            }
        }
    }

    #[test]
    fn all_marks_share_the_snapshot_and_stay_on_the_original_messages() {
        let mut rows = super::MessageRows::from(vec![envelope(9, 1, 1), envelope(4, 1, 1)]);
        let mut marks = rows.all_marks();
        let ids = rows.ordered_marks(&marks);
        assert!(std::sync::Arc::ptr_eq(&ids, &rows.ordered_marks(&marks)));
        let summary = rows.summary_for(&marks).unwrap();
        assert_eq!((summary.rows, summary.messages), (2, 2));
        rows.reverse();
        assert_eq!(rows.ordered_marks(&marks).as_slice(), [MessageId(4), MessageId(9)]);
        let refreshed = super::MessageRows::from(vec![envelope(12, 1, 1), envelope(4, 1, 1)]);
        assert_eq!(refreshed.ordered_marks(&marks).as_slice(), [MessageId(4)]);
        assert!(refreshed.summary_for(&marks).is_none());
        std::sync::Arc::make_mut(&mut marks).remove(&MessageId(9));
        assert_eq!(rows.position_of(MessageId(9)), Some(1));
        assert_eq!(rows.ordered_marks(&marks).as_slice(), [MessageId(4)]);
        assert_eq!(ids.as_slice(), [MessageId(9), MessageId(4)]);
    }

    #[test]
    fn row_index_tracks_sparse_marks_reorder_and_removal() {
        let mut rows = super::MessageRows::from((1..=128).map(|i| envelope(i, 1, 1)).collect::<Vec<_>>());
        let marks = std::sync::Arc::new([MessageId(99), MessageId(3), MessageId(999)]
            .into_iter().map(|id| (id, 0)).collect());
        assert_eq!(rows.ordered_marks(&marks).as_slice(), [MessageId(3), MessageId(99)]);
        let old = rows.key_at();
        rows.reverse();
        assert_eq!(old(0), 1);
        assert_eq!(rows.ordered_marks(&marks).as_slice(), [MessageId(99), MessageId(3)]);
        let (cursor, removed) = rows.remove(&[MessageId(3), MessageId(999), MessageId(99), MessageId(3)]).unwrap();
        assert_eq!((cursor, removed.len()), (29, 2));
        assert!(rows.remove(&[MessageId(3)]).is_none());
        assert!(rows.ordered_marks(&marks).is_empty());
        for (i, e) in rows.iter().enumerate() {
            assert_eq!(rows.position_of(e.id), Some(i));
            assert_eq!(rows.key_at()(i), e.id.0 as u64);
        }
    }

    #[test]
    #[ignore = "large synthetic mailbox; run with --ignored --nocapture"]
    fn stress_message_rows() {
        use std::hint::black_box;
        use std::time::Instant;
        for n in [10_000, 100_000, super::LIST_LIMIT] {
            let data = (1..=n).map(|i| envelope(i as i64, 1, 1)).collect::<Vec<_>>();
            let start = Instant::now();
            let mut rows = super::MessageRows::from(data);
            let build = start.elapsed();
            let start = Instant::now();
            for _ in 0..100 {
                black_box(rows.iter().map(|e| e.id.0 as u64).collect::<Vec<_>>());
            }
            let rebuild = start.elapsed();
            let start = Instant::now();
            for _ in 0..100 {
                drop(black_box(rows.key_at()));
            }
            let share = start.elapsed();
            let marks = std::sync::Arc::new(rows.iter().step_by(2).map(|e| (e.id, 0)).collect());
            let start = Instant::now();
            let ids = rows.ordered_marks(&marks);
            let select = start.elapsed();
            assert_eq!(ids.len(), n / 2);
            let start = Instant::now();
            for _ in 0..101 {
                black_box(&mut rows).reverse();
            }
            let reverse = start.elapsed();
            let start = Instant::now();
            let (cursor, removed) = rows.remove(&ids).unwrap();
            assert_eq!(cursor, 1);
            assert_eq!(removed.len(), n / 2);
            assert_eq!(rows.len(), n / 2);
            let bulk = start.elapsed();
            let key_at = rows.key_at();
            for i in 0..rows.len() {
                let key = key_at(i);
                assert_eq!(key as usize, n - i * 2);
                assert_eq!(rows.position_of(MessageId(key as i64)), Some(i));
            }
            println!("rows={n} index={build:?} 100x rebuild={rebuild:?} share={share:?} select={select:?} 101x reverse={reverse:?} remove={bulk:?}");
        }
    }

    #[test]
    fn deleting_moves_the_cursor_up_rather_than_onto_the_next_message() {
        // The replacement row is mail that has not been looked at yet.
        // Landing on it means the message after the one you threw away is
        // opened — and marked read — by the act of throwing the first away.
        assert_eq!(cursor_after_removal(4, 9, Landing::Previous), 3);
    }

    #[test]
    fn filing_moves_the_cursor_on_through_the_list() {
        // Archiving what you were reading carries you forward, which is the
        // direction you were already going.
        assert_eq!(cursor_after_removal(4, 9, Landing::Replacement), 4);
    }

    #[test]
    fn deleting_the_top_message_stays_at_the_top() {
        // There is no row above the first one, and moving "up" off the top is
        // not something the list can do.
        assert_eq!(cursor_after_removal(0, 5, Landing::Previous), 0);
    }

    #[test]
    fn deleting_the_last_message_lands_on_what_is_left() {
        // Removing the final row leaves the cursor past the end unless it is
        // pulled back, which is a selection nothing can draw.
        assert_eq!(cursor_after_removal(5, 5, Landing::Replacement), 4);
        assert_eq!(cursor_after_removal(5, 5, Landing::Previous), 4);
    }

    #[test]
    fn emptying_the_list_leaves_the_cursor_somewhere_representable() {
        assert_eq!(cursor_after_removal(3, 0, Landing::Previous), 0);
        assert_eq!(cursor_after_removal(3, 0, Landing::Replacement), 0);
    }

    #[test]
    fn deleting_a_run_goes_above_the_whole_run() {
        // A multi-selection removes several rows; "up one" means up from the
        // earliest of them, not up from wherever the cursor happened to sit.
        assert_eq!(cursor_after_removal(6, 20, Landing::Previous), 5);
    }

    #[test]
    fn a_move_is_offered_every_folder_but_the_one_it_is_in() {
        let boxes = [folder(1, 1, "INBOX"), folder(2, 1, "Archive"), folder(3, 1, "Spam")];
        let mail = super::MessageRows::from(vec![envelope(10, 1, 1)]);
        let accounts = [account(1, "Work")];

        let destinations = move_destinations(&boxes, &mail, &[MessageId(10)], &accounts);
        let paths: Vec<_> = destinations.iter().map(|d| d.path.to_string()).collect();

        assert_eq!(paths, ["Archive", "Spam"], "moving into the current folder does nothing");
    }

    #[test]
    fn a_selection_spanning_two_accounts_has_nowhere_to_go() {
        // IMAP has no move between servers, and pretending otherwise would
        // mean uploading a copy under a different identity. An empty list is
        // the honest answer; a list that fails on use is not.
        let boxes = [folder(1, 1, "INBOX"), folder(2, 2, "INBOX")];
        let mail = super::MessageRows::from(vec![envelope(10, 1, 1), envelope(11, 2, 2)]);
        let accounts = [account(1, "Work"), account(2, "Home")];

        assert!(
            move_destinations(&boxes, &mail, &[MessageId(10), MessageId(11)], &accounts).is_empty()
        );
    }

    #[test]
    fn only_the_selections_own_account_is_offered() {
        let boxes = [folder(1, 1, "INBOX"), folder(2, 1, "Archive"), folder(3, 2, "Archive")];
        let mail = super::MessageRows::from(vec![envelope(10, 1, 1)]);
        let accounts = [account(1, "Work"), account(2, "Home")];

        let destinations = move_destinations(&boxes, &mail, &[MessageId(10)], &accounts);
        assert_eq!(destinations.len(), 1);
        assert_eq!(destinations[0].id, MailboxId(2));
        assert_eq!(
            destinations[0].account.to_string(),
            "Work",
            "with two accounts configured, a folder called Archive needs saying whose"
        );
    }

    #[test]
    fn one_account_needs_no_account_label() {
        let boxes = [folder(1, 1, "INBOX"), folder(2, 1, "Archive")];
        let mail = super::MessageRows::from(vec![envelope(10, 1, 1)]);
        let accounts = [account(1, "Work")];

        let destinations = move_destinations(&boxes, &mail, &[MessageId(10)], &accounts);
        assert_eq!(destinations[0].account.to_string(), "", "there is nothing to disambiguate");
    }

    #[test]
    fn a_selection_from_several_folders_keeps_all_of_them_as_destinations() {
        // Two messages from two folders: each is still somewhere the other one
        // could go, so excluding either would be wrong.
        let boxes = [folder(1, 1, "INBOX"), folder(2, 1, "Archive"), folder(3, 1, "Spam")];
        let mail = super::MessageRows::from(vec![envelope(10, 1, 1), envelope(11, 1, 2)]);
        let accounts = [account(1, "Work")];

        let destinations = move_destinations(&boxes, &mail, &[MessageId(10), MessageId(11)], &accounts);
        assert_eq!(destinations.len(), 3);
    }

    #[test]
    fn nothing_selected_offers_nothing() {
        let boxes = [folder(1, 1, "INBOX"), folder(2, 1, "Archive")];
        assert!(move_destinations(&boxes, &Default::default(), &[], &[account(1, "Work")]).is_empty());
    }

    #[test]
    fn filing_inside_a_folder_view_takes_the_message_out_of_it() {
        let boxes = [mailbox(1, 1), mailbox(2, 1)];
        assert!(!scope_holds(Scope::Mailbox(MailboxId(1)), None, &boxes, MailboxId(2)));
        assert!(scope_holds(Scope::Mailbox(MailboxId(1)), None, &boxes, MailboxId(1)));
    }

    #[test]
    fn all_mail_holds_every_inbox_and_nothing_else() {
        let boxes = [mailbox(1, 1), mailbox(2, 2), folder(3, 1, "Archive"), folder(4, 2, "Trash")];
        // Moving mail back into any account's inbox keeps it in All Mail.
        assert!(scope_holds(Scope::Everything, None, &boxes, MailboxId(1)));
        assert!(scope_holds(Scope::Everything, None, &boxes, MailboxId(2)));
        // Archiving or deleting from All Mail takes the row out.
        assert!(!scope_holds(Scope::Everything, None, &boxes, MailboxId(3)));
        assert!(!scope_holds(Scope::Everything, None, &boxes, MailboxId(4)));
    }

    #[test]
    fn filing_inside_a_search_of_all_mail_keeps_the_row() {
        // The search covers the archive too, so the message is still one of
        // its answers; only its folder changes.
        let boxes = [mailbox(1, 1), folder(3, 1, "Archive"), folder(4, 1, "Trash"), folder(5, 1, "Junk")];
        let holds = |typed: &str, id| {
            scope_holds(Scope::Everything, Some(&peakmail_store::search::Search::parse(typed, 0)), &boxes, MailboxId(id))
        };
        assert!(holds("invoice", 3));
        // Deleting a result, or calling it junk, takes it out.
        assert!(!holds("invoice", 4));
        assert!(!holds("invoice", 5));
        // With `in:`, what counts is the folder asked for.
        assert!(!holds("invoice in:inbox", 3));
        assert!(!holds("invoice in:junk", 4));
        assert!(holds("invoice in:trash", 4));
    }

    #[test]
    fn a_search_waits_only_for_a_word_barely_begun() {
        assert!(only_begun("t"));
        assert!(only_begun("cloudflare wo"));
        assert!(!only_begun("thu"));
        assert!(!only_begun("from:a"), "an operator is asked of one column");
        assert!(!only_begun(""), "clearing the box shows the folder at once");
    }

    #[test]
    fn archiving_a_conversation_leaves_what_was_sent_or_thrown_away() {
        let mut boxes = [mailbox(1, 1), folder(2, 1, "Sent"), folder(3, 1, "Trash"), folder(4, 1, "Archive")];
        boxes[1].role = MailboxRole::Sent;
        boxes[2].role = MailboxRole::Trash;
        boxes[3].role = MailboxRole::Archive;
        let [inbox, sent, trash, archive] = [1, 2, 3, 4].map(MailboxId);

        assert!(goes_along(&boxes, inbox, archive));
        assert!(!goes_along(&boxes, sent, archive));
        assert!(!goes_along(&boxes, trash, archive));
        assert!(goes_along(&boxes, sent, trash), "deleting it deletes all of it");
    }

        fn syncing(pairs: &[(&str, &str)]) -> std::collections::HashSet<(String, String)> {
        pairs.iter().map(|(a, f)| ((*a).to_string(), (*f).to_string())).collect()
    }

    #[test]
    fn only_the_folder_being_synced_wears_the_spinner() {
        let set = syncing(&[("me@example.com", "INBOX")]);

        assert!(folder_is_syncing(&set, "me@example.com", Some("INBOX")));
        assert!(!folder_is_syncing(&set, "me@example.com", Some("Archive")));
        // The same folder name in another account is another folder.
        assert!(!folder_is_syncing(&set, "other@example.com", Some("INBOX")));
    }

    #[test]
    fn an_account_is_syncing_while_any_of_its_folders_is() {
        let set = syncing(&[("me@example.com", "[Gmail]/All Mail")]);

        assert!(folder_is_syncing(&set, "me@example.com", None));
        assert!(!folder_is_syncing(&set, "other@example.com", None));
        assert!(!folder_is_syncing(&syncing(&[]), "me@example.com", None));
    }

    #[test]
    fn an_address_is_matched_however_the_config_capitalised_it() {
        let set = syncing(&[("Me@Example.com", "INBOX")]);
        assert!(folder_is_syncing(&set, "me@example.com", Some("INBOX")));

        // The path is not: a server is free to have both.
        let set = syncing(&[("me@example.com", "inbox")]);
        assert!(!folder_is_syncing(&set, "me@example.com", Some("INBOX")));
    }

    #[test]
    fn a_message_reached_from_elsewhere_is_found_on_its_own_row() {
        let rows = super::MessageRows::from(vec![envelope(1, 1, 1), envelope(2, 1, 1)]);
        assert_eq!(row_for(&rows, MessageId(2)), Some(1));
        assert_eq!(row_for(&rows, MessageId(9)), None);
    }

    #[test]
    fn a_message_inside_a_conversation_is_found_on_the_conversations_row() {
        // What happens when the list is grouped: the row carries the newest
        // message's id, and the message being looked for is an older one in
        // the same thread. Without this the cursor falls back to the top of
        // the list, which is a different message entirely.
        let mut newest = envelope(10, 1, 1);
        newest.group = Some(peakmail_core::Group {
            ids: vec![MessageId(10), MessageId(4)],
            unread: 0,
            whole: 0,
            participants: Vec::new(),
        });
        let rows = super::MessageRows::from(vec![envelope(1, 1, 1), newest]);

        assert_eq!(row_for(&rows, MessageId(4)), Some(1));
    }

    #[test]
    fn the_sidebar_draws_the_accounts_in_the_order_they_were_dragged_into() {
        let accounts = [account(1, "work"), account(2, "home"), account(3, "list")];
        let order = vec!["home@example.com".to_string(), "work@example.com".to_string()];

        let arranged = arrange_accounts(&accounts, &order);
        assert_eq!(
            arranged.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["home", "work", "list"],
            "the two that were arranged, then the one that was not",
        );
    }

    #[test]
    fn an_arrangement_matches_an_address_however_it_is_capitalised() {
        let accounts = [account(1, "work"), account(2, "home")];
        let order = vec!["HOME@EXAMPLE.COM".to_string()];

        assert_eq!(arrange_accounts(&accounts, &order)[0].name, "home");
    }

    #[test]
    fn with_nothing_arranged_the_store_order_stands() {
        let accounts = [account(1, "work"), account(2, "home")];
        assert_eq!(
            arrange_accounts(&accounts, &[]).iter().map(|a| a.id).collect::<Vec<_>>(),
            [AccountId(1), AccountId(2)],
        );
    }

    #[test]
    fn an_account_view_holds_its_own_inbox_and_nothing_else() {
        let boxes = [mailbox(1, 1), mailbox(2, 2), folder(3, 1, "Archive")];
        assert!(scope_holds(Scope::Account(AccountId(1)), None, &boxes, MailboxId(1)));
        // Another account's inbox.
        assert!(!scope_holds(Scope::Account(AccountId(1)), None, &boxes, MailboxId(2)));
        // This account, but archiving from the account row takes the row out
        // of the list rather than leaving it there pointing at a folder the
        // list is not showing.
        assert!(!scope_holds(Scope::Account(AccountId(1)), None, &boxes, MailboxId(3)));
        // A folder the sidebar has not heard of is not in any account's view.
        assert!(!scope_holds(Scope::Account(AccountId(1)), None, &boxes, MailboxId(99)));
    }


    fn entry(summary: &str, ids: &[u64]) -> Undoable {
        Undoable {
            summary: summary.into(),
            moves: ids.iter().map(|id| (MessageId(*id as i64), MailboxId(1))).collect(),
            counted: Vec::new(),
            taken: None,
        }
    }

    #[test]
    fn one_message_is_named_and_several_are_counted() {
        assert_eq!(summarize("Invoice", 1), "\u{201c}Invoice\u{201d}");
        assert_eq!(summarize("Invoice", 4), "4 messages");
        // A subject long enough to push the metrics off the status bar is cut.
        assert!(summarize(&"x".repeat(200), 1).ends_with("\u{2026}\u{201d}"));
    }

    #[test]
    fn a_permanent_delete_drops_the_undo_entries_that_mention_it() {
        let mut stack = vec![entry("a", &[1, 2]), entry("b", &[3]), entry("c", &[4, 5])];
        prune_undo(&mut stack, &[MessageId(3)]);
        let left: Vec<_> = stack.iter().map(|entry| entry.summary.as_str()).collect();
        assert_eq!(left, ["a", "c"]);
    }

    #[test]
    fn a_batch_with_one_deleted_message_is_dropped_whole() {
        // Restoring two of three and reporting "3 messages" would be a lie.
        let mut stack = vec![entry("3 messages", &[1, 2, 3])];
        prune_undo(&mut stack, &[MessageId(2)]);
        assert!(stack.is_empty());
    }

    #[test]
    fn deleting_something_never_moved_leaves_the_stack_alone() {
        let mut stack = vec![entry("a", &[1, 2])];
        prune_undo(&mut stack, &[MessageId(9)]);
        assert_eq!(stack.len(), 1);
    }

    /// Selection arithmetic, extracted so the range and toggle rules can be
    /// checked without a window.
    ///
    /// Mirrors `Workspace::extend_to` — a shift-range runs between the anchor
    /// and the cursor regardless of which came first.
    fn range(anchor: usize, index: usize, len: usize) -> Vec<usize> {
        if len == 0 {
            return Vec::new();
        }
        let index = index.min(len - 1);
        let (low, high) = if anchor <= index { (anchor, index) } else { (index, anchor) };
        (low..=high).collect()
    }

    #[test]
    fn a_shift_range_runs_both_ways_from_the_anchor() {
        assert_eq!(range(2, 5, 10), vec![2, 3, 4, 5]);
        assert_eq!(range(5, 2, 10), vec![2, 3, 4, 5], "dragging back up selects the same rows");
        assert_eq!(range(3, 3, 10), vec![3]);
    }

    #[test]
    fn a_range_past_the_end_is_clamped_rather_than_panicking() {
        assert_eq!(range(8, 99, 10), vec![8, 9]);
        assert!(range(0, 5, 0).is_empty());
    }

    #[test]
    fn a_traversal_in_a_filename_cannot_escape_the_folder() {
        // The name came from whoever sent the mail.
        assert_eq!(sanitize_filename("../../.ssh/authorized_keys"), "authorized_keys");
        assert_eq!(sanitize_filename("/etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(r"..\..\windows\system32\evil.dll"), "evil.dll");
    }

    #[test]
    fn a_leading_dot_does_not_produce_a_hidden_file() {
        assert_eq!(sanitize_filename(".bashrc"), "bashrc");
    }

    #[test]
    fn control_characters_and_colons_are_replaced() {
        assert_eq!(sanitize_filename("re\u{7}port:v2.pdf"), "re_port_v2.pdf");
    }

    #[test]
    fn an_unusable_name_still_produces_a_file() {
        assert_eq!(sanitize_filename(""), "attachment");
        assert_eq!(sanitize_filename("   "), "attachment");
        assert_eq!(sanitize_filename("/"), "attachment");
    }

    #[test]
    fn an_ordinary_name_is_left_alone() {
        assert_eq!(sanitize_filename("Q3 report (final).pdf"), "Q3 report (final).pdf");
        assert_eq!(sanitize_filename("Hợp đồng số 3.docx"), "Hợp đồng số 3.docx");
        assert_eq!(sanitize_filename("console.log"), "console.log");
        assert_eq!(sanitize_filename("COM10.txt"), "COM10.txt");
    }

    #[test]
    fn names_windows_cannot_save_are_changed() {
        assert_eq!(sanitize_filename("What?.pdf"), "What_.pdf");
        assert_eq!(sanitize_filename("a<b>|\"c*.txt"), "a_b___c_.txt");
        assert_eq!(sanitize_filename("notes.txt. . "), "notes.txt");
        assert_eq!(sanitize_filename("..."), "attachment");
        for name in ["CON", "nul.txt", "Com1.log", "LPT9", "aux .txt"] {
            assert_eq!(sanitize_filename(name), format!("_{name}"));
        }
    }

    #[test]
    fn a_name_cannot_hide_its_extension() {
        assert_eq!(sanitize_filename("invoice_\u{202e}fdp.exe"), "invoice_fdp.exe");
    }

    #[cfg(windows)]
    #[test]
    fn a_saved_file_is_marked_as_coming_from_outside() {
        let path = std::env::temp_dir().join(format!("peakmail-zone-{}.txt", std::process::id()));
        std::fs::write(&path, "hello").unwrap();
        super::mark_from_internet(&path);
        let mut stream = path.clone().into_os_string();
        stream.push(":Zone.Identifier");
        let mark = std::fs::read_to_string(&stream).unwrap();
        assert!(mark.contains("ZoneId=3"), "{mark}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_step_says_which_account_it_belongs_to_when_several_are_running() {
        let step = Progress::Folder { name: "INBOX".into(), done: 2, total: 8 };

        assert_eq!(describe_progress(&step, Some("Work")), "Work: Syncing INBOX (3/8)");
        // One account: naming it every line would be noise.
        assert_eq!(describe_progress(&step, None), "Syncing INBOX (3/8)");
    }

    #[test]
    fn the_closing_report_is_not_given_a_second_account_name() {
        // `describe_sync` already opens with the account.
        let report = peakmail_net::SyncReport { account: "Work".into(), ..Default::default() };
        let line = describe_progress(&Progress::Done(report), Some("Work"));
        assert_eq!(line, "Work: up to date");
    }

    #[test]
    fn an_account_with_mail_and_no_settings_is_noticed() {
        let config = |email: &str| peakmail_net::AccountConfig { email: email.into(), ..Default::default() };
        let mut stored = account(1, "Home");
        stored.email = "Wes@Example.com".into();
        assert!(super::accounts_without_settings(std::slice::from_ref(&stored), &[config("wes@example.com")]).is_empty());
        // The settings lost, or only another account's left.
        assert_eq!(super::accounts_without_settings(std::slice::from_ref(&stored), &[]), ["Wes@Example.com"]);
        assert_eq!(super::accounts_without_settings(&[stored], &[config("work@example.com")]), ["Wes@Example.com"]);
    }

    #[test]
    fn a_sync_that_left_the_inbox_out_did_not_work() {
        let mut report = peakmail_net::imap::SyncReport::default();
        assert_eq!(super::inbox_skipped(&report), None);
        report.skipped = vec![("Notes".into(), "cannot be selected".into())];
        assert_eq!(super::inbox_skipped(&report), None, "a folder nobody waits on");
        report.skipped.push(("INBOX".into(), "the connection closed".into()));
        assert!(super::inbox_skipped(&report).is_some_and(|said| said.contains("the connection closed")));
    }

    #[test]
    fn a_folder_finishing_moves_the_bar_forward_and_nothing_else_does() {
        let listing = fraction_within_account(&Progress::ListingFolders);
        assert_eq!(listing, None, "waiting on a server is not progress that can be measured");

        let started = Progress::Folder { name: "INBOX".into(), done: 0, total: 4 };
        let half = Progress::Folder { name: "Sent".into(), done: 2, total: 4 };
        assert_eq!(fraction_within_account(&started), Some(0.));
        assert_eq!(fraction_within_account(&half), Some(0.5));
    }


    /// Which accounts a sync visits, and which it leaves alone.
    mod sync_selection {
        use std::{
            collections::{BTreeSet, HashMap},
            time::{Duration, Instant},
        };

        use super::super::{AccountProblem, account_key, accounts_to_sync};

        fn config(email: &str) -> peakmail_net::AccountConfig {
            peakmail_net::AccountConfig { name: email.into(), email: email.into(), ..Default::default() }
        }

        fn emails(accounts: &[peakmail_net::AccountConfig]) -> Vec<&str> {
            accounts.iter().map(|a| a.email.as_str()).collect()
        }

        #[test]
        fn a_watcher_syncs_only_the_account_it_watches() {
            // The bug: one Gmail inbox changing logged in to all ten accounts,
            // four of them on one shared host that counted the logins.
            let accounts = vec![config("wes@studio.example"), config("wes@side.example"), config("wes@other.example")];
            let only: BTreeSet<String> = ["wes@studio.example".to_string()].into_iter().collect();
            let chosen = accounts_to_sync(accounts.clone(), Some(&only), &HashMap::new(), Instant::now());
            assert_eq!(emails(&chosen), ["wes@studio.example"]);

            // Somebody pressing the key still gets everything.
            assert_eq!(accounts_to_sync(accounts, None, &HashMap::new(), Instant::now()).len(), 3);
        }

        #[test]
        fn a_refused_login_is_left_alone_by_watchers_for_an_hour_but_not_by_a_person() {
            let accounts = vec![config("Wes@Side.example")];
            let only: BTreeSet<String> = [account_key("wes@side.example")].into_iter().collect();
            let mut problems = HashMap::new();
            problems.insert(account_key("wes@side.example"), AccountProblem::refused("no".into()));

            let now = Instant::now();
            assert!(accounts_to_sync(accounts.clone(), Some(&only), &problems, now).is_empty());
            assert_eq!(accounts_to_sync(accounts.clone(), None, &problems, now).len(), 1, "pressed, so tried");

            let later = now + AccountProblem::REFUSED_FOR + Duration::from_secs(1);
            assert_eq!(accounts_to_sync(accounts.clone(), Some(&only), &problems, later).len(), 1, "an hour on, tried again");

            // A server that is merely unreachable is not a password problem, and
            // is retried as soon as anybody asks.
            problems.insert(account_key("wes@side.example"), AccountProblem::unreachable("timed out".into()));
            assert_eq!(accounts_to_sync(accounts, Some(&only), &problems, now).len(), 1);
        }

    }
}
