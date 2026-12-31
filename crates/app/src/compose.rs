//! The composer: writing and sending a message.
//!
//! The rules for *what* to send live in `peakmail_core::draft` and the rules for
//! how to encode it live in `peakmail_net::compose`, both already tested without
//! a UI. This file is the part that needs a window: fields, focus, and the
//! send, which is the only irreversible thing the app does.
//!
//! **A composer is a window of its own.** Writing a message is not a mode the
//! mailbox enters — it is a second thing you are doing, usually while looking
//! at the first. A panel over the list means you cannot read the message you
//! are answering, cannot start a second reply, and cannot put the draft on
//! another display, and people do all three constantly.
//!
//! So the composer is a root view rather than a modal, holding its own draft,
//! its own autosave and its own send. It talks back to the mailbox through a
//! weak handle, for the two things it cannot do alone: marking the message it
//! answered, and saying what happened.

use std::{
    sync::{Arc, atomic::AtomicU64},
    time::Duration,
};

use crate::ui::prelude::*;
use crate::ui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, Hsla, MouseButton, Render, SharedString,
    Subscription, Task, WeakEntity, Window, WindowHandle, WindowSpec, div, open_window, px, svg,
};
use peakmail_core::{
    Address, MessageId, assist, format_size,
    draft::{self, Attached, Draft, Format, Original, ReplyKind},
    format_date_long,
};
use peakmail_store::{Store, suggest::Suggestion};

use crate::settings::Settings;

use crate::{
    i18n::{tr, trf, trn},
    icons, popup,
    theme::tokens,
    actions::{
        AcceptCompletion, Cancel, CompletionNext, CompletionPrev, DecreaseComposeFont,
        DiscardDraft, IncreaseComposeFont, NextField, PrevField, ResetComposeFont, SendMessage,
    },
    menus::CloseWindow,
    text_area::{AreaChanged, AreaStyle, ImagePasted, TextArea},
    recipients::{RecipientField, RecipientsChanged},
    text_input::{InputChanged, TextInput},
    theme::{Theme, ThemeAccess},
    workspace::Workspace,
};

mod group;
pub(crate) use group::Group;

/// How long typing has to stop before the draft is written out.
///
/// Long enough that a fast typist writes one row rather than a hundred, short
/// enough that a crash costs a sentence at most.
const DRAFT_AUTOSAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(700);

/// Which field the composer opens focused on.
///
/// A reply already knows its recipient, so the caret belongs in the body; a new
/// message does not, so it belongs in the To field. Getting this wrong means
/// every reply starts with a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Recipients,
    /// For a message whose recipients are already decided.
    Subject,
    Body,
}

pub struct Composer {
    to: Entity<RecipientField>,
    cc: Entity<RecipientField>,
    bcc: Entity<RecipientField>,
    subject: Entity<TextInput>,
    body: Entity<TextArea>,
    /// How long this waits for an answer once sent, in days, or `None` for
    /// not at all. Only while follow-up reminders are on.
    remind: Option<u32>,
    /// Whether `remind` was changed by hand from the default.
    remind_chosen: bool,
    /// Whether follow-up reminders were on when this opened, which is
    /// whether it offers one.
    reminders: bool,

    /// Who this is from — fixed at open time from the account, so a draft can
    /// never name a sender the account is not entitled to use.
    from: Address,
    in_reply_to: Option<String>,
    references: Vec<String>,
    /// The message being answered, so the mailbox can mark it answered once
    /// the send succeeds.
    replying_to: Option<MessageId>,
    /// The message being passed on, so the mailbox can mark it forwarded once
    /// the send succeeds.
    forwarding: Option<MessageId>,
    /// Text or HTML, as it will be sent.
    format: Format,
    /// The HTML of what is being answered or passed on; see
    /// [`Draft::quoted_html`].
    quoted_html: Option<String>,
    /// Opened from a draft that was already stored. Untouched then means
    /// "as it was saved", not "never written", and it is kept.
    resumed: bool,
    /// The body as edited in the HTML editor; see [`Draft::html`].
    html: Option<String>,
    /// The sending account's signature, when it is written in HTML; see
    /// [`Draft::signature_html`].
    signature_html: Option<String>,
    /// The files travelling with this message.
    ///
    /// Bytes, read at the moment they were attached — see `draft::Attached`.
    /// Held here rather than on the stored draft so that attaching a file to a
    /// composer that has never been saved works like attaching one to a
    /// composer that has.
    attachments: Vec<Attached>,
    /// The picture among them that the pointer is on.
    pub(crate) peek: crate::peek::Peek,
    /// The last file that could not be read, kept on screen until the next
    /// attempt.
    attach_error: Option<String>,
    /// Whether the files differ from what is stored.
    ///
    /// Tracked so an autosave can say so. Attachments are the largest thing on
    /// a draft and the autosave fires every few seconds while somebody types;
    /// rewriting them because a word changed is a stall in the one place this
    /// app must not have one. See `peakmail_store::DraftFiles`.
    attachments_changed: bool,

    /// Whether Cc is showing. Hidden until asked for, because most messages
    /// do not need it and an empty field is one more thing to look past.
    show_cc: bool,
    show_bcc: bool,
    sending: bool,
    /// The last failure, kept on screen until the next attempt.
    error: Option<String>,

    /// The draft this composer opened with.
    ///
    /// What counts as "nothing worth saving" is not an empty message — a reply
    /// opens with recipients, a quote and a signature already in it. It is a
    /// message nobody has touched, which is exactly this.
    opened: Draft,

    /// The stored row behind this composer, so an autosave replaces the draft
    /// rather than leaving a copy per keystroke.
    draft_id: Option<i64>,
    /// Every address this window could send as, in the sidebar's order.
    ///
    /// Handed over at construction rather than read from the config while
    /// drawing: a composer is a window of its own and the list does not change
    /// under it, and reading a file every frame to fill a menu that is usually
    /// closed is work for nothing.
    identities: Vec<Address>,
    /// Whether the From menu is open.
    picking_from: bool,
    store: Store,
    /// The mailbox. Weak, because a composer must not be the reason the main
    /// window's state stays alive.
    workspace: WeakEntity<Workspace>,
    /// Who it goes to, when it is to a group of clients rather than to the
    /// people in To. See [`Group`].
    group: Option<Group>,

    /// This composer's window, so it can close itself when a send lands and
    /// title itself as the subject is typed.
    window: Option<WindowHandle<Self>>,
    /// Whether the draft has already been dealt with, shared with the
    /// window's close hook.
    ///
    /// Outside the entity on purpose: the hook runs while the window is being
    /// torn down, and by then reaching back into the view it belongs to is
    /// either an error or a use of something half-gone.
    settled: std::rc::Rc<std::cell::Cell<bool>>,
    /// The title currently on the window, so it is only set when it changes
    /// rather than on every frame.
    titled: Option<String>,

    focus_handle: FocusHandle,
    /// Point size of the body.
    ///
    /// Held here rather than read from the workspace each frame, and that is
    /// not a caching decision: the composer draws while the workspace is
    /// mid-update — a settings change notifies it, which repaints every
    /// window — and reading an entity that is already being updated is a
    /// panic, not a stale value.
    text_size: f32,
    /// The recipient suggestions currently on offer, if any.
    completion: Option<Completion>,
    /// The pending suggestion query. Dropped by the next keystroke, which is
    /// what keeps one query in flight per pause rather than one per letter.
    completion_task: Option<Task<()>>,
    /// The pending autosave. Held so a new keystroke can drop it, which is the
    /// whole of the debounce.
    save_task: Option<Task<()>>,
    /// The writing tool that is running, and its request. Dropping the task
    /// is what cancels it.
    assist: Option<(Job, Task<()>)>,
    /// The line for describing an email to have written, while it is open.
    writer: Option<Writer>,
    /// What the last tool had to say instead of a change — that it failed,
    /// or found nothing to change — and whether it was a failure.
    assist_note: Option<(String, bool)>,
    /// The body before and after the last tool changed it.
    ///
    /// Undo is offered only while the body is still exactly what the tool
    /// left: once somebody has typed into it, putting the old text back would
    /// throw their typing away along with the tool's.
    assist_undo: Option<(String, String)>,
    /// The subject before a written email filled it in, for the same undo.
    subject_undo: Option<String>,
    _subscriptions: Vec<Subscription>,
}

/// What the AI is doing for the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// Changing what is there.
    Tool(assist::Tool),
    /// Writing it from a description.
    Write,
}

/// The line for describing an email and having it written.
struct Writer {
    input: Entity<TextInput>,
    /// Directions for this reply in particular, once they have been thought
    /// of. `None` for a new message, and while asking.
    suggestions: Option<Vec<String>>,
    /// Whether those are still being asked for.
    thinking: bool,
    _suggesting: Option<Task<()>>,
}

/// Which recipient field a completion belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recipients {
    To,
    Cc,
    /// Delivered to, and named nowhere: a blind copy is an envelope
    /// recipient with no header of its own. See [`peakmail_net::compose`].
    Bcc,
}

/// The suggestion list under one of the recipient fields.
struct Completion {
    field: Recipients,
    matches: Vec<Suggestion>,
    selected: usize,
}

/// How many suggestions are offered.
///
/// Short on purpose: a list you have to read is slower than typing the
/// address, and the ranking is only trustworthy at the top.
const SUGGESTIONS: usize = 6;

/// How long the field has to be still before it is asked.
///
/// The query reads several thousand messages, so it should happen between
/// words rather than between letters.
const COMPLETION_DEBOUNCE: Duration = Duration::from_millis(120);

impl Composer {
    #[allow(clippy::too_many_arguments)]
    fn new(
        draft: &Draft,
        focus: Focus,
        draft_id: Option<i64>,
        identities: Vec<Address>,
        store: Store,
        workspace: WeakEntity<Workspace>,
        group: Option<Group>,
        text_size: f32,
        reminders: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let to = cx.new(|cx| {
            let mut field = RecipientField::new(tr("Recipients"), cx);
            field.set_addresses(&draft.to, cx);
            field
        });
        let cc = cx.new(|cx| {
            let mut field = RecipientField::new(tr("Cc"), cx);
            field.set_addresses(&draft.cc, cx);
            field
        });
        let bcc = cx.new(|cx| {
            let mut field = RecipientField::new(tr("Bcc \u{2014} nobody else sees these"), cx);
            field.set_addresses(&draft.bcc, cx);
            field
        });
        let subject = cx.new(|cx| {
            let mut input = TextInput::new(tr("Subject"), cx).prose();
            input.set_content(draft.subject.clone(), cx);
            input
        });
        let body = cx.new(|cx| {
            let mut area = TextArea::new(tr("Write your message\u{2026}"), cx);
            area.set_style(body_style(text_size, cx), cx);
            area.set_text(draft.body.clone(), cx);
            // A reply's body opens with two blank lines above the quote; the
            // caret belongs on the first of them, not after the quoted text.
            area.move_to_start(cx);
            area
        });

        // Any edit clears a stale failure — the message on screen should
        // describe the draft as it is now, not as it was when it last failed —
        // and starts the clock on an autosave.
        let mut subscriptions = Vec::new();
        for (field, which) in
            [(&to, Recipients::To), (&cc, Recipients::Cc), (&bcc, Recipients::Bcc)]
        {
            subscriptions.push(cx.subscribe(
                field,
                move |this: &mut Self, field, _: &RecipientsChanged, cx| {
                    this.edited(cx);
                    // The token is what completion answers, and the field owns
                    // it: everything before it is a pill and already decided.
                    let token = field.read(cx).token(cx);
                    this.suggest(which, &token, cx);
                },
            ));
        }
        subscriptions.push(cx.subscribe(&subject, |this: &mut Self, _, _: &InputChanged, cx| {
            this.edited(cx);
        }));
        subscriptions.push(cx.subscribe(&body, |this: &mut Self, _, _: &AreaChanged, cx| {
            this.edited(cx);
        }));
        // Signing in from Settings shows the tools here without the composer
        // being reopened.
        subscriptions.push(cx.observe_global::<crate::assist::Assistant>(|_, cx| cx.notify()));
        // A screenshot on the clipboard is an attachment. The body cannot show
        // a picture and has nowhere to put one, so it hands it up here.
        subscriptions.push(cx.subscribe(
            &body,
            |this: &mut Self, _, pasted: &ImagePasted, cx| {
                this.attach_image(&pasted.0, cx);
            },
        ));

        match focus {
            Focus::Recipients => {
                let handle = to.read(cx).focus_handle(cx);
                window.focus(&handle);
            }
            Focus::Subject => {
                let handle = subject.read(cx).focus_handle.clone();
                window.focus(&handle);
            }
            Focus::Body => {
                let handle = body.read(cx).focus_handle.clone();
                window.focus(&handle);
            }
        }

        // Read once, for the composer and for what it opened with.
        let signature_html = html_signature_of(&draft.from.addr);

        Self {
            to,
            cc,
            bcc,
            subject,
            body,
            remind: reminders.then_some(peakmail_core::follow_up::DEFAULT_WAIT),
            remind_chosen: false,
            reminders,
            from: draft.from.clone(),
            in_reply_to: draft.in_reply_to.clone(),
            references: draft.references.clone(),
            replying_to: draft.replying_to,
            forwarding: draft.forwarding,
            format: draft.format,
            quoted_html: draft.quoted_html.clone(),
            html: draft.html.clone(),
            signature_html: signature_html.clone(),
            attachments: draft.attachments.clone(),
            peek: Default::default(),
            attach_error: None,
            // False even when the composer opens with files — a forward, or a
            // draft read back from the store. The first save writes them
            // regardless, because a draft with no row yet has nothing stored
            // for them to be in step with.
            attachments_changed: false,
            show_cc: !draft.cc.is_empty(),
            show_bcc: !draft.bcc.is_empty(),
            sending: false,
            error: None,
            // As `draft` will read it back, so a draft nobody has touched is
            // still untouched.
            opened: Draft { signature_html, ..draft.clone() },
            draft_id,
            resumed: draft_id.is_some(),
            identities,
            picking_from: false,
            store,
            workspace,
            group,
            window: None,
            settled: std::rc::Rc::new(std::cell::Cell::new(false)),
            titled: None,
            focus_handle: cx.focus_handle(),
            text_size,
            completion: None,
            completion_task: None,
            save_task: None,
            assist: None,
            writer: None,
            assist_note: None,
            assist_undo: None,
            subject_undo: None,
            _subscriptions: subscriptions,
        }
    }

