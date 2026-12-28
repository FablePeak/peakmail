//! The reading pane.
//!
//! Mail is laid out with the same text system as everything else in the
//! window: no embedded browser, no per-message stylesheet fighting the theme.
//! A block's spans become the spans of one native text, which means a
//! paragraph is a single shaped line-wrapped text object rather than a row of
//! inline boxes — that is what makes wrapping work and what keeps a long
//! message cheap to scroll.

use std::ops::Range;
use std::rc::Rc;

use crate::ui::prelude::*;
use crate::ui::{
    Action, AnyElement, ClickEvent, Context, Div, FontWeight, Hsla, SharedString, Stateful, Window, div, px, relative,
    svg, virtual_list,
};
use nsh_core::element::{self, ParentElement as _};
use peakmail_core::{
    Envelope, MessageId, format_size, html,
    html::{Block, Span},
};

use crate::{
    actions::{Forward, Reply, ReplyAll},
    i18n::{tr, trf, trn},
    icons,
    images::{Embedded, ImageStore, Remote},
    theme::{self, Theme, ThemeAccess as _, tokens},
    workspace::{AttachmentLoad, AttachmentNote, OPEN_MESSAGE, NoteTone, OpenMessage, Workspace},
};

/// What a message in a conversation is taken to be tall, before it is laid
/// out.
const ESTIMATED_MESSAGE: f32 = 120.;

/// One that is folded to a line.
const FOLDED_MESSAGE: f32 = 40.;

/// Where a message's words start: under the sender's name, past the avatar.
const BODY_INDENT: f32 = 16. + tokens::AVATAR + 12.;

use crate::message_rows::SelectionSummary;

impl Workspace {
    pub(crate) fn render_reader(
        &self,
        theme: &Theme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        // A marked set of more than one is what the toolbar will act on, so
        // it is what the reader has to describe. Showing one of the messages
        // instead — whichever the cursor happens to sit on — reads as "this is
        // the message", and archive then takes all twenty.
        if self.is_multi_select() && self.selection_summary().rows > 1 {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .bg(theme.surround)
                .child(self.render_selection_summary(theme));
        }

        let content = match self.open.as_ref() {
            None => {
                // A new install has no message to select, and "Select a
                // message" over an empty list is a dead end.
                if self.is_first_run() {
                    self.render_welcome(theme, cx)
                } else if self.loading.is_some() {
                    // On its way, and slow: nothing yet, rather than a request
                    // to select what has been selected.
                    div().flex_1().into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .child(svg().path(crate::icons::MAIL).size(px(48.)).text_color(theme.text_faint))
                        .child(div().text_color(theme.text_faint).child(tr("Select a message")))
                        .into_any_element()
                }
            }

            Some(open) => {
                // In conversation mode the thread replaces the single message,
                // oldest first, so a reply reads in the order it was written.
                let thread = self.showing_thread() && self.thread.len() > 1;
                let focused_id = open.envelope.id;

                if thread {
                    // A conversation is laid out a message at a time, as it
                    // scrolls into view, rather than all at once: a long
                    // thread is twenty or thirty messages, nearly all of them
                    // below the fold, and laying every one of them out was
                    // most of what opening it cost.
                    if self.reader_list_new.take() {
                        // Another conversation: at the first that is open,
                        // with a line or two of what came before it.
                        let first = self
                            .thread
                            .iter()
                            .position(|m| self.thread_folds.is_open(m.envelope.id))
                            .unwrap_or_default();
                        match first.saturating_sub(2) {
                            0 => self.reader_list.scroll_to_item(0, crate::ui::ScrollStrategy::Top),
                            at => self.reader_list.open_at(at),
                        }
                    }
                    // Unless it was opened for one of its messages.
                    if let Some(at) = self
                        .thread_at
                        .get()
                        .and_then(|id| self.thread.iter().position(|m| m.envelope.id == id))
                    {
                        self.reader_list.open_at(at);
                        self.thread_at.set(None);
                    }
                    let keys: Rc<Vec<u64>> =
                        Rc::new(self.thread.iter().map(|m| m.envelope.id.0 as u64).collect());
                    let workspace = cx.weak_entity();
                    // A conversation opens on its oldest message, so what answers
                    // the selected one is over it, on the subject's line.
                    let subject = self.render_subject(&open.envelope, Some(cx), theme);
                    let list = virtual_list(&self.reader_list, keys, ESTIMATED_MESSAGE, move |ix, app| {
                        let Some(workspace) = workspace.upgrade() else {
                            return div().into_any_element();
                        };
                        workspace.update(app, |this, cx| {
                            let theme = cx.theme().clone();
                            let (Some(open), Some(message)) = (this.open.as_ref(), this.thread.get(ix))
                            else {
                                return div().into_any_element();
                            };
                            let focused = message.envelope.id == open.envelope.id;
                            if this.thread_folds.is_open(message.envelope.id) {
                                this.render_message(message, true, focused, &theme, cx)
                            } else {
                                this.render_folded(message, focused, &theme, cx)
                            }
                        })
                    })
                    .flex_1()
                    .min_h_0();
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .child(subject)
                        .child(list)
                        .into_any_element()
                } else {
                    let message = match self.thread.first() {
                        Some(only) if self.showing_thread() => only,
                        _ => open,
                    };
                    let rendered = self.render_message(message, false, true, theme, cx);
                    div()
                        // Named for the message, so another one starts at the
                        // top.
                        .id(("reader-scroll", focused_id.0))
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(rendered)
                        .into_any_element()
                }
            }
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(theme.surround)
            .child(content)
    }

    /// Only a new list or a change to the marks changes the summary.
    ///
    /// Read from the list rather than from the marked set: a mark on something
    /// the current filter no longer shows is not something the reader can
    /// describe, and counting it would put a number on screen that does not
    /// match what is highlighted.
    fn selection_summary(&self) -> &SelectionSummary {
        self.marked_summary.get_or_init(|| {
            if let Some(summary) = self.envelopes.summary_for(&self.marked) {
                return summary;
            }
            let mut summary = SelectionSummary::default();
            for &id in self.ordered_marks().iter() {
                let Some(e) = self.envelopes.by_id(id) else { continue };
                summary.include(e);
            }
            summary
        })
    }

    /// What is selected, in place of one of the messages that is.
    fn render_selection_summary(&self, theme: &Theme) -> AnyElement {
        // With conversations grouped, a row stands for a thread, and the two
        // numbers are both true and both worth saying: the toolbar acts on the
        // messages, and the list shows the rows.
        let SelectionSummary { rows, messages, oldest, newest } = *self.selection_summary();

        let when = |ts: i64| {
            SharedString::from(crate::dates::long(ts, crate::clock::local_offset(ts)))
        };

        let span = match oldest == newest {
            // Everything selected landed in the same minute, so a range would
            // print the same thing twice.
            true => vec![(tr("Sent"), when(oldest))],
            false => vec![(tr("Oldest"), when(oldest)), (tr("Newest"), when(newest))],
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .p_8()
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(trn(messages, "{n} message selected", "{n} messages selected")),
            )
            .children((messages != rows).then(|| {
                div()
                    .text_color(theme.text_muted)
                    .child(trn(rows, "in {n} conversation", "in {n} conversations"))
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_size(theme.small_text_size)
                    .children(span.into_iter().map(|(label, value)| {
                        div()
                            .flex()
                            .gap_3()
                            .child(
                                div()
                                    .w(px(72.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_color(theme.text_faint)
                                    .child(label),
                            )
                            .child(div().text_color(theme.text_muted).child(value))
                    })),
            )
            .into_any_element()
    }

    fn render_message(
        &self,
        message: &OpenMessage,
        in_thread: bool,
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let envelope = &message.envelope;
        let images = BlockImages {
            embedded: &message.embedded,
            store: &self.images,
            allowed: self.images.is_allowed(envelope.id, envelope.from.domain().as_deref()),
            viewer: PictureOpener {
                message: envelope.id,
                files: &message.body.attachments,
                workspace: cx.weak_entity(),
            },
        };

        // An image the message draws is already visible in it; listing it
        // again as a file is noise. One that only looks embedded is a file
        // (see `Body::draws`).
        // Paired with its original index, because attachment bytes are keyed
        // by position in the message's *full* list and this one is filtered.
        let files: Vec<(usize, peakmail_core::Attachment)> =
            message.body.files().map(|(index, a)| (index, a.clone())).collect();

        // A designed letter has the card's whole width, as its sender counted
        // on; words start under the sender's name.
        let designed = message.page.as_ref().filter(|page| page.designed);
        let body = match designed {
            Some(page) => div().w_full().selectable().child(crate::page_view::render(page, theme, &images)),
            None => div()
            .flex()
            .flex_col()
            .gap_2()
            // Under the sender's name, past the avatar.
            .pl(px(BODY_INDENT))
            .pr_4()
            .py_3()
            .max_w(px(760. + BODY_INDENT))
            // One selection across the whole body, so it can be carried from
            // one paragraph into the next and copied.
            .selectable()
            .map(|this| match message.source {
                html::Source::Rich if message.page.is_some() => this.children(
                    message.page.as_ref().map(|page| crate::page_view::render(page, theme, &images)),
                ),
                html::Source::Plain => this.child(plain_body_area(&message.blocks, theme)),
                html::Source::Rich => this.children(
                    message
                        .blocks
                        .iter()
                        // `filter_map`, because a blocked image with nothing
                        // to say about itself renders as no element at all —
                        // an empty one would still take the column's row gap.
                        .enumerate()
                        .filter_map(|(ix, block)| render_block(ix, block, theme, &images)),
                ),
            }),
        };

        // What answers the message again, where the reader has got to the end
        // of it. These act on the selected message, so only its card has them.
        let answers = focused.then(|| {
            let button = |id: &'static str, icon, label: &'static str, tint, action: Box<dyn Action>| {
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .h(px(tokens::CONTROL_HEIGHT))
                    .px_3()
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .text_color(theme.text)
                    .hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected))
                    .child(svg().path(icon).size(px(14.)).text_color(tint))
                    .child(label)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        window.dispatch_action(action.boxed_clone(), cx);
                    }))
            };
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .pl(px(BODY_INDENT))
                .pr_4()
                .pt_1()
                .pb_4()
                .child(button(
                    "answer-reply",
                    icons::REPLY,
                    tr("Reply"),
                    theme.icon_reply,
                    Box::new(Reply),
                ))
                .child(button(
                    "answer-forward",
                    icons::FORWARD,
                    tr("Forward"),
                    theme.icon_forward,
                    Box::new(Forward),
                ))
        });

        let card = div()
            .flex()
            .flex_col()
            .mx_3()
            .mb_3()
            .rounded(px(tokens::PANE_RADIUS))
            .overflow_hidden()
            .bg(theme.background)
            // In a conversation, the message you actually selected keeps a
            // subtle accent rail so it stays findable while you scroll.
            .when(in_thread && focused, |s| {
                s.border_l(px(2.)).border_color(theme.accent)
            })
            .child(self.render_header(envelope, &message.body, in_thread, focused, theme, cx))
            // Directly under who sent it, where it is seen; at the foot of a
            // long newsletter it was easy to never scroll to.
            .children((!files.is_empty()).then(|| {
                render_attachments(
                    envelope.id,
                    &files,
                    &message.stored_attachments,
                    self.attachment_note.as_ref(),
                    &self.attachment_progress,
                    theme,
                    cx,
                )
            }))
            .children(self.render_priority_bar(envelope.id, theme, cx))
            .children(self.render_extension_banners(envelope.id, theme))
            .children(self.render_unsubscribe_bar(envelope.id, theme, cx))
            .children(self.render_source_chip(message, theme, cx))
            .children(self.render_image_bar(message, theme, cx))
            .child(body)
            .children(answers);

        div()
            .flex()
            .flex_col()
            // Full width, said outright: in a conversation each message is
            // laid out on its own as the reader scrolls, and on its own a box
            // shrinks to fit its content — headers wrapped at whatever width
            // the shortest line gave them.
            .w_full()
            .children((!in_thread).then(|| self.render_subject(envelope, None, theme)))
            .child(card)
            .into_any_element()
    }