    /// Reads the fields back into a draft.
    fn draft(&self, cx: &App) -> Draft {
        let body = self.body.read(cx).text().to_string();
        // The original's own HTML goes under the reply only while its text is
        // still there as it was put. Once somebody has answered between the
        // lines or cut some of it, what they see is what has to be sent.
        let quoted_html = self
            .quoted_html
            .clone()
            .filter(|_| draft::quote_of(&body) == draft::quote_of(&self.opened.body));
        Draft {
            attachments: self.attachments.clone(),
            from: self.from.clone(),
            to: self.to.read(cx).addresses(cx),
            cc: self.cc.read(cx).addresses(cx),
            bcc: self.bcc.read(cx).addresses(cx),
            subject: self.subject.read(cx).text().to_string(),
            body,
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            replying_to: self.replying_to,
            forwarding: self.forwarding,
            format: self.format,
            quoted_html,
            html: match self.format {
                Format::Html => self.html.clone(),
                Format::Plain => None,
            },
            signature_html: self.signature_html.clone(),
        }
    }

    /// Text or HTML, picked in the bar at the bottom.
    ///
    /// Said in words rather than with an icon, because the difference is not
    /// visible in the editor — both are typed the same way — and the words
    /// are what the recipient's client will be handed.
    /// How long the message waits for an answer once sent, by Send. Clicking
    /// steps through the waits and off. Not for a group send, which is many
    /// messages rather than one waiting on a person.
    fn render_remind(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.reminders || self.group.is_some() {
            return None;
        }
        let label = match self.remind {
            None => tr("No reminder").to_string(),
            Some(7) => tr("Remind in 1 week").to_string(),
            Some(days) => trn(days as usize, "Remind in {n} day", "Remind in {n} days"),
        };
        Some(
            div()
                .id("compose-remind")
                .cursor_pointer()
                .text_size(theme.small_text_size)
                .text_color(theme.text_faint)
                .hover(|s| s.text_color(theme.text))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.remind = next_wait(this.remind);
                    this.remind_chosen = true;
                    cx.notify();
                }))
                .child(format!("\u{21a9} {label}"))
                .into_any_element(),
        )
    }

    fn render_format_toggle(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let option = |format: Format, label: &'static str| {
            let chosen = self.format == format;
            div()
                .id(label)
                .flex()
                .items_center()
                .h(px(22.))
                .px_2()
                .rounded(px(tokens::MENU_ROW_RADIUS))
                .cursor_pointer()
                .text_size(theme.small_text_size)
                .when(chosen, |s| s.bg(theme.selected).text_color(theme.text))
                .when(!chosen, |s| s.text_color(theme.text_faint).hover(|s| s.text_color(theme.text)))
                .on_click(cx.listener(move |this, _, _, cx| this.set_format(format, cx)))
                .child(label)
        };
        div()
            .id("compose-format")
            .flex()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded(px(tokens::CONTROL_RADIUS))
            .border_1()
            .border_color(theme.border)
            .tooltip(tr("HTML: **bold**, *italic*, - lists and links are formatted; a \
                         formatted message you reply to keeps its formatting"))
            .child(option(Format::Plain, tr("Text")))
            .child(option(Format::Html, "HTML"))
            .into_any_element()
    }

    /// Sends it as text or as HTML from here on.
    fn set_format(&mut self, format: Format, cx: &mut Context<Self>) {
        if self.format == format {
            return;
        }
        self.format = format;
        if format == Format::Plain {
            // What was formatted is not carried over: text has nowhere to
            // put it, and HTML made again from the text starts from what is
            // there.
            self.html = None;
        }
        self.edited(cx);
        cx.notify();
    }

    /// Opens the file picker, and attaches whatever comes back.
    fn choose_files(&mut self, cx: &mut Context<Self>) {
        let picked = nsh_core::element::file_dialog()
            .title(tr("Attach files"))
            .button_label(tr("Attach"))
            .open_files();

        cx.spawn(async move |this, cx| {
            // A cancelled dialog and a refused one both mean the same thing
            // here — no files — so neither is an error worth showing.
            let Ok(paths) = picked.await else { return };
            if paths.is_empty() {
                return;
            }
            this.update(cx, |this, cx| this.attach_paths(&paths, cx)).ok();
        })
        .detach();
    }

    /// Reads files from disk and attaches them.
    ///
    /// Read on the spot rather than remembered as paths: a draft outlives the
    /// state of the filesystem around it, and the bytes are what actually get
    /// sent. See `draft::Attached`.
    fn attach_paths(&mut self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        let mut failed = Vec::new();

        for path in paths {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_string_lossy().to_string());

            match std::fs::read(path) {
                Ok(bytes) => self.attachments.push(Attached::new(name, bytes)),
                // Named rather than counted. "1 file could not be read" is a
                // sentence that sends somebody looking through their own
                // selection to work out which.
                Err(e) => failed.push(format!("{name}: {e}")),
            }
        }

        self.attach_error = (!failed.is_empty()).then(|| failed.join(", "));
        self.attachments_changed = true;
        self.edited(cx);
        cx.notify();
    }

    /// Attaches an image from the clipboard.
    ///
    /// Named rather than left nameless: a clipboard image has no file name, and
    /// a part called `attachment` arrives in the recipient's client as a thing
    /// they cannot tell from any other. Numbered within the message so pasting
    /// three screenshots does not produce three files with the same name.
    fn attach_image(&mut self, image: &crate::ui::Image, cx: &mut Context<Self>) {
        
        let extension = match image.format {
            crate::ui::ImageFormat::Png => "png",
            crate::ui::ImageFormat::Jpeg => "jpg",
            crate::ui::ImageFormat::Webp => "webp",
            crate::ui::ImageFormat::Gif => "gif",
            crate::ui::ImageFormat::Svg => "svg",
            crate::ui::ImageFormat::Bmp => "bmp",
            crate::ui::ImageFormat::Tiff => "tiff",
        };

        let pasted = self
            .attachments
            .iter()
            .filter(|a| a.name.starts_with("Pasted "))
            .count();
        let name = format!("Pasted {}.{extension}", pasted + 1);

        self.attachments.push(Attached::new(name, image.bytes.clone()));
        self.attach_error = None;
        self.attachments_changed = true;
        self.edited(cx);
        cx.notify();
    }

    /// An attached file's type, name and contents.
    pub(crate) fn file(&self, index: usize) -> Option<(String, String, Vec<u8>)> {
        let file = self.attachments.get(index)?;
        Some((file.mime.clone(), file.name.clone(), file.bytes.clone()))
    }

    fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        self.peek.close();
        if index < self.attachments.len() {
            self.attachments.remove(index);
            self.attachments_changed = true;
            self.edited(cx);
            cx.notify();
        }
    }

    /// Whether nothing has been typed since this composer opened.
    fn untouched(&self, cx: &App) -> bool {
        self.draft(cx) == self.opened
    }

    /// What this window is called: what you are writing, not what it is.
    fn title(&self, cx: &App) -> String {
        if let Some(group) = &self.group
            && self.subject.read(cx).text().trim().is_empty()
        {
            return trf("Message to {name}", &[("name", &group.name)]);
        }
        match self.subject.read(cx).text().trim() {
            "" if self.replying_to.is_some() => tr("Reply").into(),
            "" => tr("New Message").into(),
            subject => subject.to_string(),
        }
    }

    /// Adopts the window this composer was opened in.
    pub fn attach(&mut self, window: WindowHandle<Self>) {
        self.window = Some(window);
    }

    /// The flag the window's close hook checks before doing anything.
    pub fn settled(&self) -> std::rc::Rc<std::cell::Cell<bool>> {
        self.settled.clone()
    }

    /// Closes this composer's window, from wherever.
    ///
    /// Deferred: this is called from inside the composer's own update, and a
    /// window cannot be removed while the entity it is rendering is borrowed.
    fn close_window(&self, cx: &mut Context<Self>) {
        let Some(window) = self.window.clone() else { return };
        cx.defer(move |cx| {
            window.update(cx, |_, window, _| window.remove_window()).ok();
        });
    }

    /// Something changed: clear the stale error and start the autosave clock.
    fn edited(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        // A message to a group is never a draft; a change only means the
        // send it was about to make is not the one being asked for any more.
        if let Some(group) = self.group.as_mut() {
            group.confirm = false;
            group.closing = false;
            cx.notify();
            return;
        }
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_AUTOSAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_now(cx)).ok();
        }));
        cx.notify();
    }

    /// Writes the draft out now.
    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save_task = None;
        if self.group.is_some() {
            return;
        }

        // A composer nobody has typed into is not a draft, even though a reply
        // opens with recipients, a quote and a signature already in it. Saving
        // one would mean opening the next session with "unsent draft" over a
        // message the user never wrote.
        //
        // One that came out of the store is another matter: it was written
        // before, and closing it unchanged must not throw it away.
        if !self.resumed && self.untouched(cx) {
            self.forget(cx);
            return;
        }
        self.write_down(cx);
    }

    /// Stores the message as it stands, written in or not.
    fn write_down(&mut self, cx: &mut Context<Self>) {
        self.save_task = None;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or_default();

        // The first save writes everything; later ones write the files only
        // when they moved.
        let files = match self.attachments_changed || self.draft_id.is_none() {
            true => peakmail_store::DraftFiles::Replace,
            false => peakmail_store::DraftFiles::Unchanged,
        };

        match self.store.save_draft(self.draft_id, &self.draft(cx), now, files) {
            Ok(id) => {
                self.draft_id = Some(id);
                self.attachments_changed = false;
                self.drafts_changed(cx);
            }
            Err(e) => log::error!("failed to save the draft: {e}"),
        }
    }

    /// Has the mailbox list its drafts again. Afterwards rather than now: it
    /// may be the mailbox that asked for this to be saved.
    fn drafts_changed(&self, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.refresh_drafts(cx));
        });
    }

    /// Drops the stored copy: the draft was sent, discarded, or emptied.
    fn forget(&mut self, cx: &mut Context<Self>) {
        self.save_task = None;
        let Some(id) = self.draft_id.take() else { return };
        if let Err(e) = self.store.delete_draft(id) {
            log::error!("failed to delete draft {id}: {e}");
        }
        self.drafts_changed(cx);
    }

    /// Saves and closes.
    ///
    /// What escape and ⌘W do, and what the close button does: closing a
    /// composer has never meant throwing the message away.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hand_back(cx);
        window.remove_window();
    }

    /// Saves, and hands an unfinished draft back to the mailbox.
    ///
    /// It is in the mailbox's Drafts either way. This makes it the one that
    /// "resume draft" goes on with, and says so.
    pub fn hand_back(&mut self, cx: &mut Context<Self>) {
        if self.settled.replace(true) || self.group.is_some() {
            return;
        }
        self.save_now(cx);

        let Some(id) = self.draft_id else { return };
        let draft = self.draft(cx);
        let subject = draft.subject.trim().to_string();

        self.workspace
            .update(cx, |workspace, cx| {
                // To the account's Drafts folder too, to go on elsewhere.
                workspace.schedule_push(cx);
                workspace.restored_draft = Some(id);
                let key = crate::keys::native("cmd-shift-d");
                workspace.status = match subject.as_str() {
                    "" => trf("Draft saved \u{2014} {key} to keep writing", &[("key", &key)]),
                    subject => trf(
                        "Draft saved: \u{201c}{subject}\u{201d} \u{2014} {key} to keep writing",
                        &[("subject", &subject), ("key", &key)],
                    ),
                };
                cx.notify();
            })
            .ok();
    }

    /// Throws the draft away for good.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settled.set(true);
        if self.group.is_none() {
            self.forget(cx);
            // Its copy on the server, if it had got that far.
            self.workspace.update(cx, |workspace, cx| workspace.schedule_push(cx)).ok();
            self.tell_mailbox(tr("Draft discarded").into(), cx);
        }
        window.remove_window();
    }

    /// Sends, and leaves.
    ///
    /// The order here is the feature: the draft goes to the mailbox window
    /// first, then this window closes. Nothing waits for the server —
    /// pressing send *is* the send, and what the server says about it arrives
    /// in the mailbox's status line whenever it arrives.
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        if self.group.is_some() {
            self.send_group(window, cx);
            return;
        }

        // Every recipient is committed first. Someone who typed one address
        // and pressed send never typed the comma that would have made it a
        // pill, and the field should look the way the message is about to be
        // sent rather than the way it was being written.
        for field in [&self.to, &self.cc, &self.bcc] {
            field.update(cx, |field, cx| field.commit(cx));
        }

        if let Some(bad) = self.bad_recipient(cx) {
            self.error = Some(trf("Cannot send: {address} is not an address", &[("address", &bad)]));
            cx.notify();
            return;
        }

        let draft = self.draft(cx);
        if let Some(problem) = draft.problem() {
            self.error = Some(trf("Cannot send: {problem}", &[("problem", &tr(problem))]));
            cx.notify();
            return;
        }

        // Written down before it leaves. If the machine loses power between
        // this line and the server's acceptance, the message is still a draft
        // rather than nothing at all. Even one nobody typed in — a quick reply
        // sent as it came — because a send that fails has to leave something
        // to send again.
        self.write_down(cx);

        // Settled, so the window's close hook does not save it a second time
        // or hand it back to the mailbox as an abandoned draft.
        self.settled.set(true);
        self.sending = true;
        self.error = None;

        let draft_id = self.draft_id;
        self.save_task = None;
        let wait = self.remind.map(|days| crate::follow_up::Wait { days, asked: self.remind_chosen });
        self.workspace
            .update(cx, |workspace, cx| workspace.send_draft(draft, draft_id, wait, cx))
            .ok();

        self.close_window(cx);
    }

    /// Says something in the mailbox's status line.
    ///
    /// The composer has no status bar of its own, and the outcome of a send is
    /// news the mailbox window wants anyway.
    fn tell_mailbox(&self, message: String, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.status = message;
                cx.notify();
            })
            .ok();
    }

    /// The first recipient that is not an address, if there is one.
    ///
    /// The pill is already red, which is where this is meant to be caught. It
    /// is checked again here because `Draft::problem` cannot see it: by then
    /// the recipients are a list of parsed addresses, and `ana@` parses. The
    /// alternative is a message accepted by the composer and refused by a
    /// server, hours later, to somebody who has stopped thinking about it.
    fn bad_recipient(&self, cx: &App) -> Option<SharedString> {
        [&self.to, &self.cc, &self.bcc].into_iter().find_map(|field| {
            field.read(cx).pills().iter().find(|pill| !pill.is_valid()).map(|pill| pill.label())
        })
    }

    fn send_action(&mut self, _: &SendMessage, window: &mut Window, cx: &mut Context<Self>) {
        self.send(window, cx);
    }

    fn discard_action(&mut self, _: &DiscardDraft, window: &mut Window, cx: &mut Context<Self>) {
        self.discard(window, cx);
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        // Escape unwinds one layer at a time. Dismissing a suggestion list
        // should not also throw away the message it was helping to address.
        if self.picking_from {
            self.picking_from = false;
            cx.notify();
            return;
        }
        if self.completion.take().is_some() {
            self.completion_task = None;
            cx.notify();
            return;
        }
        if self.writer.is_some() {
            self.toggle_writer(window, cx);
            return;
        }
        if self.keep_group_open(cx) {
            return;
        }
        self.close(window, cx);
    }

    fn close_action(&mut self, _: &CloseWindow, window: &mut Window, cx: &mut Context<Self>) {
        if self.keep_group_open(cx) {
            return;
        }
        self.close(window, cx);
    }

    fn next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        // Tab completes when there is something to complete, which is what
        // every mail client has trained people to expect. Only then: tab is
        // the way out of the field the rest of the time.
        if self.accept_completion(cx) {
            return;
        }
        self.step_field(1, window, cx);
    }

    fn prev_field(&mut self, _: &PrevField, window: &mut Window, cx: &mut Context<Self>) {
        self.step_field(-1, window, cx);
    }

    /// Moves the keyboard to the next or the previous field, skipping the
    /// ones that are not showing.
    fn step_field(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let grouped = self.group.is_some();
        let mut order = Vec::with_capacity(5);
        if !grouped {
            order.push(self.to.read(cx).focus_handle(cx));
            if self.show_cc {
                order.push(self.cc.read(cx).focus_handle(cx));
            }
            if self.show_bcc {
                order.push(self.bcc.read(cx).focus_handle(cx));
            }
        }
        order.push(self.subject.read(cx).focus_handle.clone());
        order.push(self.body.read(cx).focus_handle.clone());

        let count = order.len() as isize;
        let next = match order.iter().position(|handle| handle.is_focused(window)) {
            Some(at) => (at as isize + by).rem_euclid(count),
            None => 0,
        };
        window.focus(&order[next as usize]);
    }

    /// The field that is being completed, and its input.
    fn input_for(&self, field: Recipients) -> &Entity<RecipientField> {
        match field {
            Recipients::To => &self.to,
            Recipients::Cc => &self.cc,
            Recipients::Bcc => &self.bcc,
        }
    }

    /// Asks the store who this might be, once the typing pauses.
    ///
    /// The prefix is the field's token and nothing else. Everything before it
    /// is a pill, which is to say an address already decided — the old field
    /// had to find the last comma to work out the same thing.
    fn suggest(&mut self, field: Recipients, token: &str, cx: &mut Context<Self>) {
        let prefix = token.trim().to_string();

        // A complete address is not a question. Once there is an `@` with
        // something after it, the person has said who they mean.
        if prefix.len() < 2 || looks_complete(&prefix) {
            self.completion = None;
            self.completion_task = None;
            cx.notify();
            return;
        }

        let store = self.store.clone();
        self.completion_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COMPLETION_DEBOUNCE).await;

            let wanted = prefix.clone();
            let found = cx
                .background_executor()
                .spawn(async move { store.address_suggestions(&wanted, SUGGESTIONS) })
                .await;

            let Ok(matches) = found else { return };

            this.update(cx, |this, cx| {
                // The field may have moved on while this was in flight. What
                // is on screen has to answer what is in the field now.
                if this.input_for(field).read(cx).token(cx) != prefix {
                    return;
                }

                this.completion =
                    (!matches.is_empty()).then(|| Completion { field, matches, selected: 0 });
                cx.notify();
            })
            .ok();
        }));
    }

    fn completion_next(&mut self, _: &CompletionNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_completion(1, cx);
    }

    fn completion_prev(&mut self, _: &CompletionPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.move_completion(-1, cx);
    }

    fn move_completion(&mut self, delta: isize, cx: &mut Context<Self>) {
        // With no list open the arrows are not this action's: let them reach
        // the text, which in the HTML editor is behind this window's keys.
        let Some(completion) = self.completion.as_mut() else { return cx.propagate() };
        let count = completion.matches.len() as isize;
        if count > 0 {
            completion.selected = (completion.selected as isize + delta).rem_euclid(count) as usize;
        }
        cx.notify();
    }

    fn accept_action(&mut self, _: &AcceptCompletion, window: &mut Window, cx: &mut Context<Self>) {
        // Enter in the line describing an email is asking for it to be written.
        if let Some(writer) = &self.writer
            && writer.input.read(cx).focus_handle.is_focused(window)
        {
            let prompt = writer.input.read(cx).text().to_string();
            self.write_from_prompt(prompt, window, cx);
            return;
        }
        if !self.accept_completion(cx) {
            cx.propagate();
        }
    }

    fn bigger(&mut self, _: &IncreaseComposeFont, _: &mut Window, cx: &mut Context<Self>) {
        self.step_text(Some(1.), cx);
    }

    fn smaller(&mut self, _: &DecreaseComposeFont, _: &mut Window, cx: &mut Context<Self>) {
        self.step_text(Some(-1.), cx);
    }

    fn reset_text(&mut self, _: &ResetComposeFont, _: &mut Window, cx: &mut Context<Self>) {
        self.step_text(None, cx);
    }

    /// Changes this composer's text size, or puts it back to the default.
    ///
    /// It is a preference rather than a per-window zoom: the new size is saved
    /// through the workspace, so the next message you write opens at the size
    /// you chose. Composers already open keep theirs, which is the right
    /// answer for a window you have been reading at one size.
    fn step_text(&mut self, delta: Option<f32>, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                self.text_size = match delta {
                    Some(delta) => workspace.settings.step_compose_text(delta),
                    None => {
                        workspace.settings.compose_text_size = Settings::COMPOSE_TEXT;
                        Settings::COMPOSE_TEXT
                    }
                };
                workspace.save_settings(cx);
            })
            .ok();

        let style = body_style(self.text_size, cx);
        self.body.update(cx, |body, cx| body.set_style(style, cx));
        cx.notify();
    }

    /// Puts the highlighted address into the field. Returns whether there was
    /// one to put.
    fn accept_completion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(completion) = self.completion.take() else { return false };
        let Some(chosen) = completion.matches.get(completion.selected) else { return false };

        let field = self.input_for(completion.field).clone();
        let address = chosen.address.clone();
        // Accepted as a pill rather than as text. The old field wrote the
        // address back into the string and added a comma to say another might
        // follow; the pill says that by existing.
        field.update(cx, |field, cx| field.accept(&address, cx));

        // Accepting emits, which asks for suggestions again — for the empty
        // token that is now there, which answers nothing. Clearing here rather
        // than relying on that keeps the list from flickering.
        self.completion = None;
        self.completion_task = None;
        cx.notify();
        true
    }
}

/// How a composer's body is shaped.
///
/// Monospace, because this *is* plain text: what is typed here is what
/// arrives, and a proportional face hides the alignment, the quote markers and
/// the wrapping that the recipient will actually see.
// ---- writing tools ----

impl Composer {
    /// Runs a writing tool on the selection, or on everything written so far
    /// when nothing is selected.
    fn run_tool(&mut self, tool: assist::Tool, cx: &mut Context<Self>) {
        if !cx.global::<crate::assist::Assistant>().is_ready() {
            self.open_writing_settings(cx);
            return;
        }
        let body = self.body.read(cx).text().to_string();
        let selection = self.body.read(cx).selection();
        let selected = !body[selection.clone()].trim().is_empty();

        // The selection, or with none, the part above the quote and the
        // signature: never the message being answered.
        let range = match selected {
            true => selection,
            false => assist::written_part(&body),
        };
        if range.is_empty() {
            self.assist_note =
                Some((tr("Write something first, or select the text to change.").into(), false));
            cx.notify();
            return;
        }

        let request = assist::Request { tool, passage: body[range.clone()].to_string() };
        self.assist_note = None;

        let task = cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { crate::assist::run(&request).await })
                .await;

            this.update(cx, |this, cx| {
                let current = this.body.read(cx).text().to_string();
                match reply {
                    // Only onto the text it was asked about. Anything typed
                    // while the request was out would be overwritten by a
                    // splice at offsets that no longer mean the same thing.
                    Ok(_) if current != body => {
                        log::info!("writing tool {tool:?}: draft changed while it ran; not applied");
                        this.assist_note = Some((
                            tr("The message changed while it was being worked on, so nothing was \
                                replaced. Try again.")
                                .into(),
                            true,
                        ));
                    }
                    Ok(crate::assist::Outcome::Unchanged) => {
                        log::info!("writing tool {tool:?}: no change suggested");
                        this.assist_note = Some((
                            match tool {
                                assist::Tool::Proofread => tr("No mistakes found.").into(),
                                _ => trf(
                                    "{provider} didn\u{2019}t suggest any changes to this.",
                                    &[("provider", &peakmail_net::ai::provider().name())],
                                ),
                            },
                            false,
                        ));
                    }
                    Ok(crate::assist::Outcome::Changed(reply)) => {
                        log::info!("writing tool {tool:?}: applied ({} bytes)", reply.len());
                        let (changed, placed) = assist::splice(&body, range, &reply);
                        this.body.update(cx, |area, cx| {
                            area.set_text(changed.clone(), cx);
                            // Selected, so what changed is visible and the
                            // next tool runs on the same passage.
                            area.select(placed, cx);
                        });
                        this.assist_undo = Some((body, changed));
                    }
                    Err(e) => {
                        log::warn!("writing tool {tool:?} failed: {e:#}");
                        this.assist_note = Some((format!("{e:#}"), true));
                    }
                }
                // Last, not first: this is the task being dropped, from
                // inside itself.
                this.assist = None;
                cx.notify();
            })
            .ok();
        });
        self.assist = Some((Job::Tool(tool), task));
        cx.notify();
    }

    /// Opens the line for describing an email, or closes it.
    ///
    /// For a reply it also asks for directions specific to the message being
    /// answered, which arrive a moment later and replace the general ones.
    fn toggle_writer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.writer.take().is_some() {
            window.focus(&self.body.read(cx).focus_handle.clone());
            cx.notify();
            return;
        }
        if !cx.global::<crate::assist::Assistant>().is_ready() {
            self.open_writing_settings(cx);
            return;
        }

        let placeholder = match self.replying_to {
            Some(_) => tr("What should the reply say?"),
            None => tr("Describe the email \u{2014} \"a welcome email for Sam\""),
        };
        let input = cx.new(|cx| TextInput::new(placeholder, cx));
        window.focus(&input.read(cx).focus_handle.clone());

        let suggesting = self.replying_to.map(|message| {
            let store = self.store.clone();
            cx.spawn(async move |this, cx| {
                let found = cx
                    .background_executor()
                    .spawn(async move {
                        let answering = answering(&store, message).ok_or_else(|| anyhow::anyhow!("gone"))?;
                        crate::assist::suggest(&answering).await
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if let Some(writer) = this.writer.as_mut() {
                        writer.thinking = false;
                        match found {
                            Ok(found) if !found.is_empty() => writer.suggestions = Some(found),
                            // The general directions are already showing, and
                            // they are a fine answer to not getting better ones.
                            Ok(_) => {}
                            Err(e) => log::info!("no reply suggestions: {e:#}"),
                        }
                        cx.notify();
                    }
                })
                .ok();
            })
        });

        let thinking = suggesting.is_some();
        self.writer = Some(Writer { input, suggestions: None, thinking, _suggesting: suggesting });
        self.assist_note = None;
        cx.notify();
    }

    /// Writes the email the prompt describes, in place of whatever has been
    /// written so far — above the quote and the signature, never in them.
    fn write_from_prompt(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        if !cx.global::<crate::assist::Assistant>().is_ready() {
            self.open_writing_settings(cx);
            return;
        }

        let body = self.body.read(cx).text().to_string();
        let subject = self.subject.read(cx).text().to_string();
        let to = self
            .to
            .read(cx)
            .addresses(cx)
            .iter()
            .map(|a| match a.name.trim() {
                "" => a.addr.clone(),
                name => format!("{name} <{}>", a.addr),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let author = self.from.name.split_whitespace().next().unwrap_or_default().to_string();
        let mut request = assist::Write {
            prompt,
            author,
            to,
            subject: subject.clone(),
            draft: body[assist::written_part(&body)].to_string(),
            answering: None,
        };
        let replying_to = self.replying_to;
        let store = self.store.clone();
        self.assist_note = None;
        window.focus(&self.body.read(cx).focus_handle.clone());

        let task = cx.spawn(async move |this, cx| {
            let written = cx
                .background_executor()
                .spawn(async move {
                    request.answering = replying_to.and_then(|message| answering(&store, message));
                    crate::assist::write(&request).await
                })
                .await;

            this.update(cx, |this, cx| {
                let current = this.body.read(cx).text().to_string();
                match written {
                    Ok(_) if current != body => {
                        this.assist_note = Some((
                            tr("The message changed while it was being written, so nothing was \
                                replaced. Try again.")
                                .into(),
                            true,
                        ));
                    }
                    Ok((new_subject, text)) => {
                        log::info!("wrote an email from a prompt ({} bytes)", text.len());
                        let (changed, placed) = assist::place_written(&body, &text);
                        this.body.update(cx, |area, cx| {
                            area.set_text(changed.clone(), cx);
                            area.select(placed, cx);
                        });
                        this.assist_undo = Some((body, changed));
                        this.subject_undo = None;
                        // Only into an empty field: a subject somebody typed
                        // while this was out is theirs.
                        if let Some(new_subject) = new_subject
                            && this.subject.read(cx).text().trim().is_empty()
                        {
                            this.subject.update(cx, |input, cx| input.set_content(new_subject, cx));
                            this.subject_undo = Some(subject);
                        }
                        this.writer = None;
                    }
                    Err(e) => {
                        log::warn!("writing from a prompt failed: {e:#}");
                        this.assist_note = Some((format!("{e:#}"), true));
                    }
                }
                this.assist = None;
                cx.notify();
            })
            .ok();
        });
        self.assist = Some((Job::Write, task));
        cx.notify();
    }

    fn cancel_tool(&mut self, cx: &mut Context<Self>) {
        self.assist = None;
        cx.notify();
    }

    fn undo_tool(&mut self, cx: &mut Context<Self>) {
        let Some((before, after)) = self.assist_undo.take() else { return };
        if self.body.read(cx).text() != after {
            return;
        }
        self.body.update(cx, |area, cx| area.set_text(before, cx));
        if let Some(subject) = self.subject_undo.take() {
            self.subject.update(cx, |input, cx| input.set_content(subject, cx));
        }
        cx.notify();
    }

    fn open_writing_settings(&mut self, cx: &mut Context<Self>) {
        crate::assist::open_settings(&self.workspace, cx);
    }

    /// The row of tools between the subject and the body.
    fn render_tools(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Nothing until the keychain has answered: a notice flashing up for a
        // moment on every composer that can in fact use the tools is noise.
        let assistant = cx.global::<crate::assist::Assistant>();
        if assistant.is_checking() {
            return None;
        }
        let ready = assistant.is_ready();
        let connect = trf("{action} to use the writing tools", &[("action", &assistant.what_to_connect())]);

        let link = |id: &'static str, label: SharedString| {
            div()
                .id(id)
                .cursor_pointer()
                .text_size(theme.small_text_size)
                .text_color(theme.text_muted)
                .hover(|s| s.text_color(theme.text))
                .child(label)
        };

        let mut row = div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_1p5()
            .border_b_1()
            .border_color(theme.border_subtle)
            .child(div().text_color(theme.accent).text_size(theme.small_text_size).child("\u{2726}"));

        if !ready {
            return Some(
                row.child(
                    link("assist-unavailable", connect.into())
                        .on_click(cx.listener(|this, _, _, cx| this.open_writing_settings(cx))),
                )
                .into_any_element(),
            );
        }

        let selected = !self.body.read(cx).selection().is_empty();
        let body = self.body.read(cx).text().to_string();
        let can_undo = self.assist_undo.as_ref().is_some_and(|(_, after)| *after == body);

        if let Some((job, _)) = &self.assist {
            let working = match job {
                Job::Tool(tool) => trf(
                    "{working} {what}\u{2026}",
                    &[
                        ("working", &tr(tool.working())),
                        ("what", &if selected { tr("the selection") } else { tr("your message") }),
                    ],
                ),
                Job::Write => tr("Writing your email\u{2026}").to_string(),
            };
            return Some(
                row.child(
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_muted)
                        .child(SharedString::from(working)),
                )
                .child(
                    link("assist-cancel", tr("Cancel").into())
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_tool(cx))),
                )
                .into_any_element(),
            );
        }

        // First, and in the accent: writing the whole thing is the tool for an
        // empty composer, which is where every message starts.
        let writing = self.writer.is_some();
        row = row.child(
            div()
                .id("assist-write")
                .cursor_pointer()
                .text_size(theme.small_text_size)
                .text_color(if writing { theme.text } else { theme.accent })
                .hover(|s| s.text_color(theme.text))
                .on_click(cx.listener(|this, _, window, cx| this.toggle_writer(window, cx)))
                .child(tr("Write\u{2026}")),
        );

        for tool in assist::Tool::ALL {
            row = row.child(
                div()
                    .id(("assist-tool", tool as usize))
                    .cursor_pointer()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_muted)
                    .hover(|s| s.text_color(theme.text))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // Back to the body, so typing carries on where the
                        // tool leaves its result rather than in no field.
                        window.focus(&this.body.read(cx).focus_handle.clone());
                        this.run_tool(tool, cx)
                    }))
                    .child(tr(tool.label())),
            );
        }

        // Styled as a tool but run as a write: it replaces what is written
        // with a whole email rather than editing it.
        let (onboard_label, onboard_prompt) = assist::ONBOARD_PROMPT;
        row = row.child(
            div()
                .id("assist-onboard")
                .cursor_pointer()
                .text_size(theme.small_text_size)
                .text_color(theme.text_muted)
                .hover(|s| s.text_color(theme.text))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.write_from_prompt(onboard_prompt.to_string(), window, cx)
                }))
                .child(tr(onboard_label)),
        );

        row = row.child(div().flex_1()).child(match can_undo {
            true => link("assist-undo", tr("Undo").into())
                .on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.body.read(cx).focus_handle.clone());
                    this.undo_tool(cx)
                }))
                .into_any_element(),
            false => div()
                .flex_shrink_0()
                .text_size(theme.small_text_size)
                .text_color(theme.text_faint)
                .child(if selected { tr("on the selection") } else { tr("on your message") })
                .into_any_element(),
        });

        // On a line of its own, where it wraps: squeezed in beside the tools
        // it could be truncated to nothing in a narrow window, and a tool
        // that failed would look like one that did nothing.
        let note = self.assist_note.as_ref().map(|(text, failed)| {
            div()
                .px_4()
                .py_1p5()
                .border_b_1()
                .border_color(theme.border_subtle)
                .text_size(theme.small_text_size)
                .text_color(if *failed { theme.red } else { theme.text_muted })
                .child(SharedString::from(text.clone()))
        });

        Some(
            div()
                .flex()
                .flex_col()
                .child(row)
                .children(self.render_writer(theme, cx))
                .children(note)
                .into_any_element(),
        )
    }

    /// The line for describing an email: the prompt, and requests that can
    /// be clicked instead of typed.
    ///
    /// For a reply the requests are directions for this message in particular
    /// once they have been thought of, and general ones until then.
    fn render_writer(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let writer = self.writer.as_ref()?;
        let input = writer.input.clone();

        let prompts: Vec<(String, String)> = match (&writer.suggestions, self.replying_to) {
            (Some(found), _) => found.iter().map(|s| (s.clone(), s.clone())).collect(),
            (None, Some(_)) => {
                assist::REPLY_PROMPTS.iter().map(|(l, p)| (tr(l).to_string(), p.to_string())).collect()
            }
            (None, None) => assist::NEW_PROMPTS.iter().map(|(l, p)| (tr(l).to_string(), p.to_string())).collect(),
        };
        let thinking = writer.thinking;

        let write_button = div()
            .id("writer-go")
            .flex_shrink_0()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .text_size(theme.small_text_size)
            .bg(theme.primary)
            .text_color(theme.on_primary)
            .hover(|s| s.bg(theme.primary_hover))
            .on_click(cx.listener({
                let input = input.clone();
                move |this, _, window, cx| {
                    let prompt = input.read(cx).text().to_string();
                    this.write_from_prompt(prompt, window, cx)
                }
            }))
            .child(tr("Write"));

        let chips = prompts.into_iter().enumerate().map(|(ix, (label, prompt))| {
            div()
                .id(("writer-prompt", ix))
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .text_size(theme.small_text_size)
                .text_color(theme.text_muted)
                .hover(|s| s.bg(theme.hover).text_color(theme.text)).pressed(|s| s.bg(theme.selected))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.write_from_prompt(prompt.clone(), window, cx)
                }))
                .child(SharedString::from(label))
        });

        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(theme.border_subtle)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .text_size(theme.small_text_size)
                                .child(input),
                        )
                        .child(write_button),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .children(chips)
                        .children(thinking.then(|| {
                            div()
                                .text_size(theme.small_text_size)
                                .text_color(theme.text_faint)
                                .child(tr("Thinking of replies\u{2026}"))
                        })),
                )
                .into_any_element(),
        )
    }
}