    pub(crate) fn toggle_message_fold(&mut self, id: MessageId, cx: &mut Context<Self>) {
        self.thread_folds.toggle(id);
        cx.notify_panes(OPEN_MESSAGE);
    }

    /// A message of a conversation as one line: who, how it starts, and when.
    fn render_folded(
        &self,
        message: &OpenMessage,
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let envelope = &message.envelope;
        let id = envelope.id;
        let (circle, letters) = theme.badge(envelope.from.short());
        let offset = crate::clock::local_offset(envelope.date);
        let line = div()
            .id(("message-line", id.0))
            .flex()
            .items_center()
            .gap_3()
            .mx_3()
            .mb_1()
            .px_4()
            .h(px(FOLDED_MESSAGE))
            .rounded(px(tokens::PANE_RADIUS))
            .overflow_hidden()
            .bg(theme.background)
            .when(focused, |s| s.border_l(px(2.)).border_color(theme.accent))
            .cursor_pointer()
            .hover(|s| s.bg(theme.hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_message_fold(id, cx)))
            .child(match self.sender_logo(envelope, cx) {
                Some(logo) => crate::logos::round(&logo, 24.)
                    .mx(px((tokens::AVATAR - 24.) / 2.))
                    .into_any_element(),
                None => div()
                    .flex_shrink_0()
                    .size(px(24.))
                    .ml(px((tokens::AVATAR - 24.) / 2.))
                    .mr(px((tokens::AVATAR - 24.) / 2.))
                    .rounded_full()
                    .bg(circle)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(letters)
                    .child(SharedString::from(envelope.from.initials()))
                    .into_any_element(),
            })
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.4))
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(envelope.from.short().to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_muted)
                    .child(envelope.snippet.clone()),
            )
            .children(message.body.files().next().map(|_| {
                svg().path(icons::PAPERCLIP).size(px(14.)).flex_shrink_0().text_color(theme.text_faint)
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .child(crate::dates::short(envelope.date, crate::clock::now_seconds(), offset)),
            );
        // The list lays each out on its own; see `render_message`.
        div().flex().flex_col().w_full().child(line).into_any_element()
    }

    /// Opens or folds the whole conversation, on its subject's line.
    fn fold_all_mark(&self, theme: &Theme, cx: &mut Context<Self>) -> crate::ui::Div {
        let all = self.thread_folds.all_open();
        let (icon, tip) = match all {
            true => (icons::COLLAPSE_ALL, tr("Collapse all")),
            false => (icons::EXPAND_ALL, tr("Expand all")),
        };
        mark(("fold-all", 0), icon, tip, theme.text_faint, theme).on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                let last = this.thread.last().map(|m| m.envelope.id);
                this.thread_folds.set_all(!all, last);
                cx.notify_panes(OPEN_MESSAGE);
            },
        ))
    }

    /// The subject over the cards, with what extensions say in a word.
    fn render_subject(
        &self,
        envelope: &Envelope,
        answers: Option<&mut Context<Self>>,
        theme: &Theme,
    ) -> AnyElement {
        // Given for a conversation only.
        let answers = answers.map(|cx| {
            let fold = self.fold_all_mark(theme, cx);
            let mut marks = vec![fold];
            marks.extend(answer_marks(envelope.id, theme, cx));
            marks
        });
        // It can be selected and copied, the way the body can.
        let subject = div()
            .selectable()
            .text_size(px(tokens::TITLE))
            .line_height(px(tokens::TITLE + 7.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text)
            .child(if envelope.subject.trim().is_empty() {
                tr("(no subject)").to_string()
            } else {
                envelope.subject.clone()
            });
        // Where they would leave a word a line of the subject, the marks go
        // under it.
        let (beside, below) = match self.reader_width() < SUBJECT_ALONE {
            true => (None, answers),
            false => (answers, None),
        };
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .pt_3()
            .pb_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .child(div().flex_1().min_w_0().child(subject))
                    .children(self.render_extension_tags(envelope.id, theme))
                    .children(beside.into_iter().flatten()),
            )
            .children(below.map(|marks| div().flex().items_center().gap_0p5().px_2().pt_1().children(marks)))
            .into_any_element()
    }

    fn render_header(
        &self,
        envelope: &Envelope,
        body: &peakmail_core::Body,
        in_thread: bool,
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (circle, letters) = theme.badge(envelope.from.short());
        let id = envelope.id;
        let flagged = envelope.flags.is_flagged();

        let recipients = if body.to.is_empty() {
            String::new()
        } else {
            let names: Vec<String> = body.to.iter().map(|a| a.full()).collect();
            trf("to {names}", &[("names", &names.join(", "))])
        };

        // One line each, cut with an ellipsis: an address broken in the middle
        // of a word reads as two.
        let from = div()
            .selectable()
            .truncate()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.accent)
            .child(envelope.from.full());
        let to = div()
            .selectable()
            .truncate()
            .text_size(theme.small_text_size)
            .text_color(theme.text_muted)
            .child(recipients);

        // Reply and its kin act on the selected message, so only its header
        // offers them.
        let answers = focused.then(|| answer_marks(id, theme, cx));

        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_0p5()
            .max_w_full()
            .children(self.render_client_chip(envelope, body, theme, cx))
            .children(self.render_unsubscribe_button(envelope, body, theme, cx))
            .children(answers.into_iter().flatten())
            .child(
                mark(
                    ("flag", id.0),
                    icons::FLAG,
                    tr("Flag"),
                    if flagged { theme.icon_flag } else { theme.text_faint },
                    theme,
                )
                .when(flagged, |s| s.bg(theme.selected))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_flag_on_card(id, cx)
                })),
            );
        // Beside the picture there is less than these take: across all of it
        // they are still in one line.
        let (beside, below) = match self.reader_width() < ACTIONS_BELOW {
            true => (None, Some(div().px_2().pt_1().child(actions))),
            false => (Some(actions), None),
        };

        let row = div()
            .flex()
            .items_start()
            .gap_3()
            .px_4()
            .child(match self.sender_logo(envelope, cx) {
                Some(logo) => crate::logos::round(&logo, tokens::AVATAR).into_any_element(),
                None => div()
                    .flex_shrink_0()
                    .size(px(tokens::AVATAR))
                    .rounded_full()
                    .bg(circle)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme.small_text_size)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(letters)
                    .child(SharedString::from(envelope.from.initials()))
                    .into_any_element(),
            })
            // Two lines beside the picture, each giving the address all the
            // width that what stands at its right leaves.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            // The buttons go under the name where they would
                            // leave nothing of it.
                            .flex_wrap()
                            .items_center()
                            .gap_x_2()
                            .child(from.flex_1().min_w(px(80.)))
                            .children(beside),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(to.flex_1().min_w(px(120.)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(theme.small_text_size)
                                    .text_color(theme.text_faint)
                                    .child(crate::dates::long(
                                        envelope.date,
                                        crate::clock::local_offset(envelope.date),
                                    )),
                            ),
                    ),
            );

        div()
            .id(("message-head", id.0))
            .flex()
            .flex_col()
            .py_3()
            // One of several folds back to its line.
            .when(in_thread, |s| {
                s.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_message_fold(id, cx)
                }))
            })
            .child(row)
            .children(below)
            .into_any_element()
    }
}