/// The message being answered, as the writing tools show it to a model.
///
/// From the store rather than from the quote in the body, which may have been
/// cut down or deleted — and which is the one part of a reply the author is
/// free to have edited into something the sender never said.
fn answering(store: &Store, message: MessageId) -> Option<assist::Answering> {
    let envelope = store.envelope(message).ok().flatten()?;
    let body = store.body(message).ok().flatten()?;
    let text = body_text(&body);
    let from = match envelope.from.name.trim() {
        "" => envelope.from.addr.clone(),
        name => format!("{name} <{}>", envelope.from.addr),
    };
    Some(assist::Answering { from, subject: envelope.subject, text })
}

/// The body is written on the theme's own page, so a dark window has a dark
/// one. What is sent carries no colour of its own: the recipient's client
/// draws it in theirs.
fn body_style(text_size: f32, cx: &App) -> AreaStyle {
    let (caret, selection) = page_marks(cx.theme());
    AreaStyle {
        // The window's own, as the message is read in.
        font_family: None,
        font_size: Some(px(text_size)),
        line_height: None,
        caret: Some(caret),
        selection: Some(selection),
        ink: Some(cx.theme().text),
    }
}

/// The caret, and the fill behind selected text, as drawn on the page.
fn page_marks(theme: &Theme) -> (Hsla, Hsla) {
    (theme.text, theme.text_selection)
}

/// The address currently being typed: whatever follows the last comma.
/// Whether a token is already a whole address, so there is nothing to offer.
fn looks_complete(token: &str) -> bool {
    match token.rsplit_once('@') {
        Some((local, domain)) => !local.trim().is_empty() && domain.contains('.'),
        None => false,
    }
}

impl Composer {
    /// The From field: who this is being sent as, and the menu to change it.
    ///
    /// A row like the others rather than a line of grey text off to the right,
    /// because it is a field: it has a value, the value matters, and with more
    /// than one account it is a value you sometimes have to change before you
    /// hit send rather than after.
    fn render_from(&self, theme: &crate::theme::Theme, cx: &mut Context<Self>) -> AnyElement {
        let choices = self.identities.len();
        let label = identity_label(&self.from);

        // One account is not a choice. Shown as plain text, so nothing offers
        // a menu that would open with a single item in it.
        if choices < 2 {
            return div()
                .text_color(theme.text_muted)
                .child(SharedString::from(label))
                .into_any_element();
        }

        div()
            .relative()
            .child(
                div()
                    .id("compose-from")
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .w_full()
                    .cursor_pointer()
                    .text_color(theme.text)
                    .hover(|s| s.text_color(theme.accent))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.picking_from = !this.picking_from;
                        cx.notify();
                    }))
                    .child(div().min_w_0().truncate().child(SharedString::from(label)))
                    // Down-pointing triangle: the one mark that says "there
                    // are others" without needing a label to say it.
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme.small_text_size)
                            .text_color(theme.text_faint)
                            .child("\u{25BE}"),
                    ),
            )
            .children(self.picking_from.then(|| self.render_identities(theme, cx)))
            .into_any_element()
    }

    /// The open From menu.
    ///
    /// Hangs below the row like the address suggestions do, and for the same
    /// reason: a menu that pushed the form down would move the fields out from
    /// under the pointer on its way open.
    fn render_identities(
        &self,
        theme: &crate::theme::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.from.addr.clone();

        popup::menu("identities", theme)
            .absolute()
            .top(px(26.))
            .left_0()
            .w(px(360.))
            .max_w_full()
            .children(self.identities.iter().enumerate().map(|(index, identity)| {
                let chosen = identity.addr.eq_ignore_ascii_case(&current);
                let picked = identity.clone();

                popup::menu_choice(("identity", index), false, theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choose_identity(picked.clone(), cx);
                    }))
                    .child(popup::tick(chosen, theme))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.text)
                            .child(SharedString::from(identity_label(identity))),
                    )
            }))
            .z_index(10)
            .into_any_element()
    }

    fn signature_for(&self, from: &Address) -> String {
        signature_of(&from.addr)
    }

    /// Sends as somebody else from here on.
    ///
    /// The signature goes with the identity, but only when it is still the one
    /// this composer put there: a signature that has been typed over is the
    /// writer's text, and swapping accounts is not permission to rewrite it.
    fn choose_identity(&mut self, identity: Address, cx: &mut Context<Self>) {
        self.picking_from = false;
        if identity.addr.eq_ignore_ascii_case(&self.from.addr) {
            cx.notify();
            return;
        }

        let was = self.signature_for(&self.from);
        let now = self.signature_for(&identity);
        self.from = identity;
        self.signature_html = Some(now.clone()).filter(|s| draft::signature_is_html(s));

        if was != now {
            let body = self.body.read(cx).text().to_string();
            if let Some(swapped) = draft::resign(&body, &was, &now) {
                self.body.update(cx, |area, cx| area.set_text(swapped, cx));
            }
            // The same swap in the HTML, where the signature is still the one
            // that was put there.
            if let Some(html) = &self.html
                && let Some(swapped) = draft::resign_html(html, &was, &now)
            {
                self.html = Some(swapped);
            }
        }

        self.edited(cx);
        cx.notify();
    }

    /// The suggestion list, hanging under its field.
    ///
    /// Absolutely positioned, so the form underneath stays exactly where it
    /// was — a list that reflows the fields as you type moves the thing you
    /// are aiming at.
    /// The files travelling with this message, and what they weigh.
    ///
    /// Drawn only when there are some: an empty strip reserved for files
    /// nobody attached is a band of nothing above every message forever.
    fn render_attachments(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.attachments.is_empty() && self.attach_error.is_none() {
            return None;
        }

        let encoded: usize = self.attachments.iter().map(Attached::encoded_size).sum();
        // The encoded size, not the size on disk. It is what the server
        // weighs, and it is about a third larger — quoting the smaller number
        // would be telling somebody their 24MB message is fine when it is
        // 32MB on the wire.
        let large = encoded > draft::LARGE_MESSAGE;

        let chips: Vec<AnyElement> = self
            .attachments
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let label = format!("{}  {}", file.name, format_size(file.bytes.len() as u32));
                div()
                    .id(("attached", index))
                    .when(crate::peek::may_be_picture(&file.mime, &file.name), |s| {
                        s.on_hover_at(cx.listener(move |this, at: &Option<_>, _, cx| {
                            this.peek_file(index, *at, cx)
                        }))
                    })
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme.elevated)
                    .border_1()
                    .border_color(theme.border)
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_muted)
                    .child(div().max_w(px(260.)).truncate().child(SharedString::from(label)))
                    .child(
                        div()
                            .id(("remove-attachment", index))
                            .cursor_pointer()
                            .px_1()
                            .text_color(theme.text_faint)
                            .hover(|s| s.text_color(theme.red))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_attachment(index, cx)
                            }))
                            .child("\u{00D7}"),
                    )
                    .into_any_element()
            })
            .collect();

        Some(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(theme.border)
                .child(div().flex().flex_wrap().gap_1p5().children(chips))
                .children((!self.attachments.is_empty()).then(|| {
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(match large {
                            true => theme.yellow,
                            false => theme.text_faint,
                        })
                        .child(SharedString::from(match large {
                            // Said plainly, and still sendable. PeakMail does not
                            // know what the server at the other end accepts.
                            true => trf(
                                "{size} attached \u{2014} many servers refuse messages this large",
                                &[("size", &format_size(encoded.min(u32::MAX as usize) as u32))],
                            ),
                            false => trf(
                                "{size} attached",
                                &[("size", &format_size(encoded.min(u32::MAX as usize) as u32))],
                            ),
                        }))
                }))
                .children(self.attach_error.clone().map(|message| {
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(theme.red)
                        .child(SharedString::from(trf("Could not attach {what}", &[("what", &message)])))
                }))
                .into_any_element(),
        )
    }

    fn render_completion(
        &self,
        field: Recipients,
        theme: &crate::theme::Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let completion = self.completion.as_ref().filter(|c| c.field == field)?;
        let selected = completion.selected;

        let rows = completion.matches.iter().enumerate().map(|(index, suggestion)| {
            let address = suggestion.address.clone();
            let is_selected = index == selected;
            let name = address.name.trim().to_string();

            popup::menu_choice(("suggestion", index), is_selected, theme)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(completion) = this.completion.as_mut() {
                        completion.selected = index;
                    }
                    this.accept_completion(cx);
                }))
                // The name first and in the readable colour: it is what
                // someone is scanning for. The address is the confirmation.
                .when(!name.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_color(if is_selected { theme.text } else { theme.text_muted })
                            .child(SharedString::from(name.clone())),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_faint)
                        .child(SharedString::from(suggestion.address.addr.clone())),
                )
        });

        // Raised, or the Subject row, a later sibling of this one, would be
        // drawn on top of the list.
        Some(
                popup::menu("suggestions", theme)
                    .z_index(10)
                    .absolute()
                    .top(crate::ui::relative(1.))
                    .left(px(68.))
                    .right(px(16.))
                    .mt_1()
                    .children(rows)
                    .into_any_element(),
        )
    }
}

impl Focusable for Composer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        // The body keeps its own colours, which a change of theme leaves behind.
        let style = body_style(self.text_size, cx);
        self.body.update(cx, |body, cx| {
            body.set_style(style, cx);
            // As is what stands in it while empty, over a change of language.
            body.set_placeholder(tr("Write your message\u{2026}"), cx);
        });
        self.subject.update(cx, |subject, cx| subject.set_placeholder(tr("Subject"), cx));

        // The window is titled with the subject, the way every mail client
        // does it, so a stack of composers can be told apart from the taskbar
        // alone.
        let title = self.title(cx);
        if self.titled.as_deref() != Some(title.as_str()) {
            window.set_window_title(&title);
            self.titled = Some(title);
        }

        let draft = self.draft(cx);
        let grouped = self.group.is_some();
        let problem: Option<String> = match grouped {
            true => self.group_problem(cx),
            false => draft.problem().map(|p| tr(p).to_string()),
        };
        let recipients = draft.recipients().len();
        let sending = self.sending;
        let error = self.error.clone();
        let show_cc = self.show_cc && !grouped;
        let show_bcc = self.show_bcc && !grouped;
        let group_to = self.render_group_to(&theme);
        let fill_row = self.render_fill_row(&theme, cx);
        let group_panel = self.render_group_panel(&theme, cx);
        let (count_label, send_label) = match self.group_send_labels() {
            Some((count, send)) => (Some(count), send),
            None => (None, tr("Send").to_string()),
        };

        // Which field has the keyboard, for the line under it.
        let to_focused = self.to.read(cx).focus_handle(cx).is_focused(window);
        let cc_focused = self.cc.read(cx).focus_handle(cx).is_focused(window);
        let bcc_focused = self.bcc.read(cx).focus_handle(cx).is_focused(window);
        let subject_focused = self.subject.read(cx).focus_handle.is_focused(window);

        let field = |label: &'static str, focused: bool, input: AnyElement| {
            div()
                // Positioned, so a suggestion list can hang below the row
                // rather than pushing the rest of the form down every time a
                // letter is typed.
                .relative()
                .flex()
                .items_center()
                .gap_3()
                .mx_4()
                .py_1p5()
                .min_h(px(36.))
                .border_b_1()
                .border_color(if focused { theme.accent } else { theme.border_subtle })
                .child(
                    div()
                        .w(px(64.))
                        .flex_shrink_0()
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_muted)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(input))
        };

        // Cc and Bcc, at the end of the To line.
        let link = |id: &'static str, label: &'static str, on: bool, tip: &'static str| {
            div()
                .id(id)
                .flex_shrink_0()
                .cursor_pointer()
                .px_1p5()
                .rounded(px(tokens::CONTROL_RADIUS))
                .text_size(theme.small_text_size)
                .text_color(if on { theme.accent } else { theme.text_muted })
                .hover(|s| s.bg(theme.hover).text_color(theme.text)).pressed(|s| s.bg(theme.selected))
                .tooltip(tip)
                .child(label)
        };

        // The strip along the top: Send first, and what goes with sending.
        let send_blocked = problem.is_some() || sending;
        let status = match (&problem, count_label) {
            (Some(reason), _) => reason.clone(),
            (None, _) if sending => tr("Sending\u{2026}").into(),
            (None, Some(count)) => count,
            (None, None) => trn(recipients, "{n} recipient", "{n} recipients"),
        };
        let toolbar = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .mx(px(tokens::PANE_GAP))
            .mt(px(tokens::PANE_GAP))
            .px_2()
            .h(px(tokens::COMMAND_BAR_HEIGHT))
            .rounded(px(tokens::PANE_RADIUS))
            .bg(theme.elevated)
            .shadow_sm()
            .child(
                div()
                    .id("compose-send")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .h(px(tokens::CONTROL_HEIGHT))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .when(!send_blocked, |s| {
                        s.cursor_pointer()
                            .bg(theme.primary)
                            .text_color(theme.on_primary)
                            .hover(|s| s.bg(theme.primary_hover))
                            .pressed(|s| s.opacity(0.85))
                    })
                    // Disabled rather than absent: the reason it cannot send
                    // is shown along the same strip.
                    .when(send_blocked, |s| {
                        s.bg(theme.selected_inactive).text_color(theme.text_faint)
                    })
                    .tooltip(crate::keys::label("cmd-enter"))
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
                    .child(
                        svg()
                            .path(icons::SEND)
                            .size(px(14.))
                            .text_color(if send_blocked { theme.text_faint } else { theme.on_primary }),
                    )
                    .child(send_label),
            )
            .child(
                div()
                    .id("compose-attach")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .h(px(tokens::CONTROL_HEIGHT))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.hover))
                    .pressed(|s| s.bg(theme.selected))
                    .on_click(cx.listener(|this, _, _, cx| this.choose_files(cx)))
                    .child(svg().path(icons::PAPERCLIP).size(px(14.)).text_color(theme.text_muted))
                    .child(tr("Attach")),
            )
            .child(self.render_format_toggle(&theme, cx))
            .children(self.render_remind(&theme, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .child(SharedString::from(status)),
            )
            .child(
                div()
                    .id("compose-discard")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .size(px(tokens::CONTROL_HEIGHT))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.hover))
                    .pressed(|s| s.bg(theme.selected))
                    .tooltip(tr("Discard"))
                    .on_click(cx.listener(|this, _, window, cx| this.discard(window, cx)))
                    .child(svg().path(icons::DELETE).size(px(15.)).text_color(theme.red)),
            );

        // The message itself, on a card under the strip.
        let card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .m(px(tokens::PANE_GAP))
            .rounded(px(tokens::PANE_RADIUS))
            .bg(theme.background)
            .overflow_hidden()
            .pt_1()
            // Stacked from the top down, so that a list hanging from one row
            // is drawn over the rows under it.
            .child(field(tr("From"), false, self.render_from(&theme, cx)).z_index(5))
            .child(match group_to {
                Some(group_to) => field(tr("To"), false, group_to).z_index(4),
                None => field(tr("To"), to_focused, self.to.clone().into_any_element())
                    .z_index(4)
                    .child(
                        link("compose-cc", tr("Cc"), show_cc, if show_cc { tr("Hide Cc") } else { tr("Add Cc") })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_cc = !this.show_cc;
                                // Asked for to be written in; put away, and
                                // the caret goes back to the line it was by.
                                let field = if this.show_cc { &this.cc } else { &this.to };
                                window.focus(&field.read(cx).focus_handle(cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        link("compose-bcc", tr("Bcc"), show_bcc, if show_bcc { tr("Hide Bcc") } else { tr("Add Bcc") })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_bcc = !this.show_bcc;
                                // Asked for to be written in; put away, and
                                // the caret goes back to the line it was by.
                                let field = if this.show_bcc { &this.bcc } else { &this.to };
                                window.focus(&field.read(cx).focus_handle(cx));
                                cx.notify();
                            })),
                    )
                    .children(self.render_completion(Recipients::To, &theme, cx)),
            })
            .children(show_cc.then(|| {
                field(tr("Cc"), cc_focused, self.cc.clone().into_any_element())
                    .z_index(3)
                    .children(self.render_completion(Recipients::Cc, &theme, cx))
            }))
            .children(show_bcc.then(|| {
                field(tr("Bcc"), bcc_focused, self.bcc.clone().into_any_element())
                    .z_index(2)
                    .children(self.render_completion(Recipients::Bcc, &theme, cx))
            }))
            .child(field(tr("Subject"), subject_focused, self.subject.clone().into_any_element()))
            .children(fill_row.map(|row| field(tr("Fill in"), false, row)))
            .children(self.render_tools(&theme, cx))
            .child(
                // A block, not a flex row: a flex row stretches the area to
                // exactly its own height, and then there is nothing to scroll.
                div()
                    .id("compose-body")
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .py_3()
                    .overflow_y_scroll()
                    .bg(theme.background)
                    .text_color(theme.text)
                    // The face and size are set on the area itself, not here.
                    // See `AreaStyle`.
                    .child(self.body.clone()),
            )
            .children(self.render_attachments(&theme, cx))
            .children(error.map(|message| {
                div()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(theme.small_text_size)
                    .text_color(theme.red)
                    .child(SharedString::from(message))
            }));

        div()
            .track_focus(&self.focus_handle)
            // Anywhere else is a dismissal, which is what every menu does and
            // what stops one being left open behind the message being written.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.picking_from {
                        this.picking_from = false;
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(Self::send_action))
            .on_action(cx.listener(Self::discard_action))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::close_action))
            .on_action(cx.listener(Self::next_field))
            .on_action(cx.listener(Self::prev_field))
            .on_action(cx.listener(Self::completion_next))
            .on_action(cx.listener(Self::completion_prev))
            .on_action(cx.listener(Self::accept_action))
            .on_action(cx.listener(Self::bigger))
            .on_action(cx.listener(Self::smaller))
            .on_action(cx.listener(Self::reset_text))
            // Dropped on the window rather than on a target drawn for the
            // purpose. There is nowhere in a composer a file could be dropped
            // and mean anything else, and a drop zone that only accepts files
            // in one rectangle is one people miss.
            .on_file_drop({
                let this = cx.entity().downgrade();
                move |paths, _, app| {
                    let _ = this.update(app, |this, cx| this.attach_paths(paths, cx));
                }
            })
            .size_full()
            .flex()
            .bg(theme.canvas)
            .font_family(theme.font)
            .text_size(theme.text_size)
            .text_color(theme.text)
            .line_height(px(18.))
            // The message, and beside it — for a group — who it goes to.
            .child(div().flex().flex_col().flex_1().min_w_0().h_full().child(toolbar).child(card))
            .children(group_panel)
            .children(self.peek.render(&theme))
    }
}