/// How narrow the reader is when a conversation's subject has the line to
/// itself.
const SUBJECT_ALONE: f32 = 400.;

/// How narrow the reader is when what can be done with a message goes under its
/// sender's picture too, rather than beside it: Unsubscribe and four marks
/// would take two lines there.
const ACTIONS_BELOW: f32 = 310.;

/// An icon that is pressed, in a header.
fn mark(
    id: (&'static str, i64),
    icon: &'static str,
    tip: &'static str,
    tint: Hsla,
    theme: &Theme,
) -> crate::ui::Div {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(tokens::CONTROL_HEIGHT))
        .flex_shrink_0()
        .rounded(px(tokens::CONTROL_RADIUS))
        .cursor_pointer()
        .hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected))
        .tooltip(tip)
        .child(svg().path(icon).size(px(15.)).text_color(tint))
}

/// Reply, reply all and forward, as marks.
fn answer_marks(
    message: MessageId,
    theme: &Theme,
    cx: &mut Context<Workspace>,
) -> [crate::ui::Div; 3] {
    let answer = |name, icon, tip, tint, action: Box<dyn Action>| {
        mark((name, message.0), icon, tip, tint, theme).on_click(cx.listener(move |_, _, window, cx| {
            window.dispatch_action(action.boxed_clone(), cx);
        }))
    };
    [
        answer("head-reply", icons::REPLY, tr("Reply"), theme.icon_reply, Box::new(Reply)),
        answer("head-reply-all", icons::REPLY_ALL, tr("Reply all"), theme.icon_reply, Box::new(ReplyAll)),
        answer("head-forward", icons::FORWARD, tr("Forward"), theme.icon_forward, Box::new(Forward)),
    ]
}