impl Workspace {
    /// Opens a blank message from the selected account.
    pub fn open_compose(&mut self, cx: &mut Context<Self>) {
        let Some(from) = self.sending_identity() else {
            self.status = tr("No account configured to send from").into();
            cx.notify();
            return;
        };

        // A blank message, always. This used to hand back whatever draft was
        // waiting — one left over from the last session, one closed with
        // escape, one whose send failed — which meant "New Message" could open
        // holding a half-written reply to something selected an hour ago, with
        // its recipients and its quote still in it. A command called New has
        // to be the one command nobody has to check the output of.
        //
        // The waiting draft is reached with `ResumeDraft` instead, which says
        // what it does.
        let mut draft = Draft::new(from);
        draft.body = draft::sign(&draft.body, &self.signature_for(&draft.from));
        self.open_composer(&draft, Focus::Recipients, None, cx);
    }

    /// Reopens the draft that was last put down.
    ///
    /// Whatever was most recently handed back — closed, left over from the
    /// last session, or kept because its send failed — and after that the
    /// newest of the drafts listed in the sidebar's Drafts.
    pub fn resume_draft(&mut self, cx: &mut Context<Self>) {
        self.refresh_drafts(cx);
        let listed = self.drafts.local().map(|(id, _)| id);
        let last = self.restored_draft.take().filter(|id| listed.clone().any(|d| d == *id));
        let waiting: Vec<i64> = last.into_iter().chain(listed).collect();
        match waiting.into_iter().find(|id| self.composer_of_draft(*id, cx).is_none()) {
            Some(id) => self.open_saved_draft(id, cx),
            None => self.say(tr("No saved draft"), cx),
        }
    }

    /// Opens a draft that was saved, or brings forward the window it is
    /// already open in.
    pub(crate) fn continue_draft(&mut self, id: i64, draft: &Draft, cx: &mut Context<Self>) {
        if let Some(open) = self.composer_of_draft(id, cx) {
            open.update(cx, |_, window, _| window.activate_window()).ok();
            return;
        }
        // Focused in the body rather than the recipients: a draft being
        // resumed already has its recipients, and the cursor belongs where the
        // writing stopped.
        self.open_composer(draft, Focus::Body, Some(id), cx);
    }

    /// The composer a saved draft is open in.
    pub(crate) fn composer_of_draft(
        &mut self,
        id: i64,
        cx: &mut Context<Self>,
    ) -> Option<WindowHandle<Composer>> {
        self.composers.retain(|handle| handle.entity(cx).is_ok());
        self.composers
            .iter()
            .find(|handle| handle.entity(cx).is_ok_and(|c| c.read(cx).draft_id == Some(id)))
            .cloned()
    }

    /// Opens a reply to the selected message.
    pub fn open_reply(&mut self, kind: ReplyKind, cx: &mut Context<Self>) {
        // The reply needs the original's recipients and its Message-ID, none of
        // which the envelope carries — the body is where they live.
        self.with_selected_message(cx, move |this, envelope, body, html, cx| {
            this.reply_to_message(envelope, body, html, kind, cx);
        });
    }

    /// Hands over the selected message with its own body, and its HTML to
    /// quote when it is read as HTML.
    ///
    /// The reader follows the cursor a moment behind, so what it holds may
    /// still be the message before. Answering with that would quote one
    /// message under another's name, and address it to the wrong people.
    fn with_selected_message(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(
            &mut Self,
            peakmail_core::Envelope,
            peakmail_core::Body,
            Option<String>,
            &mut Context<Self>,
        ) + 'static,
    ) {
        let Some(envelope) = self.selected_envelope().cloned() else { return };
        if let Some(open) = self.open.as_ref().filter(|open| open.envelope.id == envelope.id) {
            let body = open.body.clone();
            let html = quotable_html(open.source, &body);
            return then(self, envelope, body, html, cx);
        }
        self.with_stored_message(envelope, cx, then);
    }

    /// Opens a reply to a message that need not be on screen.
    #[cfg(windows)]
    pub(crate) fn reply_to_envelope(
        &mut self,
        envelope: peakmail_core::Envelope,
        kind: ReplyKind,
        cx: &mut Context<Self>,
    ) {
        self.with_stored_message(envelope, cx, move |this, envelope, body, html, cx| {
            this.reply_to_message(envelope, body, html, kind, cx);
        });
    }