/// The mark on the save control.
///
/// A downward arrow to a line — the same shape every browser puts on a
/// download — as a text glyph rather than another icon file, because at this
/// size it is one stroke and a bar, and it is the only place it appears.
const SAVE_GLYPH: &str = "\u{2913}";

fn render_attachments(
    message: MessageId,
    attachments: &[(usize, peakmail_core::Attachment)],
    stored: &[usize],
    note: Option<&AttachmentNote>,
    loading: &std::collections::HashMap<(MessageId, usize), AttachmentLoad>,
    theme: &Theme,
    cx: &mut Context<Workspace>,
) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
    let chips: Vec<_> = attachments
        .iter()
        .map(|(index, attachment)| {
            let index = *index;
            // Every chip is clickable. Anything past the size cap kept its
            // name and lost its bytes, and used to be drawn faded and inert —
            // which made a 15 MB PDF something the reader could tell you about
            // and not give you. It is fetched from the server instead, so the
            // only difference here is that it takes a moment and says so.
            let on_disk = stored.contains(&index);
            // Fetching already. The chip stops answering until it lands, so a
            // second press cannot start a second download of the same file.
            let progress = loading.get(&(message, index)).map(|load| load.fraction);
            let name = attachment.name.clone();
            let save_name = attachment.name.clone();
            let picture = (on_disk && crate::peek::may_be_picture(&attachment.mime, &attachment.name))
                .then(|| (attachment.mime.clone(), attachment.name.clone()));

            div()
                .id(("attachment", index))
                .max_w_full()
                .when_some(picture, |s, file| {
                    s.on_hover_at(cx.listener(move |this, at: &Option<_>, _, cx| {
                        this.peek_attachment(message, index, file.clone(), *at, cx);
                    }))
                })
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .bg(theme.elevated)
                .border_1()
                .border_color(theme.border)
                .when(progress.is_none(), |s| {
                    // The chip itself previews. Looking is the common case by
                    // a wide margin — "what is this" gets asked of every
                    // attachment, "keep this" of a few — so it is the one that
                    // costs no aim.
                    s.cursor_pointer()
                        .hover(|s| s.border_color(theme.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.preview_attachment(message, index, name.clone(), cx);
                        }))
                })
                .when(progress.is_some(), |s| s.border_color(theme.accent))
                .child(
                    svg()
                        .path(crate::icons::PAPERCLIP)
                        .size(px(13.))
                        .flex_shrink_0()
                        .text_color(theme.text_faint),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme.small_text_size)
                        .child(SharedString::from(attachment.name.clone())),
                )
                .children(progress.map(|fraction| download_bar(theme, fraction)))
                .child({
                    // The note displaces the size while it is up. The size is
                    // what the chip says when it has nothing else to say, and
                    // "1.2 MB" is not the answer to a click.
                    let mine = note.filter(|n| n.message == message && n.index == index);
                    let (text, color) = match mine {
                        Some(note) => (
                            note.text.clone(),
                            match note.tone {
                                NoteTone::Working => theme.text_muted,
                                NoteTone::Done => theme.green,
                                NoteTone::Failed => theme.red,
                            },
                        ),
                        None if on_disk => (format_size(attachment.size), theme.text_faint),
                        // Still worth saying: it is the difference between
                        // opening at once and waiting on a download.
                        None => (
                            trf("{size} \u{00b7} on the server", &[("size", &format_size(attachment.size))]),
                            theme.text_faint,
                        ),
                    };
                    div()
                        .flex_shrink_0()
                        .text_size(theme.small_text_size)
                        .text_color(color)
                        .child(SharedString::from(text))
                })
                // Saving needs its own target, now that the chip is a preview.
                // Drawn only when there is something to save: on an
                // attachment past the size cap it would be a button that
                // cannot work, next to text explaining why.
                .children(progress.is_none().then(|| {
                    div()
                        .id(("save-attachment", index))
                        .flex_shrink_0()
                        .px_1()
                        .rounded_sm()
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_faint)
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme.accent).bg(theme.hover))
                        .child(SharedString::from(SAVE_GLYPH))
                        .tooltip(tr("Save to Downloads"))
                        // The chip underneath previews on click; a press goes
                        // to the innermost of the two only, so saving does not
                        // also open a preview.
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.save_attachment(message, index, save_name.clone(), cx);
                        }))
                }))
        })
        .collect();

    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .px_4()
        .py_2p5()
        .border_b_1()
        .border_color(theme.border_subtle)
        .children(chips)
}

/// How far a download has got, on the chip that started it.
///
/// Determinate wherever it can be: the message's size was recorded by the sync
/// that listed it, and the transport counts what it reads, so this is a real
/// fraction rather than a spinner standing in for one. It falls back to a
/// sweep only before the first bytes land, or when the server never said how
/// big the message was.
fn download_bar(theme: &Theme, fraction: f32) -> AnyElement {
    let track =
        div().flex_shrink_0().w(px(46.)).h(px(3.)).rounded_full().overflow_hidden().bg(theme.border);

    match fraction > 0. {
        true => track
            .child(div().h_full().w(relative(fraction.clamp(0., 1.))).bg(theme.accent))
            .into_any_element(),
        false => track
            .child(div().h_full().w(relative(0.4)).bg(theme.accent))
            .into_any_element(),
    }
}

impl Workspace {
    /// A marker for a message being read as plain text.
    ///
    /// Only when the choice was real: showing "plain text" on a message that
    /// only ever had a plain body would be labelling the absence of an option.
    /// The most banners one message may be covered in.
    ///
    /// Three extensions each with something urgent to say is a reader with no
    /// message in it. Past this they are dropped rather than stacked, and the
    /// panel is where an extension says more.
    const MAX_BANNERS: usize = 3;

    /// What extensions want said about this message, above everything else.
    ///
    /// A map lookup against the decoration cache, exactly as a list row is: the
    /// reader must not be the one place that waits on a sandbox. `None` until
    /// an extension has been asked, which for a message you have just opened is
    /// very often the frame after.
    ///
    /// The banners the app raises itself — unsubscribe, remote images, the
    /// plain-text chip — come after these, because those are about the mail and
    /// these are about whether to read it at all.
    fn render_extension_banners(
        &self,
        message: peakmail_core::MessageId,
        theme: &Theme,
    ) -> Vec<AnyElement> {
        let Some(host) = &self.extensions else { return Vec::new() };
        let Some(decorations) = host.decoration(message) else { return Vec::new() };

        decorations
            .banners
            .iter()
            // Those go beside the subject: see `render_extension_tags`.
            .filter(|owned| !owned.banner.is_tags())
            .take(Self::MAX_BANNERS)
            .map(|owned| {
                crate::extension_ui::banner(&owned.banner, &owned.extension, theme)
                    .into_any_element()
            })
            .collect()
    }

    /// What extensions want said about this message in a word or two, drawn
    /// to the right of its subject: every banner that has no text.
    fn render_extension_tags(
        &self,
        message: peakmail_core::MessageId,
        theme: &Theme,
    ) -> Vec<AnyElement> {
        let Some(host) = &self.extensions else { return Vec::new() };
        let Some(decorations) = host.decoration(message) else { return Vec::new() };

        decorations
            .banners
            .iter()
            .filter(|owned| owned.banner.is_tags())
            .take(Self::MAX_BANNERS)
            .map(|owned| {
                crate::extension_ui::tags(&owned.banner, &owned.extension, theme)
                    .into_any_element()
            })
            .collect()
    }

    fn render_source_chip(
        &self,
        message: &OpenMessage,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if message.source != html::Source::Plain || !message.has_both_bodies() {
            return None;
        }

        Some(
            div()
                .flex()
                .mx_4()
                .mt_3()
                .child(
                    div()
                        .id("body-source")
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(theme.selected)
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_muted)
                        .hover(|s| s.text_color(theme.text))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dispatch_toggle_body_source(window, cx)
                        }))
                        .child(tr("Plain text \u{00b7} show formatted")),
                )
                .into_any_element(),
        )
    }

    /// The bar offering to load a message's remote images.
    ///
    /// Shown only when there is a decision to make: a message with no remote
    /// images, or one whose images are already loaded, gets nothing. The one
    /// exception is a sender the reader has said yes to for good — that gets
    /// a line, because a standing decision you cannot find is one you cannot
    /// undo.
    fn render_image_bar(
        &self,
        message: &OpenMessage,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let count = message.remote_images().len();
        if count == 0 {
            return None;
        }

        let domain = message.envelope.from.domain();

        if self.images.trusts(domain.as_deref()) {
            return Some(self.render_trusted_sender_bar(domain?, theme, cx));
        }
        if self.images.is_allowed(message.envelope.id, domain.as_deref()) {
            return None;
        }

        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap_2()
                .mx_4()
                .mb_1()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(theme.strip)
                .text_size(theme.small_text_size)
                .child(
                    div()
                        // A line of its own where the buttons do not fit
                        // beside it, and never wider than the bar: what does
                        // not fit is cut off on the left.
                        .flex_auto()
                        .basis(px(280.))
                        .min_w_0()
                        .text_color(theme.text_muted)
                        .child(trn(
                            count,
                            "{n} image was not loaded. Loading it tells the sender you opened this message.",
                            "{n} images were not loaded. Loading them tells the sender you opened this message.",
                        )),
                )
                // The standing answer first and the one-off second, in that
                // order because the quiet option is the one being offered as
                // an aside — the button on the right is what a press of
                // return would have hit in a dialog, and "just this once" is
                // the safe thing to land on.
                .children(domain.map(|domain| {
                    div()
                        .id("always-load-images")
                        .min_w_0()
                        .max_w_full()
                        .truncate()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .text_color(theme.text_muted)
                        .hover(|s| s.bg(theme.hover).text_color(theme.text)).pressed(|s| s.bg(theme.selected))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.always_load_images_from_sender(cx)
                        }))
                        .child(trf("Always for {domain}", &[("domain", &domain)]))
                }))
                .child(
                    div()
                        .id("load-images")
                        .flex_shrink_0()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(theme.primary)
                        .text_color(theme.on_primary)
                        .hover(|s| s.bg(theme.primary_hover))
                        .on_click(cx.listener(|this, _, _, cx| this.load_remote_images(cx)))
                        .child(tr("Just this once")),
                )
                .into_any_element(),
        )
    }

    /// The line shown on mail from a sender whose images always load.
    ///
    /// Deliberately quiet — it is not asking anything — but present on every
    /// such message, because "back out of it again" has to be findable where
    /// the decision shows its effect, not only in a settings pane the reader
    /// would have to remember to go looking for.
    fn render_trusted_sender_bar(
        &self,
        domain: String,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap_3()
            .mx_4()
            .mt_3()
            .px_3()
            .py_1p5()
            .text_size(theme.small_text_size)
            .child(div().text_color(theme.text_faint).child("\u{25A6}"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme.text_faint)
                    .child(trf("Images load for {domain}.", &[("domain", &domain)])),
            )
            .child(
                div()
                    .id("stop-loading-images")
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(theme.text_muted)
                    .hover(|s| s.bg(theme.hover).text_color(theme.text)).pressed(|s| s.bg(theme.selected))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.stop_loading_images_from_sender(cx)
                    }))
                    .child(tr("Stop")),
            )
            .into_any_element()
    }
}

/// A plain-text body as one text in the theme's colours, with its links.
pub(crate) fn plain_body_area(blocks: &[Block], theme: &Theme) -> AnyElement {
    let (text, colors, links) = plain_document(blocks, theme);

    // Cut wherever a colour or a link starts or stops, so that each piece is
    // one thing throughout.
    let mut cuts: Vec<usize> = colors
        .iter()
        .map(|(range, _)| range)
        .chain(links.iter().map(|(range, _)| range))
        .flat_map(|range| [range.start, range.end])
        .chain([0, text.len()])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();

    let pieces = cuts
        .windows(2)
        .map(|w| {
            let range = w[0]..w[1];
            let style = HighlightStyle {
                color: colors
                    .iter()
                    .find(|(c, _)| c.start <= range.start && range.end <= c.end)
                    .map(|(_, color)| *color),
                ..HighlightStyle::default()
            };
            (range, style)
        })
        .collect::<Vec<_>>();

    div()
        .w_full()
        // Columns made of spaces only stay columns in a monospace face. A
        // message without them is a letter, and reads better as one.
        .when(in_columns(&text), |s| s.font_family(theme.mono_font))
        .text_color(theme.text)
        .selectable()
        .child(rich_text(&text, &pieces, &links))
        .into_any_element()
}

/// Whether a plain text was laid out by hand, in columns: a tab, a run of
/// spaces inside a line, or the bars of a table.
fn in_columns(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        line.contains("   ") || line.contains('\t') || line.matches('|').count() > 1
    })
}

/// The message's own image parts as `data:` URLs, keyed by `Content-ID`, for
/// the documents that quote or show a message with its own pictures.
pub(crate) fn inline_data_urls(body: &peakmail_core::Body) -> std::collections::HashMap<String, String> {
    body.inline_images
        .iter()
        .map(|image| {
            (
                peakmail_core::normalize_content_id(&image.content_id),
                format!(
                    "data:{};base64,{}",
                    image.mime,
                    peakmail_net::encoding::base64(&image.bytes)
                ),
            )
        })
        .collect()
}