    /// Hands over a message with its body, and its HTML to quote, from the
    /// store.
    fn with_stored_message(
        &mut self,
        envelope: peakmail_core::Envelope,
        cx: &mut Context<Self>,
        then: impl FnOnce(
            &mut Self,
            peakmail_core::Envelope,
            peakmail_core::Body,
            Option<String>,
            &mut Context<Self>,
        ) + 'static,
    ) {
        let store = self.store.clone();
        let source = self.body_source;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move {
                    let body = store.body(envelope.id)?.unwrap_or_default();
                    anyhow::Ok(crate::workspace::OpenMessage::new(envelope, body, source, Vec::new()))
                })
                .await;
            this.update(cx, |this, cx| match read {
                Ok(open) => {
                    let html = quotable_html(open.source, &open.body);
                    then(this, open.envelope, open.body, html, cx);
                }
                Err(e) => {
                    this.status = trf("Could not open: {error}", &[("error", &format!("{e:#}"))]);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens a reply to the open message with `text` already written in it —
    /// a quick reply, ready to change and send. Never sends it.
    pub(crate) fn reply_with_text(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref() else { return };
        let envelope = open.envelope.clone();
        let body = open.body.clone();
        let html = quotable_html(open.source, &body);
        self.reply_written(envelope, body, html, ReplyKind::Sender, Some(text), cx);
    }

    /// Opens a follow-up to a message you sent: a reply to everyone it went
    /// to, with `nudge` written in when there is one. Never sends it.
    pub(crate) fn follow_up_on(
        &mut self,
        envelope: peakmail_core::Envelope,
        body: peakmail_core::Body,
        nudge: String,
        cx: &mut Context<Self>,
    ) {
        let html = self.open.as_ref().and_then(|open| quotable_html(open.source, &body));
        self.reply_written(envelope, body, html, ReplyKind::All, Some(nudge), cx);
    }

    /// Opens a reply to a message that need not be the one selected — the
    /// client book's history answers from here.
    ///
    /// `html` is the original's HTML to quote under the reply, already
    /// sanitized, when it was read as HTML; `None` answers in plain text.
    pub(crate) fn reply_to_message(
        &mut self,
        envelope: peakmail_core::Envelope,
        body: peakmail_core::Body,
        html: Option<String>,
        kind: ReplyKind,
        cx: &mut Context<Self>,
    ) {
        self.reply_written(envelope, body, html, kind, None, cx);
    }

    /// As [`Self::reply_to_message`], with what to say already in place
    /// above the quote and the signature.
    fn reply_written(
        &mut self,
        envelope: peakmail_core::Envelope,
        body: peakmail_core::Body,
        html: Option<String>,
        kind: ReplyKind,
        written: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.reply_identity(&envelope, &body) else {
            self.status = tr("No account configured to send from").into();
            cx.notify();
            return;
        };
        let date = format_date_long(envelope.date, crate::clock::local_offset(envelope.date));
        let quoted = draft::reply_body(&envelope, &date, &body_text(&body));

        let original = Original {
            envelope: &envelope,
            // Threading on the receiving end is done by these two, not by the
            // subject. Without them a reply looks right until somebody edits
            // the subject line, at which point it silently starts a second
            // conversation.
            message_id: Some(&body.message_id).filter(|id| !id.is_empty()).map(String::as_str),
            references: &body.references,
            to: &body.to,
            cc: &body.cc,
            // Where the sender asked for answers to go. This is what makes
            // replying to a mailing list reach the list.
            reply_to: &body.reply_to,
        };

        let mut draft = draft::reply(original, &from, kind, &quoted);
        draft.body = draft::sign(&draft.body, &self.signature_for(&draft.from));
        if let Some(written) = written.filter(|w| !w.trim().is_empty()) {
            draft.body = assist::place_written(&draft.body, written.trim()).0;
        }
        // A message that came as HTML goes back as HTML, with the original
        // under the reply as it was sent rather than flattened into text.
        if let Some(html) = html {
            draft.format = Format::Html;
            draft.quoted_html = Some(draft::reply_quote_html(&envelope, &date, &html));
        }
        self.open_composer(&draft, Focus::Body, None, cx);
    }

    /// Opens a blank message to somebody, from the account they belong to.
    ///
    /// `from` is that account's address when the client book knows it — a
    /// product's signup is written to from that product's address — and
    /// otherwise whichever account a new message would go from.
    pub(crate) fn compose_to(&mut self, to: Address, from: Option<&str>, cx: &mut Context<Self>) {
        let identity = from
            .and_then(|email| self.accounts.iter().find(|a| a.email.eq_ignore_ascii_case(email)))
            .map(|account| Address::new(account.name.clone(), account.email.clone()))
            .or_else(|| self.sending_identity());
        let Some(identity) = identity else {
            self.status = tr("No account configured to send from").into();
            cx.notify();
            return;
        };
        let mut draft = Draft::new(identity);
        draft.to = vec![to];
        draft.body = draft::sign(&draft.body, &self.signature_for(&draft.from));
        self.open_composer(&draft, Focus::Subject, None, cx);
    }

    /// Opens the message a `mailto:` link asked for — one clicked in a
    /// browser or another app, with PeakMail as the app that opens them.
    ///
    /// The caret goes to the first thing the link left blank, so a "contact
    /// us" link with only an address starts at the subject, and one that
    /// filled everything in starts at the writing.
    pub(crate) fn compose_mailto(&mut self, mail: peakmail_core::mailto::Mailto, cx: &mut Context<Self>) {
        let Some(from) = self.sending_identity() else {
            self.say(tr("No account configured to send from"), cx);
            return;
        };
        let mut draft = Draft::new(from);
        draft.to = mail.to;
        draft.cc = mail.cc;
        draft.bcc = mail.bcc;
        draft.subject = mail.subject;
        draft.body = draft::sign(&mail.body, &self.signature_for(&draft.from));

        let focus = match (draft.to.is_empty(), draft.subject.is_empty()) {
            (true, _) => Focus::Recipients,
            (false, true) => Focus::Subject,
            (false, false) => Focus::Body,
        };
        self.open_composer(&draft, focus, None, cx);
    }

    /// Opens a forward of the selected message.
    pub fn open_forward(&mut self, cx: &mut Context<Self>) {
        self.with_selected_message(cx, |this, envelope, body, html, cx| {
            this.forward_message(envelope, body, html, cx);
        });
    }

    fn forward_message(
        &mut self,
        envelope: peakmail_core::Envelope,
        body: peakmail_core::Body,
        html: Option<String>,
        cx: &mut Context<Self>,
    ) {
        // The same rule as a reply: a message forwarded on goes out from the
        // address it came to.
        let Some(from) = self.reply_identity(&envelope, &body) else {
            self.status = tr("No account configured to send from").into();
            cx.notify();
            return;
        };
        let date = format_date_long(envelope.date, crate::clock::local_offset(envelope.date));
        let quoted = draft::forward_body(&envelope, &date, &body.to, &body_text(&body));

        // `Original::new` and not the threading headers: `draft::forward`
        // deliberately starts a new conversation rather than continuing the
        // one being forwarded.
        let mut draft = draft::forward(Original::new(&envelope), &from, &quoted);
        draft.body = draft::sign(&draft.body, &self.signature_for(&draft.from));
        if let Some(html) = html {
            draft.format = Format::Html;
            draft.quoted_html = Some(draft::forward_quote_html(&envelope, &date, &body.to, &html));
        }

        // The files come too. Anything the sender attached is most of why a
        // message gets forwarded, and a forward that silently dropped them is
        // a bug the recipient discovers rather than the sender.
        //
        // Inline images are left out: they belong to the HTML body and are
        // already in the quote, so carrying them again would attach the
        // sender's signature logo to every forward.
        let files: Vec<(usize, String)> = body
            .files()
            .map(|(index, attachment)| (index, attachment.name.clone()))
            .collect();

        if files.is_empty() {
            self.open_composer(&draft, Focus::Recipients, None, cx);
            return;
        }

        // Gathered before the composer opens rather than filled in behind it.
        // Most of these are already on disk and arrive in milliseconds; the
        // ones past the sync cap are fetched from the server, and waiting is
        // the price of a forward that carries what the original had. A
        // composer that opened first would have a window where Send is live
        // and the message is not yet what it claims to be.
        let store = self.store.clone();
        let accounts = self.account_configs();
        let message = envelope.id;
        let count = files.len();

        self.set_sticky_status(match count {
            n => trn(n, "Fetching the attachment\u{2026}", "Fetching {n} attachments\u{2026}"),
        });
        cx.notify();

        cx.spawn(async move |this, cx| {
            let meter = Arc::new(AtomicU64::new(0));
            let gathered = cx
                .background_executor()
                .spawn(async move {
                    let mut attached = Vec::new();
                    let mut missing = Vec::new();

                    for (index, name) in files {
                        match Self::attachment_bytes_anywhere(
                            store.clone(),
                            accounts.clone(),
                            message,
                            index,
                            meter.clone(),
                        )
                        .await
                        {
                            Ok(bytes) => attached.push(Attached::new(name, bytes)),
                            // One unreachable file does not cancel the
                            // forward: the note is still worth sending, and
                            // saying which one is missing beats refusing to
                            // open a composer at all.
                            Err(e) => missing.push(format!("{name}: {e:#}")),
                        }
                    }
                    (attached, missing)
                })
                .await;

            this.update(cx, |this, cx| {
                let (attached, missing) = gathered;
                draft.attachments = attached;

                this.set_sticky_status(match missing.is_empty() {
                    true => String::new(),
                    false => trf("Could not attach {files}", &[("files", &missing.join(", "))]),
                });
                this.open_composer(&draft, Focus::Recipients, None, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Opens a composer window on a draft.
    ///
    /// Answering the same message twice brings the window that is already open
    /// forward instead of opening a second one: two composers for one reply are
    /// two drafts that will disagree, and only one of them can be sent.
    fn open_composer(
        &mut self,
        draft: &Draft,
        focus: Focus,
        draft_id: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        self.open_composer_with(draft, focus, draft_id, None, cx);
    }

    /// As [`Self::open_composer`], for a message that may be to a group.
    fn open_composer_with(
        &mut self,
        draft: &Draft,
        focus: Focus,
        draft_id: Option<i64>,
        group: Option<Group>,
        cx: &mut Context<Self>,
    ) {
        // Windows that have closed leave their handle behind; this is the
        // only moment worth sweeping them.
        self.composers.retain(|handle| handle.entity(cx).is_ok());

        // A saved draft is opened as itself, whatever else answers the same
        // message.
        if draft_id.is_none()
            && let Some(answering) = draft.replying_to
            && let Some(open) = self.composer_answering(answering, cx)
        {
            open.update(cx, |_, window, _| window.activate_window()).ok();
            return;
        }

        let workspace = cx.entity().downgrade();
        let store = self.store.clone();
        let draft = draft.clone();
        // In the sidebar's order, so the menu reads the way the accounts do.
        let identities: Vec<Address> = self
            .sorted_accounts()
            .into_iter()
            .map(|account| Address::new(account.name.clone(), account.email.clone()))
            .collect();
        // Read here, where the workspace is in hand, rather than by the
        // composer while it draws.
        let text_size = self.settings.compose_text();
        // Read here, not by the composer: it draws its first frame while the
        // mailbox is still in the middle of opening it, and cannot read it.
        let reminders = self.settings.follow_ups;

        // A group's needs room down the right for who it goes to.
        let size = if group.is_some() { (1060., 680.) } else { (760., 640.) };
        let spec = WindowSpec {
            title: tr("New Message").into(),
            context: "Compose",
            size,
            min_size: Some((420., 320.)),
            position: None,
            maximized: false,
            title_bar: None,
            fixed: false,
        };

        let opened = open_window(cx, spec, move |window, cx| {
            Composer::new(
                &draft, focus, draft_id, identities, store, workspace, group, text_size, reminders, window,
                cx,
            )
        });

        match opened {
            Ok(handle) => {
                let attached = handle.clone();
                handle
                    .update(cx, |composer, window, cx| {
                        composer.attach(attached.clone());

                        // Saved on the way out however the window is closed:
                        // the close button does not go through this app's own
                        // close action. Skipped once the draft has been dealt
                        // with, because by then the window is going away and
                        // reaching into it again is an error in the log.
                        let settled = composer.settled();
                        window.on_window_should_close(cx, move |_, cx| {
                            if settled.get() {
                                return true;
                            }
                            let stays = attached
                                .update(cx, |composer, _, cx| {
                                    let stays = composer.keep_group_open(cx);
                                    if !stays {
                                        composer.hand_back(cx);
                                    }
                                    stays
                                })
                                .unwrap_or(false);
                            !stays
                        });
                    })
                    .ok();
                self.composers.push(handle);
            }
            Err(e) => {
                self.status = trf("Could not open the composer: {error}", &[("error", &e)]);
                cx.notify();
            }
        }
    }

    /// The composer already answering this message, if one is open.
    ///
    /// Doubles as the sweep for windows that have since closed, which is the
    /// only signal a window handle gives that it is gone.
    fn composer_answering(
        &mut self,
        message: MessageId,
        cx: &mut Context<Self>,
    ) -> Option<WindowHandle<Composer>> {
        self.composers.retain(|handle| handle.entity(cx).is_ok());
        self.composers
            .iter()
            .find(|handle| {
                handle.entity(cx).is_ok_and(|c| c.read(cx).replying_to == Some(message))
            })
            .cloned()
    }

    /// Writes out every open composer's draft.
    ///
    /// Called on quit: the autosave is debounced, so the last sentence typed
    /// before ⌘Q has not necessarily been written yet.
    pub fn save_open_drafts(&mut self, cx: &mut Context<Self>) {
        let composers = std::mem::take(&mut self.composers);
        for handle in &composers {
            // Windows that have already closed are not errors to report; they
            // saved on the way out.
            if handle.entity(cx).is_err() {
                continue;
            }
            handle.update(cx, |composer, _, cx| composer.save_now(cx)).ok();
        }
        self.composers = composers;
        self.composers.retain(|handle| handle.entity(cx).is_ok());
    }

    /// Whether PeakMail should stay open for a message that is kept nowhere.
    ///
    /// A message to a group is never a draft, so quitting would lose it. The
    /// first try brings it forward, saying so; the second one quits.
    pub fn held_open(&mut self, cx: &mut Context<Self>) -> bool {
        let composers = self.composers.clone();
        for handle in composers {
            let held = handle.update(cx, |composer, window, cx| {
                let held = composer.keep_group_open(cx);
                if held {
                    window.activate_window();
                }
                held
            });
            if held.unwrap_or(false) {
                return true;
            }
        }
        false
    }

    /// This account's signature, from `accounts.toml`.
    ///
    /// Read at the moment a composer opens rather than cached: the file is
    /// small, it is edited in Settings a few feet away, and a signature that
    /// needs a restart to take effect is one people assume is broken.
    fn signature_for(&self, from: &Address) -> String {
        signature_of(&from.addr)
    }

    /// The address to send as.
    ///
    /// The account owning the selected message where there is one, so replying
    /// from a unified view answers as the person who was written to; otherwise
    /// the first configured account.
    fn sending_identity(&self) -> Option<Address> {
        let account = self
            .selected_envelope()
            .and_then(|envelope| self.accounts.iter().find(|a| a.id == envelope.account_id))
            .or_else(|| self.accounts.first())?;

        Some(Address::new(account.name.clone(), account.email.clone()))
    }

    /// Who to answer a message as.
    ///
    /// Whichever account the message was actually addressed to, before the
    /// account that happens to own the folder it is filed in. The two are
    /// usually the same and differ exactly where it matters: mail that arrived
    /// for one address and was filed under another — a forwarding address, a
    /// second account subscribed to the same list — should be answered from
    /// the address the sender wrote to, or the reply arrives from a stranger.
    fn reply_identity(
        &self,
        envelope: &peakmail_core::Envelope,
        body: &peakmail_core::Body,
    ) -> Option<Address> {
        let addressed: Vec<&Address> =
            body.to.iter().chain(body.cc.iter()).chain(body.reply_to.iter()).collect();

        addressed_account(&self.accounts, &addressed)
            .map(|account| Address::new(account.name.clone(), account.email.clone()))
            .or_else(|| {
                self.accounts
                    .iter()
                    .find(|a| a.id == envelope.account_id)
                    .map(|account| Address::new(account.name.clone(), account.email.clone()))
            })
            .or_else(|| self.sending_identity())
    }
}

/// How an identity reads in the From row.
///
/// `Name <address>` when the account has a name of its own, and the bare
/// address when it does not — or when the "name" is the address again, which
/// is what an account gets called when nobody has given it a name.
fn identity_label(identity: &Address) -> String {
    let name = identity.name.trim();
    match name.is_empty() || name.eq_ignore_ascii_case(&identity.addr) {
        true => identity.addr.clone(),
        false => format!("{name} <{}>", identity.addr),
    }
}

/// The account among `accounts` that one of `addressed` is written to.
///
/// In the order the message names them rather than the order the accounts are
/// configured in: a message written to both of your addresses is answered from
/// whichever the sender put first, which is the one they meant.
fn addressed_account<'a>(
    accounts: &'a [peakmail_core::Account],
    addressed: &[&Address],
) -> Option<&'a peakmail_core::Account> {
    addressed.iter().find_map(|written_to| {
        accounts.iter().find(|account| account.email.eq_ignore_ascii_case(&written_to.addr))
    })
}

/// The signature configured for an address, or nothing.
///
/// Read from the config each time rather than cached: it is wanted when a
/// draft is made and when the identity changes, both of which are things a
/// person does, not things a frame does.
pub(crate) fn signature_of(addr: &str) -> String {
    peakmail_net::Config::load(peakmail_net::Config::default_path())
        .ok()
        .and_then(|config| {
            config
                .accounts
                .into_iter()
                .find(|a| a.email.eq_ignore_ascii_case(addr))
                .map(|a| a.signature)
        })
        .unwrap_or_default()
}

/// The signature configured for an address, when it is written in HTML.
fn html_signature_of(addr: &str) -> Option<String> {
    Some(signature_of(addr)).filter(|s| draft::signature_is_html(s))
}

/// The text a reply quotes: the plain body, or the formatted one flattened.
/// A message's text, for quoting: its plain part, or its HTML read as text
/// when that is all it has — never the HTML's tags.
pub(crate) fn body_text(body: &peakmail_core::Body) -> String {
    match body.plain.trim().is_empty() {
        false => body.plain.clone(),
        true => peakmail_core::html::html_to_blocks(&body.html)
            .iter()
            .map(peakmail_core::html::Block::text)
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

/// Sends a draft: finds its account, renders it, and hands it to SMTP.
///
/// Free rather than a method because it runs on a background thread and must
/// not touch the composer.
/// The wait after `wait`, as the composer's reminder steps through them:
/// each of `follow_up::WAITS` in turn, then none, then round again.
fn next_wait(wait: Option<u32>) -> Option<u32> {
    use peakmail_core::follow_up::WAITS;
    match wait {
        None => WAITS.first().copied(),
        Some(days) => WAITS.iter().copied().find(|&w| w > days),
    }
}

/// Returns the sent message's Message-ID, which a reply to it will quote.
pub(crate) async fn deliver(store: Store, draft: Draft) -> anyhow::Result<String> {
    use anyhow::Context as _;

    let config = peakmail_net::Config::load(peakmail_net::Config::default_path())?;
    let account = config
        .accounts
        .iter()
        .find(|a| a.email.eq_ignore_ascii_case(&draft.from.addr))
        .or_else(|| config.accounts.first())
        .with_context(|| {
            crate::i18n::trf("no account configured for {address}", &[("address", &draft.from.addr)])
        })?;

    let credentials = account.credentials().await?;

    // A random-enough left-hand side, and the sender's own domain on the
    // right, which is what receiving servers expect to see.
    let unique = format!(
        "{:x}.{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
        std::process::id(),
    );
    let message_id = peakmail_net::compose::message_id(&draft.from, &unique);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    use peakmail_net::compose::Copy;

    let message = peakmail_net::compose::render_with(&draft, &message_id, now, Copy::Sent);
    // Every field, which is what makes a blind copy arrive at all: the
    // envelope is what delivers, and Bcc appears nowhere else.
    let recipients: Vec<String> =
        draft.recipients().iter().map(|a| a.addr.trim().to_string()).collect();

    peakmail_net::smtp::send(account, &credentials, &draft.from.addr, &recipients, &message)
        .await?;

    // Past this point the message has been sent, and nothing below is allowed
    // to say otherwise. Filing the copy is bookkeeping: worth doing, worth
    // logging when it fails, and not worth reporting as a failed send — which
    // is the one error message that would make somebody send it twice.
    // The filed copy is rendered again rather than reusing what went out: it
    // is the one that names the blind copies, so that Sent can answer "who
    // did I send this to" completely.
    let filed = peakmail_net::compose::render_with(&draft, &message_id, now, Copy::Filed);
    if let Err(e) = file_sent_copy(&store, account, &credentials, &filed, now).await {
        log::warn!("the message was sent, but no copy could be filed: {e:#}");
    }

    Ok(message_id)
}

/// Puts a copy of what was just sent into the account's Sent folder.
async fn file_sent_copy(
    store: &Store,
    account: &peakmail_net::AccountConfig,
    credentials: &peakmail_net::Credentials,
    message: &str,
    now: i64,
) -> anyhow::Result<()> {
    file_sent_copies(store, account, credentials, &[(message, now)]).await
}

/// Puts copies of what was just sent into the account's Sent folder, each
/// with the time it went.
///
/// Locally first, so they are in the list before the network is involved at
/// all, and then on the server unless the submission server files its own —
/// on one connection, however many there are. The local rows have no UID; the
/// next sync of that folder hands them one, which is what stops the server's
/// copies arriving as second messages.
pub(crate) async fn file_sent_copies(
    store: &Store,
    account: &peakmail_net::AccountConfig,
    credentials: &peakmail_net::Credentials,
    copies: &[(&str, i64)],
) -> anyhow::Result<()> {
    use anyhow::Context as _;

    let account_id = store
        .accounts()?
        .into_iter()
        .find(|a| a.email.eq_ignore_ascii_case(&account.email))
        .map(|a| a.id);
    // No account row means nothing has ever been synced for this address, so
    // there is no Sent folder to file into and no list to file it for.
    let Some(account_id) = account_id else { return Ok(()) };

    let sent = store
        .mailboxes()?
        .into_iter()
        .find(|m| m.account_id == account_id && m.role == peakmail_core::MailboxRole::Sent);
    let Some(sent) = sent else {
        anyhow::bail!("{} has no Sent folder yet; sync once and it will", account.email)
    };

    let parsed: Vec<_> = copies
        .iter()
        .filter_map(|&(message, sent_at)| {
            let mut parsed = peakmail_net::parse::parse_message(
                message.as_bytes(),
                account_id,
                sent.id,
                // No UID: this copy is local until the server's own is synced
                // and the two are reconciled by Message-ID.
                None,
                peakmail_core::Flags(peakmail_core::Flags::SEEN),
            )?;
            // The renderer stamps the message with the time it built it;
            // trust that over anything re-parsing might make of the Date
            // header.
            parsed.date = sent_at;
            Some(parsed)
        })
        .collect();
    store.ingest(&parsed)?;

    if account.files_sent_mail_itself() {
        return Ok(());
    }

    let messages: Vec<&str> = copies.iter().map(|&(message, _)| message).collect();
    peakmail_net::append_all(account, credentials, &sent.path, &messages)
        .await
        .context("filing the copy on the server")
}

/// A message's HTML, sanitized to go under a reply or forward — when it is
/// read as HTML at all.
///
/// Only when the reader shows it as HTML: a message whose HTML part is a
/// wrapper round one line of text is read as text, and answered as text.
/// What executes or loads a document of its own is taken out; remote images
/// are kept, because what the recipient's client loads is theirs to decide
/// and a logo missing from their own message looks like breakage.
fn quotable_html(source: peakmail_core::html::Source, body: &peakmail_core::Body) -> Option<String> {
    if source != peakmail_core::html::Source::Rich || body.html.trim().is_empty() {
        return None;
    }
    let inline = crate::message_view::inline_data_urls(body);
    Some(peakmail_core::sanitize::for_web_view(&body.html, peakmail_core::sanitize::Remote::Allowed, &inline))
}

#[cfg(test)]
mod tests {

    /// The composer's body is a white page in every theme, so the colours it
    /// draws on that page have to work against *it* rather than against the
    /// window. The dark theme's own caret is white and its own selection fill
    /// is dark, and both were invisible here: a white caret on white paper,
    /// and near-black ink on a near-black fill.
    #[test]
    fn the_reminder_steps_through_its_waits_then_off_then_round() {
        use super::next_wait;
        assert_eq!(next_wait(Some(3)), Some(7));
        assert_eq!(next_wait(Some(7)), None);
        assert_eq!(next_wait(None), Some(1));
        assert_eq!(next_wait(Some(1)), Some(3));
    }

    #[test]
    fn the_page_can_be_written_and_read_on_in_every_theme() {
        use crate::theme::{Theme, ThemeId, contrast};

        for id in ThemeId::ALL {
            let theme = Theme::new(id);
            let (caret, selection) = super::page_marks(&theme);

            // The caret has to be findable against the paper it sits on.
            let against_page = contrast(caret, theme.background);
            assert!(
                against_page >= 4.5,
                "{}: the caret is only {against_page:.1}:1 against the page",
                id.name(),
            );

            // And the ink has to survive being selected.
            let ink_on_selection = contrast(theme.text, selection);
            assert!(
                ink_on_selection >= 4.5,
                "{}: ink on the selection is only {ink_on_selection:.1}:1",
                id.name(),
            );

            // A fill you cannot tell from the paper is not a selection.
            let selection_on_page = contrast(selection, theme.background);
            assert!(
                selection_on_page >= 1.5,
                "{}: the selection is only {selection_on_page:.2}:1 against the page",
                id.name(),
            );
        }
    }
    use super::{addressed_account, identity_label, looks_complete};
    use peakmail_core::{Account, AccountId, Address, address, draft::Draft};

    fn account(id: i64, email: &str) -> Account {
        Account { id: AccountId(id), name: email.into(), email: email.into(), color: 0 }
    }

    #[test]
    fn an_identity_is_not_written_out_twice() {
        // What an account with no name of its own looks like in the store:
        // the address in both fields, which would otherwise be drawn as
        // `wes@x.com <wes@x.com>`.
        assert_eq!(identity_label(&Address::new("wes@x.com", "wes@x.com")), "wes@x.com");
        assert_eq!(identity_label(&Address::new("", "wes@x.com")), "wes@x.com");
        assert_eq!(identity_label(&Address::new("Wes", "wes@x.com")), "Wes <wes@x.com>");
    }

    #[test]
    fn a_reply_is_sent_from_the_address_it_was_written_to() {
        let accounts = [account(1, "work@example.com"), account(2, "home@example.com")];
        let addressed = [Address::new("", "home@example.com")];
        let addressed: Vec<&Address> = addressed.iter().collect();

        assert_eq!(addressed_account(&accounts, &addressed).unwrap().id, AccountId(2));
    }

    #[test]
    fn the_address_the_sender_named_first_is_the_one_to_answer_as() {
        // Written to both of your addresses: the reply comes from the one the
        // sender put first, rather than from whichever account was configured
        // first, which is an accident of a file.
        let accounts = [account(1, "work@example.com"), account(2, "home@example.com")];
        let addressed = [
            Address::new("", "home@example.com"),
            Address::new("", "work@example.com"),
        ];
        let addressed: Vec<&Address> = addressed.iter().collect();

        assert_eq!(addressed_account(&accounts, &addressed).unwrap().id, AccountId(2));
    }

    #[test]
    fn an_address_is_matched_however_it_is_capitalised() {
        let accounts = [account(1, "Work@Example.com")];
        let addressed = [Address::new("", "work@example.COM")];
        let addressed: Vec<&Address> = addressed.iter().collect();

        assert!(addressed_account(&accounts, &addressed).is_some());
    }

    #[test]
    fn mail_addressed_to_nobody_here_has_no_identity_of_its_own() {
        // A list posting, or mail that arrived by a forwarding rule: nothing
        // matches, and the caller falls back to the account it is filed under.
        let accounts = [account(1, "work@example.com")];
        let addressed = [Address::new("", "list@example.org")];
        let addressed: Vec<&Address> = addressed.iter().collect();

        assert!(addressed_account(&accounts, &addressed).is_none());
    }

    #[test]
    fn a_finished_address_is_not_a_question() {
        assert!(looks_complete("ana@example.com"));
        assert!(!looks_complete("ana@example"), "no dot yet, still being typed");
        assert!(!looks_complete("ana@"), "nor is a bare at sign");
        assert!(!looks_complete("@example.com"), "and neither is a domain alone");
        assert!(!looks_complete("ana"));
    }

    /// A composer is worth saving once it differs from what it opened with.
    ///
    /// Not "once it is non-empty": a reply opens with recipients, a quoted
    /// original and a signature already in it, and none of that is something
    /// the user wrote.
    #[test]
    fn a_draft_is_only_worth_saving_once_something_changes() {
        let mut opened = Draft::new(Address::new("Wes", "wes@example.com"));
        opened.to = address::decode_list("ana@example.com");
        opened.subject = "Re: the roof".into();
        opened.body = "\n\n-- \nWes\n\nOn Tuesday, Ana wrote:\n> hello".into();

        assert_eq!(opened.clone(), opened, "an untouched composer has nothing to save");

        let mut typed = opened.clone();
        typed.body.insert_str(0, "on my way");
        assert_ne!(typed, opened);

        let mut added_someone = opened.clone();
        added_someone.cc = address::decode_list("bo@example.com");
        assert_ne!(added_someone, opened);
    }

    /// The composer round-trips its recipient fields through the same encoding
    /// the store uses, so a name containing a comma has to survive.
    #[test]
    fn recipient_fields_round_trip_through_the_text_field() {
        let people = vec![
            Address::new("Ruiz, Ana", "ana@example.com"),
            Address::bare("bo@example.com"),
        ];

        let encoded = address::encode_list(&people);
        assert_eq!(address::decode_list(&encoded), people);
    }

    #[test]
    fn a_draft_with_no_recipients_reports_why_it_cannot_send() {
        let draft = Draft::new(Address::new("Wes", "wes@example.com"));
        assert_eq!(draft.problem(), Some("no recipients"));
    }

    #[test]
    fn a_typo_in_a_recipient_is_caught_before_the_connection_opens() {
        let mut draft = Draft::new(Address::new("Wes", "wes@example.com"));
        draft.to = address::decode_list("not-an-address");
        // `decode_list` drops anything without an `@`, so this is empty rather
        // than invalid — either way it is not sendable.
        assert!(draft.problem().is_some());

        draft.to = address::decode_list("bo@example");
        assert_eq!(draft.problem(), Some("a recipient address looks wrong"));
    }
}