/// A plain-text message's blocks as one string, with the ranges to colour
/// and the ranges that are links.
///
/// Quote rails become `>` markers, which is what they were in the message
/// to begin with, and what a copied quote should still say.
fn plain_document(blocks: &[Block], theme: &Theme) -> PlainDocument {
    let mut text = String::new();
    let mut colors = Vec::new();
    let mut links = Vec::new();
    let mut previous: Option<&Block> = None;

    for block in blocks {
        let (prefix, spans, muted): (String, &[Span], bool) = match block {
            Block::Paragraph(spans) | Block::Heading { spans, .. } => (String::new(), spans, false),
            Block::Quote { depth, spans } => ("> ".repeat(*depth as usize), spans, true),
            Block::ListItem { depth, ordered, index, spans } => {
                let marker = if *ordered { format!("{index}.") } else { "\u{2022}".into() };
                (format!("{}{marker} ", "  ".repeat(*depth as usize)), spans, false)
            }
            Block::Rule => ("-- ".into(), &[][..], true),
            Block::Code(_) | Block::Table(_) | Block::Image(_) => continue,
        };

        if let Some(previous) = previous {
            // A list reads as a list with its items on consecutive lines;
            // anything else is a paragraph and gets a blank line.
            let both_items =
                matches!(previous, Block::ListItem { .. }) && matches!(block, Block::ListItem { .. });
            text.push_str(if both_items { "\n" } else { "\n\n" });
        }
        previous = Some(block);

        let start = text.len();
        text.push_str(&prefix);
        for span in spans {
            let from = text.len();
            match block {
                // Every line of a quote says it is one.
                Block::Quote { .. } => text.push_str(&span.text.replace('\n', &format!("\n{prefix}"))),
                _ => text.push_str(&span.text),
            }
            if let Some(url) = &span.link {
                links.push((from..text.len(), url.clone()));
                colors.push((from..text.len(), theme.accent));
            }
        }
        if muted && text.len() > start {
            colors.push((start..text.len(), theme.text_muted));
        }
    }

    (text, colors, links)
}

type PlainDocument = (String, Vec<(Range<usize>, Hsla)>, Vec<(Range<usize>, String)>);

/// Whether a whole block asked for a monospace face.
///
/// Per block rather than per span because a text run carries weight, colour
/// and slant but not a family — one family per element. Mail that
/// sets monospace usually sets it on everything (a status page, a log line, a
/// service name), so the block is the useful granularity and a mixed block
/// stays in the reading font rather than switching mid-sentence.
fn all_mono(spans: &[Span]) -> bool {
    !spans.is_empty() && spans.iter().all(|span| span.style.mono || span.text.trim().is_empty())
}

/// What a block needs to draw an image: what arrived with the message, what
/// has been fetched, and whether fetching was permitted at all.
pub(crate) struct BlockImages<'a> {
    pub embedded: &'a Embedded,
    pub store: &'a ImageStore,
    pub allowed: bool,
    /// What opens a picture the message carries, when it is pressed.
    pub viewer: PictureOpener<'a>,
}

/// Finds a picture drawn in the text among the message's files, which is what
/// shows it large and saves it. It is on no chip: see `Body::files`.
pub(crate) struct PictureOpener<'a> {
    pub message: MessageId,
    pub files: &'a [peakmail_core::Attachment],
    pub workspace: crate::ui::WeakEntity<Workspace>,
}

impl PictureOpener<'_> {
    fn file_of(&self, source: &html::ImageSource) -> Option<(usize, String)> {
        let html::ImageSource::Cid(id) = source else { return None };
        let wanted = peakmail_core::normalize_content_id(id);
        self.files
            .iter()
            .enumerate()
            .find(|(_, file)| {
                file.content_id.as_deref().is_some_and(|id| peakmail_core::normalize_content_id(id) == wanted)
            })
            .map(|(index, file)| (index, file.name.clone()))
    }

    /// What a press on a picture that came with the letter does.
    pub fn press(&self, source: &html::ImageSource) -> Option<Rc<dyn Fn()>> {
        let (index, name) = self.file_of(source)?;
        let (message, workspace) = (self.message, self.workspace.clone());
        Some(Rc::new(move || {
            let (workspace, name) = (workspace.clone(), name.clone());
            crate::ui::with_app_soon(move |app| {
                workspace.update(app, |this, cx| this.preview_attachment(message, index, name, cx)).ok();
            });
        }))
    }

    /// Makes `element` open the picture in it. One that links somewhere goes
    /// there instead, which is what its sender made it for.
    fn opens(&self, element: Stateful<Div>, image: &html::Image) -> Stateful<Div> {
        let file = self.file_of(&image.source).filter(|_| image.link.is_none());
        let Some((index, name)) = file else { return element };
        let (message, workspace) = (self.message, self.workspace.clone());
        element.cursor_pointer().tooltip(tr("View or save this picture")).on_click(move |_, _, cx| {
            workspace.update(cx, |this, cx| this.preview_attachment(message, index, name.clone(), cx)).ok();
        })
    }
}

/// Renders one parsed block.
fn render_block(
    index: usize,
    block: &Block,
    theme: &Theme,
    images: &BlockImages<'_>,
) -> Option<AnyElement> {
    Some(match block {
        Block::Image(image) => return render_image(index, image, theme, images),
        Block::Table(table) => render_table(index, table, theme),

        Block::Rule => div()
            .h(px(1.))
            .my_2()
            .w(px(120.))
            .bg(theme.border)
            .into_any_element(),

        Block::Code(code) => div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(theme.panel)
            .border_1()
            .border_color(theme.border_subtle)
            .font_family(theme.mono_font)
            .text_size(px(12.))
            .text_color(theme.text)
            .child(SharedString::from(code.clone()))
            .into_any_element(),

        Block::Heading { level, spans } => {
            let size = match level {
                1 => 18.,
                2 => 16.,
                3 => 15.,
                _ => 14.,
            };
            div()
                .mt_2()
                .text_size(px(size))
                .line_height(px(size + 8.))
                .font_weight(FontWeight::SEMIBOLD)
                .when(all_mono(spans), |s| s.font_family(theme.mono_font))
                .child(styled_spans(spans, theme, theme.text))
                .into_any_element()
        }

        Block::Quote { depth, spans } => {
            // One rail per level of nesting, so a deep quote is visibly deep
            // without indenting the text off the pane.
            let rails = (*depth).min(4);
            let mut element = div()
                .flex()
                .gap_2()
                .text_color(theme.text_muted);

            for _ in 0..rails {
                element = element
                    .child(div().w(px(2.)).flex_shrink_0().rounded_full().bg(theme.border));
            }

            element
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(all_mono(spans), |s| s.font_family(theme.mono_font))
                        .child(styled_spans(spans, theme, theme.text_muted)),
                )
                .into_any_element()
        }

        Block::ListItem { depth, ordered, index: number, spans } => {
            let marker = if *ordered {
                format!("{number}.")
            } else {
                "\u{2022}".to_string()
            };

            div()
                .flex()
                .gap_2()
                .pl(px(*depth as f32 * 16.))
                .child(
                    div()
                        .w(px(16.))
                        .flex_shrink_0()
                        .text_color(theme.text_faint)
                        .child(marker),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(all_mono(spans), |s| s.font_family(theme.mono_font))
                        .child(styled_spans(spans, theme, theme.text)),
                )
                .into_any_element()
        }

        Block::Paragraph(spans) => div()
            .when(all_mono(spans), |s| s.font_family(theme.mono_font))
            .child(styled_spans(spans, theme, theme.text))
            .into_any_element(),
    })
}

/// Draws an image, or the honest placeholder for one that is not there.
///
/// A remote image before consent is a box with its alt text, not a gap: the
/// reader should be able to see that something was withheld and roughly what
/// it was.
fn render_image(
    index: usize,
    image: &html::Image,
    theme: &Theme,
    images: &BlockImages<'_>,
) -> Option<AnyElement> {
    // The sender's declared size is a hint, not an instruction: it is often
    // the intrinsic pixel size of a 2x asset, and always unconstrained by this
    // window. Cap it at the column width and let the aspect ratio follow.
    let width = image.width.map(|w| px((w as f32).min(MAX_IMAGE_WIDTH)));

    let ready = match &image.source {
        html::ImageSource::Remote(url) => match images.store.remote(url) {
            Some(Remote::Ready(image)) => Some(image.clone()),
            _ => None,
        },
        source => Embedded::key(source)
            .and_then(|key| images.embedded.get(&key))
            .cloned(),
    };

    if let Some(ready) = ready {
        return Some(
            // The link is on a box as wide as the picture, not the column.
            div()
                .flex()
                .my_1()
                .child(
                    images.viewer.opens(linked(div().id(("image", index)).flex_shrink().min_w_0(), image), image).child(
                        crate::ui::img(ready.source())
                            .max_w_full()
                            .when_some(width, |element, width| element.w(width)),
                    ),
                )
                .into_any_element(),
        );
    }

    let (glyph, note, color) = match &image.source {
        html::ImageSource::Remote(url) => match images.store.remote(url) {
            Some(Remote::Loading) => ("\u{25CC}", tr("Loading\u{2026}").to_string(), theme.text_faint),
            Some(Remote::Failed(why)) => ("\u{26A0}", why.clone(), theme.yellow),
            None if !images.allowed => {
                // Blocked, and the bar above already says how many. A named
                // image is worth a line; an unnamed one is a spacer or a
                // slice of a sliced banner, and a column of forty identical
                // boxes is worse than the gap they would leave.
                if image.alt.trim().is_empty() {
                    return None;
                }
                ("\u{25A7}", String::new(), theme.text_faint)
            }
            Some(Remote::Ready(_)) | None => {
                ("\u{25CC}", tr("Loading\u{2026}").to_string(), theme.text_faint)
            }
        },
        // Referenced but absent: the part did not arrive, or was too large to
        // keep. Saying so beats a blank space.
        _ => ("\u{26A0}", tr("Image not available").to_string(), theme.text_faint),
    };

    let label = match image.alt.trim() {
        "" => note,
        alt => alt.to_string(),
    };
    if label.is_empty() {
        return None;
    }

    // A row, so the placeholder is as wide as it needs to be rather than as
    // wide as the reader.
    Some(
        div()
        .flex()
        .my_1()
        .child(
            linked(div().id(("image-placeholder", index)), image)
                .flex()
                .items_center()
                .gap_2()
                // Room for a sentence: until the pictures are loaded, what they
                // say they show is all there is to read of them.
                .max_w(px(MAX_IMAGE_WIDTH))
                .flex_shrink()
                .px_2p5()
                .py_1()
                .rounded_md()
                .border_1()
                .border_dashed()
                .border_color(theme.border)
                .text_size(theme.small_text_size)
                .text_color(color)
                .child(div().flex_shrink_0().child(glyph))
                .child(
                    div()
                        .flex_shrink()
                        .min_w_0()
                        .overflow_hidden()
                        .line_clamp(3)
                        .child(SharedString::from(label)),
                ),
        )
        .into_any_element(),
    )
}

/// The widest an image is allowed to draw, matching the text column.
const MAX_IMAGE_WIDTH: f32 = 700.;

/// Makes `element` open what the picture in it links to, and say where that
/// is while the pointer rests on it.
fn linked(element: Stateful<Div>, image: &html::Image) -> Stateful<Div> {
    match image.link.clone() {
        Some(url) => element
            .cursor_pointer()
            // A newsletter's are mostly tracking after the first line of it.
            .tooltip(SharedString::from(url.chars().take(120).collect::<String>()))
            .on_click(move |_, _, _| crate::links::open(&url)),
        None => element,
    }
}

/// Draws a data table as an aligned grid.
///
/// Columns share the width evenly rather than being measured: measuring means
/// laying the text out twice, and an even split reads correctly for the
/// receipts and summaries that reach this path.
fn render_table(_index: usize, table: &html::Table, theme: &Theme) -> AnyElement {
    let columns = table.columns().max(1);

    let row = |key: usize, cells: &[html::Cell], header: bool| {
        let mut children: Vec<AnyElement> = Vec::with_capacity(columns);
        for column in 0..columns {
            let spans = cells.get(column).map(Vec::as_slice).unwrap_or_default();
            children.push(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    // The first column is the label; the rest are usually
                    // figures, and figures read better against the number
                    // beside them when they hug the same edge.
                    .when(column > 0, |s| s.text_right())
                    .when(all_mono(spans), |s| s.font_family(theme.mono_font))
                    .child(styled_spans(
                        spans,
                        theme,
                        if header { theme.text } else { theme.text_muted },
                    ))
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .items_start()
            .when(header, |s| {
                s.font_weight(FontWeight::MEDIUM).border_b_1().border_color(theme.border)
            })
            .when(!header && key > 0, |s| {
                s.border_t_1().border_color(theme.border_subtle)
            })
            .children(children)
    };

    div()
        .my_1()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .overflow_hidden()
        .text_size(theme.small_text_size)
        .children((!table.headers.is_empty()).then(|| row(0, &table.headers, true)))
        .children(
            table
                .rows
                .iter()
                .enumerate()
                .map(|(ix, cells)| row(ix + 1, cells, false)),
        )
        .into_any_element()
}

/// How one run of text within a block differs from the block around it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct HighlightStyle {
    color: Option<Hsla>,
    font_weight: Option<FontWeight>,
    italic: bool,
    background_color: Option<Hsla>,
    underline: bool,
    strikethrough: bool,
}

/// The text of a run of spans, its highlight ranges, and its link ranges.
///
/// Split out from the element it becomes so the ranges can be checked without
/// a window: the string is sliced by them, so two that overlap or one that
/// lands mid-character is a panic rather than a visual glitch — which is
/// exactly what a badge that stopped short of the space after it caused.
type Runs = (String, Vec<(Range<usize>, HighlightStyle)>, Vec<(Range<usize>, String)>);

fn runs_for(spans: &[Span], theme: &Theme, default_color: Hsla) -> Runs {
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut links: Vec<(Range<usize>, String)> = Vec::new();

    for span in spans {
        let start = text.len();
        text.push_str(&span.text);
        let range = start..text.len();
        if range.is_empty() {
            continue;
        }

        let is_link = span.link.is_some();

        // A fill the sender drew behind words is a badge, blended into this
        // window rather than punched through it.
        let background = span
            .style
            .background
            .map(|fill| theme::fill(fill, theme.background))
            .or_else(|| span.style.code.then_some(theme.panel));

        // Text and fill were chosen together, so a coloured span sitting on a
        // fill is measured against that fill and not against the page.
        let surface = background.unwrap_or(theme.background);
        let color = match span.style.color {
            Some(color) if background.is_some() => theme::readable_on_fill(color, surface),
            Some(color) => theme::readable(color, surface),
            None if is_link => theme.link,
            // A fill of their own but no colour to go on it: the theme's text
            // may be invisible against it.
            None if background.is_some() => theme::on_fill(surface),
            None => default_color,
        };

        let style = HighlightStyle {
            color: Some(color),
            font_weight: span.style.bold.then_some(FontWeight::BOLD),
            italic: span.style.italic,
            background_color: background,
            // A link with a fill behind it is a button, and buttons are not
            // underlined.
            underline: span.style.underline || (is_link && background.is_none()),
            strikethrough: span.style.strike,
        };

        // A fill is painted behind the words and not behind the space that
        // follows them, so two buttons in a row do not merge into one pill.
        // The span is cut into up to three ranges rather than layered, because
        // these are consumed as a sequence and an overlapping pair produces
        // runs that slice the string in the wrong places.
        let bare = HighlightStyle { background_color: None, ..style };
        let words = match background.is_some() {
            true => {
                let leading = span.text.len() - span.text.trim_start().len();
                let trailing = span.text.len() - span.text.trim_end().len();
                (start + leading)..(range.end - trailing)
            }
            false => range.clone(),
        };

        if words.is_empty() || words == range {
            highlights.push((range.clone(), style));
        } else {
            if start < words.start {
                highlights.push((start..words.start, bare));
            }
            highlights.push((words.clone(), style));
            if words.end < range.end {
                highlights.push((words.end..range.end, bare));
            }
        }

        if let Some(url) = span.link.clone() {
            links.push((range, url));
        }
    }

    (text, highlights, links)
}

/// Turns a block's spans into one wrapped, styled, link-clickable text.
///
/// One text with its runs as spans of it, so that it is shaped and wrapped as
/// one unit: a bold word mid-sentence does not force a line break the way
/// separate elements would.
fn styled_spans(spans: &[Span], theme: &Theme, default_color: Hsla) -> AnyElement {
    let (text, highlights, links) = runs_for(spans, theme, default_color);

    if text.is_empty() {
        return div().into_any_element();
    }
    rich_text(&text, &highlights, &links)
}

/// `text` with each of `pieces` styled, and the pieces inside a link opening
/// it.
fn rich_text(
    text: &str,
    pieces: &[(Range<usize>, HighlightStyle)],
    links: &[(Range<usize>, String)],
) -> AnyElement {
    let mut block = element::text(SharedString::default());
    for (range, style) in pieces {
        let mut run = element::text(SharedString::from(text[range.clone()].to_owned()));
        if let Some(color) = style.color {
            run = run.text_color(color);
        }
        if let Some(weight) = style.font_weight {
            run = run.font_weight(weight);
        }
        if let Some(fill) = style.background_color {
            run = run.bg(fill);
        }
        if style.italic {
            run = run.italic();
        }
        if style.underline {
            run = run.underline();
        }
        if style.strikethrough {
            run = run.line_through();
        }
        if let Some((_, url)) =
            links.iter().find(|(link, _)| link.start <= range.start && range.end <= link.end)
        {
            // Handing the address to the browser is the safe default: this
            // renderer deliberately has no way to execute what it is given.
            let url = url.clone();
            run = run
                .cursor_pointer()
                .on_press(move |_: &element::PressEvent| crate::links::open(&url));
        }
        block = block.child(run);
    }
    block.into_element()
}

#[cfg(test)]
mod tests {
    use peakmail_core::html::{Rgba, Span, SpanStyle};

    use super::{in_columns, runs_for};
    use crate::theme::{Theme, ThemeId};

    #[test]
    fn only_a_text_in_columns_is_set_in_a_monospace_face() {
        assert!(!in_columns("Hi Wes,\n\n  Two weeks.  It works.\n> as you said"));
        assert!(in_columns("name      size\nreport    12 KB"));
        assert!(in_columns("| a | b |"));
    }

    fn span(text: &str, style: SpanStyle) -> Span {
        Span { text: text.into(), style, link: None }
    }

    fn badge() -> SpanStyle {
        SpanStyle {
            background: Some(Rgba { r: 0x2e, g: 0xb6, b: 0x7d, a: 255 }),
            color: Some(Rgba { r: 0xff, g: 0xff, b: 0xff, a: 255 }),
            bold: true,
            ..SpanStyle::default()
        }
    }

    /// The string is sliced by these ranges when it is drawn, so a pair that
    /// overlaps or a boundary inside a character is a panic rather than a
    /// visual glitch. This is the check that a badge
    /// stopping short of the space after it once failed.
    fn check(spans: &[Span]) -> String {
        let theme = Theme::new(ThemeId::Dark);
        let (text, highlights, links) = runs_for(spans, &theme, theme.text);

        let mut previous_end = 0usize;
        for (range, _) in &highlights {
            assert!(range.start >= previous_end, "{range:?} overlaps the run before it");
            assert!(range.start <= range.end && range.end <= text.len(), "{range:?} is out of bounds");
            assert!(text.is_char_boundary(range.start), "{range:?} starts inside a character");
            assert!(text.is_char_boundary(range.end), "{range:?} ends inside a character");
            previous_end = range.end;
        }
        for (range, _) in &links {
            assert!(text.is_char_boundary(range.start) && text.is_char_boundary(range.end));
        }
        text
    }

    #[test]
    fn a_badge_beside_a_multibyte_character_keeps_its_boundaries() {
        // `↑` is three bytes, and it is what every stat in a status email is
        // written with. A range landing inside it aborts the process.
        let text = check(&[
            span("Open in Maple ", badge()),
            span("→", SpanStyle::default()),
            span(" 171.4K ↑ 89.1%", badge()),
        ]);
        assert_eq!(text, "Open in Maple → 171.4K ↑ 89.1%");
    }

    #[test]
    fn a_span_that_is_only_whitespace_is_still_one_run() {
        check(&[span("  ", badge()), span("\u{a0}", badge()), span("x", badge())]);
    }

    #[test]
    fn an_ordinary_run_of_spans_is_left_whole() {
        let theme = Theme::new(ThemeId::Dark);
        let spans = [span("plain ", SpanStyle::default()), span("bold", SpanStyle { bold: true, ..Default::default() })];
        let (_, highlights, _) = runs_for(&spans, &theme, theme.text);
        assert_eq!(highlights.len(), 2, "a span with no fill should not be cut up");
    }

    #[test]
    fn a_badge_paints_the_words_and_not_the_space_after_them() {
        let theme = Theme::new(ThemeId::Dark);
        let spans = [span("Resolved ", badge())];
        let (text, highlights, _) = runs_for(&spans, &theme, theme.text);

        assert_eq!(highlights.len(), 2);
        assert_eq!(&text[highlights[0].0.clone()], "Resolved");
        assert!(highlights[0].1.background_color.is_some());
        assert_eq!(&text[highlights[1].0.clone()], " ");
        assert!(highlights[1].1.background_color.is_none(), "the trailing space kept the fill");
    }
}
