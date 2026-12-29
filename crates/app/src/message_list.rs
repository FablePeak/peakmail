//! The message list.
//!
//! This is where the performance claim is either true or it isn't. The list is
//! virtual: only the rows on screen exist, so whether the mailbox holds forty
//! messages or four hundred thousand, the same twenty-odd rows are built.
//!
//! The consequence for this file is a rule: nothing in a row may cost more
//! than a few string operations. No allocation of the full list, no scans, no
//! database access. Everything a row draws is already sitting in the
//! `Envelope` the store handed us — and the heading a row carries is worked
//! out from that message and the one above it.

use crate::ui::prelude::*;
use crate::ui::{
    AnyElement, App, ClickEvent, Context, Div, FontWeight, Hsla, ListHandle, MouseButton,
    MouseDownEvent, SharedString, StyleRefinement, WeakEntity, Window, boxed_words, div, px, region, svg,
    virtual_list_by_key,
};
use crate::ui::{Picture, pane, panes};
use nsh_core::element::{ParentElement as _, dynamic};
use peakmail_core::{Envelope, InboxTab, MailboxRole, MessageId};
use peakmail_store::search::Marks;

use crate::{
    clock::{local_offset, now_seconds},
    dates,
    folds::heading,
    i18n::{grouped, tr, trf, trn},
    settings::{Column, Columns, Density, Preview},
    theme::{Theme, ThemeAccess, tokens},
    workspace::Workspace,
};

/// The list header can change independently of its cells. NSH compares
/// these inputs on a pane refresh. Cursor-only changes use touch_rows.
#[derive(PartialEq)]
struct RowInputs {
    revision: u64,
    logos: u64,
    selected: usize,
    focused: bool,
    width: f32,
    appearance: crate::settings::MessageList,
    theme: crate::theme::ThemeId,
    vietnamese: bool,
    day: i64,
}

// Re-supplying even an unchanged NSH list remakes all of its live cells.
// Give it its own component so a header or toolbar redraw never reaches it.
pub(crate) struct MountedList {
    inputs: RowInputs,
    background: crate::ui::Hsla,
    list: Option<crate::ui::VirtualList>,
}

impl PartialEq for MountedList {
    fn eq(&self, other: &Self) -> bool {
        self.inputs == other.inputs
    }
}

/// The things every visible row needs that are the same for all of them.
struct RowContext<'a> {
    now: i64,
    list_focused: bool,
    theme: &'a Theme,
}

/// Width available to a detail row's text column: the pane, less its border,
/// the row's padding, the unread bar and the avatar with its gap.
fn detail_text_width(list_width: f32) -> f32 {
    (list_width - 1. - ROW_LEFT - ROW_RIGHT - tokens::AVATAR - ROW_GAP).max(40.)
}

/// The room around a detail row's avatar and text, and between them. The
/// list's header and its date headings keep to the same two columns.
const ROW_LEFT: f32 = 24.;
const ROW_RIGHT: f32 = 20.;
const ROW_GAP: f32 = 12.;

/// Whether a press that far into a detail row is on its avatar.
fn on_tick(across: f32) -> bool {
    (ROW_LEFT..ROW_LEFT + tokens::AVATAR).contains(&across)
}

/// The column the avatars are in, for what lines up with them.
fn lead() -> Div {
    div().flex().flex_shrink_0().items_center().justify_center().w(px(tokens::AVATAR))
}

/// A box to tick a message in, or all of them.
fn tick_box(on: bool, fill: Hsla, ink: Hsla, line: Hsla) -> Div {
    div()
        .size(px(17.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(if on { fill } else { line })
        .when(on, |s| {
            s.bg(fill).child(svg().path(crate::icons::CHECK).size(px(12.)).text_color(ink))
        })
}

/// Width a slim row has to lay columns out in: the pane, less its border and
/// the row's horizontal padding.
fn slim_row_width(list_width: f32) -> f32 {
    (list_width - 1. - 24.).max(40.)
}

/// Gap between slim columns, matching the row's `gap_2p5`.
const SLIM_GAP: f32 = 10.;

/// The height of a date heading over the first row under it.
const HEADING_HEIGHT: f32 = 32.;

/// A tab's mark and name.
fn tab_face(tab: InboxTab) -> (&'static str, &'static str) {
    match tab {
        InboxTab::Primary => (crate::icons::FOLDER_INBOX, tr("Primary")),
        InboxTab::Promotions => (crate::icons::TAB_PROMOTIONS, tr("Promotions")),
        InboxTab::Social => (crate::icons::PEOPLE, tr("Social")),
        // Not `tr`, which has the word for updates of the app.
        InboxTab::Updates if crate::i18n::is_vietnamese() => {
            (crate::icons::TAB_UPDATES, "Nội dung cập nhật")
        }
        InboxTab::Updates => (crate::icons::TAB_UPDATES, "Updates"),
        InboxTab::Forums => (crate::icons::TAB_FORUMS, tr("Forums")),
    }
}

/// How much the tabs of an inbox have room to say.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TabRoom {
    /// The name and the count of every one.
    Names,
    /// The name of the open one, and the counts of all.
    Counts,
    /// The open one's name and count, and whether the others have any unread.
    Marks,
}

/// The count of a tab that is not open, no wider than it takes to say that
/// there are many.
fn short_count(unread: usize) -> String {
    match unread {
        0..100 => unread.to_string(),
        _ => "99+".to_owned(),
    }
}

/// What fits in a list this wide, going by how wide letters usually are.
///
/// The same whichever tab is open, or the counts would come and go on the way
/// from one to the next.
fn tab_room(list_width: f32, names: [&str; 5], unread: [usize; 5]) -> TabRoom {
    /// A letter of a name in bold, and of a count.
    const LETTER: f32 = 7.2;
    const DIGIT: f32 = 6.8;
    /// What is left to see of a name that is cut short.
    const CUT_NAME: f32 = 56.;
    const MARK: f32 = 16.;

    let counted = |unread: usize, count: String| match unread {
        0 => 0.,
        _ => TAB_GAP + count.chars().count() as f32 * DIGIT,
    };
    // The bar's own padding, less what the first and last tab have of theirs.
    let room = |pad: f32| list_width - 1. - (ROW_LEFT - pad) - (ROW_RIGHT - 8.);

    let named: f32 = names
        .iter()
        .zip(unread)
        .map(|(name, n)| {
            2. * TAB_PAD_NAMED + MARK + TAB_GAP + name.chars().count() as f32 * LETTER + counted(n, grouped(n))
        })
        .sum();
    if named <= room(TAB_PAD_NAMED) {
        return TabRoom::Names;
    }
    let closed = unread.map(|n| 2. * TAB_PAD + MARK + counted(n, short_count(n)));
    let opened = unread.map(|n| 2. * TAB_PAD + MARK + TAB_GAP + CUT_NAME + counted(n, grouped(n)));
    let extra = opened.iter().zip(&closed).map(|(open, closed)| open - closed).fold(0., f32::max);
    match closed.iter().sum::<f32>() + extra <= room(TAB_PAD) {
        true => TabRoom::Counts,
        false => TabRoom::Marks,
    }
}

/// The room at either side of a tab, with all their names and without, and
/// between what is in it.
const TAB_PAD_NAMED: f32 = 8.;
const TAB_PAD: f32 = 6.;
const TAB_GAP: f32 = 6.;

/// The bar over the list, with its filters.
const HEADER_HEIGHT: f32 = 40.;

/// What follows the pointer while something is dragged: what it is.
pub(crate) fn drag_pill(label: &SharedString, theme: &Theme) -> Div {
    crate::ui::div()
        .px_3()
        .py_1p5()
        .rounded(px(tokens::PANE_RADIUS))
        .bg(theme.primary)
        .text_color(theme.on_primary)
        .text_size(theme.small_text_size)
        .shadow(theme.menu_shadow())
        .child(label.clone())
}

/// Constrains an element to a single ellipsized line.
fn one_line(element: crate::ui::Div) -> crate::ui::Div {
    element.min_w_0().truncate()
}

/// A text with the parts a search looked for on a background, in a box of a
/// size known beforehand like [`boxed_words`]. That is what it is without any.
fn marked_words(
    text: impl Into<SharedString>,
    spans: impl FnOnce(&str) -> Vec<std::ops::Range<usize>>,
    width: nsh_core::geometry::Points,
    lines: u32,
    theme: &Theme,
) -> nsh_core::element::Text {
    let text: SharedString = text.into();
    let spans = spans(&text);
    if spans.is_empty() {
        return boxed_words(text, width, lines);
    }
    with_marks(boxed_words("", width, lines), &text, spans, theme)
}

/// Puts a text into `words` in pieces, those of `spans` on a background.
pub(crate) fn with_marks(
    mut words: nsh_core::element::Text,
    text: &str,
    spans: Vec<std::ops::Range<usize>>,
    theme: &Theme,
) -> nsh_core::element::Text {
    let piece = |part: &str| nsh_core::element::text(SharedString::from(part.to_owned()));
    let mut at = 0;
    for span in spans {
        if at < span.start {
            words = words.child(piece(&text[at..span.start]));
        }
        words = words.child(piece(&text[span.clone()]).bg(theme.accent_muted));
        at = span.end;
    }
    if at < text.len() {
        words = words.child(piece(&text[at..]));
    }
    words
}

/// One or two letters to stand for a sender: the first of the first word and
/// of the last.
fn initials(name: &str) -> String {
    let mut words = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    let first = words.next().and_then(|w| w.chars().next());
    let last = words.last().and_then(|w| w.chars().next());
    first.into_iter().chain(last).flat_map(char::to_uppercase).collect()
}

impl Workspace {
    /// Mount once. Toolbar, empty state and footer update independently of
    /// the recycling pool. A fresh NSH list would rebind every live cell.
    pub(crate) fn render_message_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        let inputs = self.row_inputs;
        let hovered = self.hovered_row;
        let header = pane(self, window, cx, panes::LIST, Self::list_pane);
        div()
            .flex()
            .flex_col()
            .w(move || px(inputs.with(|v| v.as_ref().unwrap().inputs.width)))
            .flex_shrink_0()
            .h_full()
            .overflow_hidden()
            .rounded(px(tokens::PANE_RADIUS))
            .bg(move || inputs.with(|v| v.as_ref().unwrap().background))
            .child(header)
            .child(
                div()
                    .key_context("MessageList")
                    .track_focus(&self.list_focus)
                    .on_mouse_down(
                        crate::ui::MouseButton::Left,
                        cx.listener(|this, _, window, _| window.focus(&this.list_focus)),
                    )
                    // A row made again under the pointer is never told that the
                    // pointer left, and opening a message makes the rows again.
                    // This outlives them, so it hears of it for them.
                    .on_hover(move |over| {
                        if !over && hovered.get_untracked().is_some() {
                            hovered.set(None);
                        }
                    })
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(dynamic(move || inputs.with(|v| v.as_ref()?.list.clone())))
                    .child(pane(self, window, cx, panes::LIST, Self::list_footer_pane)),
            )
    }

    fn list_footer_pane(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        if self.showing_drafts() {
            return vec![self.render_drafts(&theme, cx)];
        }
        let mut parts = Vec::new();
        if self.envelopes.is_empty() {
            parts.push(self.render_empty_state(&theme).into_any_element());
        }
        if let Some(older) = self.render_load_older(&theme, cx) {
            parts.push(older.into_any_element());
        }
        parts
    }

    pub(crate) fn list_header_pane(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let count = self.envelopes.len();
        let now = now_seconds();
        let state = RowInputs {
            revision: self.row_revision,
            logos: self.logos.revision,
            selected: self.selected,
            focused: self.list_focus.is_focused(&Window::drawing()),
            width: self.list_width(),
            appearance: self.settings.messages.clone(),
            theme: theme.id,
            vietnamese: crate::i18n::is_vietnamese(),
            day: (now + local_offset(now)).div_euclid(86_400),
        };
        if !self.row_inputs.with_untracked(|old| old.as_ref().is_some_and(|m| m.inputs == state)) {
            let folds = self.folds();
            let keys = self.envelopes.key_at();
            let shown = folds.shown(count);
            let list = (count > 0).then(|| {
                let workspace = cx.weak_entity();
                let handle: ListHandle = self.list_scroll.clone();
                virtual_list_by_key(
                    &handle,
                    shown,
                    move |row| keys(folds.message(row)),
                    f32::from(self.settings.messages.row_height()),
                    move |index, app: &mut App, defer| {
                        let Some(workspace) = workspace.upgrade() else {
                            return div().into_any_element();
                        };
                        workspace.update(app, |this, cx| {
                            let index = this.folds().message(index);
                            this.render_row_at(index, cx, defer)
                        })
                    },
                )
                .independent()
                .flex_1()
                .min_h_0()
            });
            self.row_inputs.set(Some(MountedList {
                inputs: state,
                background: theme.background,
                list,
            }));
        }
        if self.showing_drafts() {
            return vec![self.render_drafts_header(&theme)];
        }
        let mut parts: Vec<AnyElement> = self.render_inbox_tabs(&theme, cx).into_iter().collect();
        parts.push(self.render_list_header(&theme, cx).into_any_element());
        parts.extend(self.render_label_bar(&theme, cx));
        parts.extend(self.render_follow_ups(&theme, cx));
        parts
    }

    /// The foot of the list: how much of this folder is here, and a way to
    /// fetch more.
    ///
    /// Only for a single folder, and only when the server said it holds more
    /// than the local copy does. Both halves matter: "2,000 messages" with no
    /// context reads as "that is all your mail", which for a first sync of a
    /// decade-old archive is untrue in the most alarming direction.
    fn render_load_older(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl crate::ui::ViewChild + nsh_core::element::IntoElement> {
        let mailbox = self.open_mailbox()?;
        let missing = mailbox.not_downloaded()?;
        let here = mailbox.total;
        // A sync fills the folder on its own now. While one is running the
        // button would be an invitation to do what is already happening, so
        // the row is a progress line instead.
        let filling = self.syncing || self.backfilling;

        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(theme.border_subtle)
                .text_size(theme.small_text_size)
                .child(div().flex_1().min_w_0().truncate().text_color(theme.text_faint).child(
                    SharedString::from(trf(
                        "{here} of {total} here",
                        &[
                            ("here", &grouped(here as usize)),
                            ("total", &grouped((here + missing) as usize)),
                        ],
                    )),
                ))
                .child(
                    div()
                        .id("load-older")
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .when(!filling, |s| {
                            s.cursor_pointer()
                                .text_color(theme.accent)
                                .hover(|s| s.bg(theme.hover))
                                .on_click(cx.listener(|this, _, _, cx| this.load_older(cx)))
                        })
                        .when(filling, |s| s.text_color(theme.text_faint))
                        .child(match filling {
                            true => tr("Downloading\u{2026}").to_string(),
                            false => {
                                trn(missing.min(1_000) as usize, "Load {n} older", "Load {n} older")
                            }
                        }),
                ),
        )
    }

    /// The tabs of an inbox that has them, with what is unread in each.
    ///
    /// All of them with their names where the list is wide enough, else only
    /// the open one, and the others by their marks. See [`TabRoom`].
    fn render_inbox_tabs(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.open_tab()?;
        let counts = self.tab_counts()?;
        let unread = counts.map(|count| count.unread_threads as usize);
        let room = tab_room(self.list_width(), InboxTab::ALL.map(|tab| tab_face(tab).1), unread);
        let named = room == TabRoom::Names;
        let pad = if named { TAB_PAD_NAMED } else { TAB_PAD };
        let tabs = InboxTab::ALL.map(|tab| {
            let on = tab == open;
            let unread = unread[tab.index()];
            let (icon, name) = tab_face(tab);
            let said = match unread {
                0 => name.to_owned(),
                n => format!("{name} \u{b7} {}", trn(n, "{n} unread", "{n} unread")),
            };
            div()
                .id(("inbox-tab", tab.index()))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(TAB_GAP))
                .h_full()
                .px(px(pad))
                // The open one gives way, by cutting its name short, and
                // never by running into its neighbours.
                .when(on, |s| s.flex_shrink_1().min_w_0().overflow_hidden())
                .when(!on, |s| s.flex_shrink_0())
                .relative()
                .cursor_pointer()
                .text_color(if on { theme.text } else { theme.text_muted })
                .when(on, |s| s.font_weight(FontWeight::SEMIBOLD))
                .hover(|s| s.text_color(theme.text))
                .tooltip(said)
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.list_focus);
                    this.set_tab(tab, cx)
                }))
                .child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .size(px(16.))
                        .child(
                            svg()
                                .path(icon)
                                .size(px(16.))
                                .text_color(if on { theme.accent } else { theme.text_muted }),
                        )
                        .children((!on && unread > 0 && room == TabRoom::Marks).then(|| {
                            div()
                                .absolute()
                                .top(px(-1.))
                                .right(px(-2.))
                                .size(px(6.))
                                .rounded_full()
                                .bg(theme.accent)
                        })),
                )
                .children((on || named).then(|| div().flex_shrink_1().min_w_0().truncate().child(name)))
                .children((unread > 0 && (on || room != TabRoom::Marks)).then(|| {
                    let count = if on || named { grouped(unread) } else { short_count(unread) };
                    div()
                        .flex_shrink_0()
                        .text_size(theme.small_text_size)
                        .text_color(if on { theme.accent } else { theme.text_faint })
                        .child(count)
                }))
                .children(on.then(|| {
                    div().absolute().left_0().right_0().bottom_0().h(px(3.)).rounded_full().bg(theme.accent)
                }))
        });
        Some(
            div()
                .flex()
                .items_center()
                .h(px(HEADER_HEIGHT))
                .flex_shrink_0()
                .pl(px(ROW_LEFT - pad))
                .pr(px(ROW_RIGHT - 8.))
                .overflow_hidden()
                .border_b_1()
                .border_color(theme.border_subtle)
                .children(tabs)
                .into_any_element(),
        )
    }

    /// The bar above the list: how many messages it holds, and — above the
    /// date column it controls — which way they run.
    fn render_list_header(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        let count = self.envelopes.len();
        let filter = self.filter;
        let searching = !self.search_text.trim().is_empty();

        let mut tabs = vec![
            crate::workspace::Filter::All,
            crate::workspace::Filter::Unread,
            crate::workspace::Filter::Flagged,
        ];
        if self.settings.priority {
            tabs.push(crate::workspace::Filter::Priority);
        }

        // The count has no room here, and the filters need what there is.
        let narrow = self.list_width() < 330.;
        let all = self.all_marked();
        let counted: SharedString = match (searching, self.settings.messages.conversations) {
            // How many rows there will be is not known, but how many messages
            // a tab holds is.
            _ if self.paged => match (self.open_tab().and(self.tab_counts()), filter) {
                (Some(tabs), crate::workspace::Filter::All) => {
                    let total = tabs[self.inbox_tab.index()].total as usize;
                    trn(total, "{n} message", "{n} messages").into()
                }
                _ => SharedString::default(),
            },
            // A search stops at a limit, and says that it did.
            (true, _) if self.search_is_cut() => {
                trn(count, "Newest {n} result", "Newest {n} results").into()
            }
            (true, _) => trn(count, "{n} result", "{n} results").into(),
            // With grouping on, rows are not messages, and "1,767 messages"
            // over 1,767 conversations is simply the wrong number.
            (false, true) => trn(count, "{n} conversation", "{n} conversations").into(),
            (false, false) => trn(count, "{n} message", "{n} messages").into(),
        };

        div()
            .flex()
            .items_center()
            .gap(px(ROW_GAP))
            .pl(px(ROW_LEFT))
            .pr(px(ROW_RIGHT - 6.))
            .h(px(HEADER_HEIGHT))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border_subtle)
            .child(
                lead()
                    .id("tick-all")
                    .h_full()
                    .cursor_pointer()
                    .tooltip(tr("Select all messages"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.list_focus);
                        match all {
                            true => {
                                this.clear_marks();
                                cx.notify();
                            }
                            false => this.select_all_messages(cx),
                        }
                    }))
                    .child(tick_box(all, theme.accent, theme.text_on_accent, theme.text_muted)),
            )
            .child(div().flex().min_w_0().overflow_hidden().h_full().gap(px(if narrow { 8. } else { 16. })).children(tabs.into_iter().map(
                |tab| {
                    let on = tab == filter;
                    let label: SharedString = match tab {
                        // The settings pane names the star.
                        crate::workspace::Filter::Priority => {
                            format!("{} {}", crate::priority::PRIORITY, tab.label()).into()
                        }
                        _ => tab.label().into(),
                    };
                    div()
                        .id(("filter-tab", tab as usize))
                        .flex()
                        .items_center()
                        .h_full()
                        .flex_shrink_0()
                        .relative()
                        .cursor_pointer()
                        .text_color(if on { theme.text } else { theme.text_muted })
                        .when(on, |s| s.font_weight(FontWeight::SEMIBOLD))
                        .hover(|s| s.text_color(theme.text))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            window.focus(&this.list_focus);
                            this.set_filter(tab, cx)
                        }))
                        .child(label)
                        .children(on.then(|| {
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(3.))
                                .rounded_full()
                                .bg(theme.accent)
                        }))
                },
            )))
            .children(self.render_scan_switch(theme, cx))
            .child(div().flex_1())
            .children((!narrow).then(|| {
                // Gives way, so that a longer language cuts the count short
                // rather than pushing the button off the edge.
                div()
                    .flex_shrink()
                    .min_w_0()
                    .truncate()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .child(counted)
            }))
            .child(
                // Flips the direction the list reads in — the only order a
                // mailbox sorts by.
                div()
                    .id("sort-chip")
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.hover))
                    .pressed(|s| s.bg(theme.selected))
                    .tooltip(self.sort.label())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sort(cx)))
                    .child(
                        svg().path(crate::icons::SORT).size(px(16.)).text_color(theme.text_muted),
                    ),
            )
    }

    /// Whether a search found as many messages as one may.
    fn search_is_cut(&self) -> bool {
        let messages: usize =
            self.envelopes.iter().map(|row| row.group.as_ref().map_or(1, |group| group.len())).sum();
        messages >= peakmail_store::SEARCH_LIMIT
    }

    /// An extension's mailbox switch, beside the count in the header.
    ///
    /// Only in a single mailbox, because that is what the switch is for — or
    /// on the account row, which stands for its inbox.
    fn render_scan_switch(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mailbox = self.scanned_mailbox()?;
        let host = self.extensions.as_ref()?;
        let installed = host.scanners().into_iter().next()?;
        let scan = installed.manifest.scan.clone()?;
        let extension = installed.id().to_string();
        let on = self.is_scanning(&extension, mailbox);

        // The manifest's glyph, else the title's first letter — something to
        // tell the button apart by, with the title itself on hover.
        let glyph: SharedString =
            match scan.glyph.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
                Some(glyph) => glyph.to_string().into(),
                None => scan.title.chars().next().map(String::from).unwrap_or_default().into(),
            };
        let tip: SharedString = match on {
            true => {
                trf("{title} is on \u{2014} click to turn it off here", &[("title", &scan.title)])
                    .into()
            }
            false => {
                trf("Turn on {title} for this mailbox", &[("title", &scan.title.to_lowercase())])
                    .into()
            }
        };
        Some(
            crate::chrome::toggle_button("scan-switch", glyph, tip, on, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.set_scanning(&extension, !on, cx)))
                .into_any_element(),
        )
    }

    /// The strip under the header while an extension's switch is on for this
    /// mailbox: a chip per kind of message it tells apart, to narrow the list
    /// to it, and how far through the backlog it has got.
    ///
    /// A chip is shown for a kind there is at least one of, and for the one
    /// chosen even when a change has left it empty, so it can be unchosen.
    fn render_label_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mailbox = self.scanned_mailbox()?;
        let host = self.extensions.as_ref()?;
        let installed = host.scanners().into_iter().next()?;
        let extension = installed.id().to_string();
        if !self.is_scanning(&extension, mailbox) {
            return None;
        }

        let chip = |id: SharedString, label: String, chosen: bool| {
            div()
                .id(id)
                .flex_shrink_0()
                .px_2()
                .py_0p5()
                .rounded_full()
                .cursor_pointer()
                .text_size(theme.small_text_size)
                .when(chosen, |s| s.bg(theme.selected).text_color(theme.accent))
                .when(!chosen, |s| {
                    s.text_color(theme.text_muted)
                        .hover(|s| s.bg(theme.hover).text_color(theme.text))
                })
                .child(label)
        };

        let mut bar = div()
            .id("label-bar")
            .flex()
            .items_center()
            .gap_1()
            .px_3()
            .h(px(32.))
            .flex_shrink_0()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(theme.border_subtle);

        let chosen =
            self.label_filter.as_ref().filter(|(e, _)| *e == extension).map(|(_, f)| f.clone());
        bar = bar.child(
            chip("label-all".into(), tr("All").into(), chosen.is_none())
                .on_click(cx.listener(|this, _, _, cx| this.set_label_filter(None, cx))),
        );

        for (filter, count) in &self.label_counts {
            let is_chosen = chosen.as_deref() == Some(filter.as_str());
            if *count == 0 && !is_chosen {
                continue;
            }
            let title = match installed.manifest.filters.iter().find(|f| f.id == *filter.as_str()) {
                Some(decl) => decl.title.clone(),
                None => match filter.strip_prefix("badge:") {
                    Some(badge) => badge.to_string(),
                    None => continue,
                },
            };
            let wanted = (extension.clone(), filter.clone());
            bar = bar.child(
                chip(
                    format!("label-{filter}").into(),
                    format!("{title} {}", grouped(*count)),
                    is_chosen,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_label_filter(Some(wanted.clone()), cx)
                })),
            );
        }

        if let Some((done, total)) = self.scan_progress.get(&(extension, mailbox)) {
            bar = bar.child(div().flex_1()).child(
                div()
                    .flex_shrink_0()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .child(trf(
                        "Scanning {done} of {total}\u{2026}",
                        &[("done", &grouped(*done)), ("total", &grouped(*total))],
                    )),
            );
        }

        Some(bar.into_any_element())
    }

    fn render_empty_state(
        &self,
        theme: &Theme,
    ) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        let searching = !self.search_text.trim().is_empty();
        let waiting = match self.filter {
            crate::workspace::Filter::All => self.waiting_for_mail(),
            _ => None,
        };
        let (title, hint): (&'static str, SharedString) = if let Some((on_its_way, about)) =
            waiting.filter(|_| !searching && self.label_filter.is_none() && !self.is_first_run())
        {
            match on_its_way {
                true => (tr("Getting your mail\u{2026}"), about.into()),
                false => (tr("Could not get your mail"), about.into()),
            }
        } else if searching {
            (tr("No matches"), tr("Try fewer words, or narrow with an operator").into())
        } else if self.label_filter.is_some() {
            (
                tr("None of these"),
                tr("Nothing here is this kind of message \u{2014} choose All to see the rest").into(),
            )
        } else if self.is_first_run() {
            (tr("No mail yet"), tr("Your mail shows here once an account is added").into())
        } else {
            match self.filter {
                crate::workspace::Filter::Unread => {
                    (tr("All caught up"), tr("Nothing unread here").into())
                }
                crate::workspace::Filter::Flagged => (tr("Nothing flagged"), tr("Press f to flag").into()),
                crate::workspace::Filter::All if self.open_tab().is_some() => {
                    (tr("Empty"), tr("No messages in this tab").into())
                }
                crate::workspace::Filter::All => (tr("Empty"), tr("No messages in this mailbox").into()),
                crate::workspace::Filter::Priority => (
                    tr("Nothing needs you"),
                    tr("New mail that does shows here, sorted as it arrives").into(),
                ),
            }
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_1()
            .px_4()
            .child(
                div()
                    .text_size(px(tokens::HEADING))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(title),
            )
            .child(div().text_size(theme.small_text_size).text_color(theme.text_faint).child(hint))
            // A search that found nothing is the moment the operators are
            // worth knowing about, and the only moment there is room to say
            // so. They come from the parser's own list, so this cannot drift
            // from what the search box actually understands.
            .children(searching.then(|| {
                div().mt_4().flex().flex_col().gap_1().text_size(theme.small_text_size).children(
                    peakmail_store::search::OPERATORS.iter().map(|(operator, meaning)| {
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(112.))
                                    .flex_shrink_0()
                                    .font_family(theme.mono_font)
                                    .text_color(theme.text_muted)
                                    .child(*operator),
                            )
                            .child(div().text_color(theme.text_faint).child(tr(meaning)))
                    }),
                )
            }))
    }

    /// The row at `index`, with the date heading over it when it is the first
    /// under one.
    fn render_row_at(&mut self, index: usize, cx: &mut Context<Self>, defer: bool) -> AnyElement {
        self.watch_for_rest(cx);
        let Some(envelope) = self.envelopes.get(index) else {
            return div().h(self.settings.messages.row_height()).into_any_element();
        };
        let theme = cx.theme().clone();
        let now = now_seconds();
        let here = heading(envelope.date, now);
        let heading = index
            .checked_sub(1)
            .and_then(|above| self.envelopes.get(above))
            .is_none_or(|above| heading(above.date, now) != here)
            .then_some(here);
        // Folded, a group is its heading and nothing else.
        let folded = self.folded.contains(here);

        if defer {
            // Preserve the exact measured extent so headings never shift
            // the scroll position when the rest of a jump settles.
            let row = self.settings.messages.row_height().0;
            let extra = if heading.is_some() { HEADING_HEIGHT } else { 0. };
            let row = if folded { 0. } else { row };
            return div().h(px(row + extra)).w_full().into_any_element();
        }
        #[cfg(debug_assertions)]
        crate::scroll_stress::row();
        let row_cx = RowContext {
            now,
            list_focused: self.list_focus.is_focused(&Window::drawing()),
            theme: &theme,
        };
        let row = (!folded).then(|| self.render_row(index, envelope, &row_cx, cx));
        let hovered = self.hovered_row;
        div()
            .flex()
            .flex_col()
            .w_full()
            .children(heading.map(|label| {
                let chevron = match folded {
                    true => crate::icons::CHEVRON_RIGHT,
                    false => crate::icons::CHEVRON_DOWN,
                };
                div()
                    .id("date-heading")
                    .still()
                    .h(px(HEADING_HEIGHT))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(ROW_GAP))
                    .pl(px(ROW_LEFT))
                    .pr(px(ROW_RIGHT))
                    .bg(theme.band)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_fold(label, cx)))
                    // No message is under the pointer here, whatever a row
                    // made again since has left behind.
                    .on_hover(move |over| {
                        if over && hovered.get_untracked().is_some() {
                            hovered.set(None);
                        }
                    })
                    .child(lead().child(
                        svg().path(chevron).size(px(12.)).text_color(theme.text_muted),
                    ))
                    .child(label)
            }))
            .children(row)
            .into_any_element()
    }

    /// One row, fixed height: avatar, then who, what, and a glance at the
    /// content. Unread is a bar at the left edge and heavier type.
    fn render_row(
        &self,
        index: usize,
        envelope: &Envelope,
        row_cx: &RowContext<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RowContext { now, list_focused, theme } = *row_cx;
        let selected = self.is_selected(index);
        let settings = &self.settings.messages;
        let list_width = self.list_width();
        // The avatar gives way to a box to tick under the pointer.
        let boxed = settings.density == Density::Detail;

        // Everything common to both shapes: the hit target, the selection
        // background, and the fixed height.
        let row = div()
            .row_test_id(index)
            .still()
            .w_full()
            .h(settings.row_height())
            .overflow_hidden()
            .relative()
            .flex()
            .when(settings.density == Density::Slim, |s| s.gap_2p5().px_3())
            .when(settings.density == Density::Detail, |s| {
                s.gap(px(ROW_GAP)).pl(px(ROW_LEFT)).pr(px(ROW_RIGHT))
            })
            .cursor_pointer()
            .border_b_1()
            .border_color(theme.border_subtle)
            .when(selected && list_focused, |s| s.bg(theme.selected_row))
            .when(selected && !list_focused, |s| s.bg(theme.selected_inactive))
            .when(!selected, |s| s.hover(|s: StyleRefinement| s.bg(theme.hover)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.list_focus);
                    this.open_message_menu(index, event.position, cx);
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.list_focus);
                let modifiers = event.modifiers();
                if boxed && event.across.is_some_and(on_tick) {
                    if let Some(id) = this.envelopes.get(index).map(|row| row.id) {
                        this.tick(id, cx);
                    }
                } else if modifiers.shift {
                    this.extend_to(index, cx);
                } else if modifiers.secondary() {
                    this.toggle_mark(index, cx);
                } else {
                    this.select(index, cx);
                    this.open_selected(cx);
                }
            }));

        // Filing by dragging onto a folder is the gesture people arrive with.
        let row = match self.drag_payload(index) {
            Some(payload) => row.drag_preview(drag_pill(&payload.label, theme)).on_drag(payload),
            None => row,
        };

        // What an extension wants shown on this message, if one has said. A
        // map lookup against a cache filled off the UI thread — nothing here
        // enters a sandbox, and a machine with no extensions does not even
        // look.
        let marks = self
            .extensions
            .as_ref()
            .and_then(|host| host.decoration(envelope.id))
            .map(|decorations| crate::extension_ui::badges(&decorations.badges, theme))
            .unwrap_or_default();

        // The bar that says unread, at the very left edge, and a mark that the
        // keyboard is on this row.
        let row = row.children(
            (envelope.any_unread()
                && (settings.density == Density::Detail || settings.columns.shows(Column::Unread)))
            .then(|| {
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(tokens::UNREAD_BAR))
                    .bg(theme.unread)
            }),
        );

        let found = self.search_marks();
        let found = found.as_ref();
        let row = match settings.density {
            Density::Slim => {
                slim_row(row, envelope, now, &settings.columns, list_width, theme, marks, found)
            }
            Density::Detail => {
                let ticked = self.is_ticked(envelope);
                // Beside the name it belongs to, which in a conversation may be
                // another than who wrote last.
                let logo = (!ticked && first_sender(envelope) == envelope.from.short())
                    .then(|| self.sender_logo(envelope, cx))
                    .flatten();
                detail_row(
                    row, envelope, now, settings.preview, selected, ticked, logo, list_width, theme, marks,
                    found,
                )
            }
        };
        // Last, so that they lie over what the row says.
        self.with_row_tools(row, envelope, theme, cx).into_any_element()
    }
}

impl Workspace {
    /// Whether a row shows a tick for its avatar.
    fn is_ticked(&self, envelope: &Envelope) -> bool {
        self.marked.contains_key(&envelope.id)
    }

    /// Puts the buttons for the message under the pointer at the end of its
    /// row: flag, archive and delete, without selecting it first.
    ///
    /// They are made when the pointer arrives and gone when it leaves, so the
    /// other rows cost nothing for having them.
    fn with_row_tools(
        &self,
        row: crate::ui::Div,
        envelope: &Envelope,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> crate::ui::Div {
        let id = envelope.id;
        let hovered = self.hovered_row;
        let role = self.mailboxes.iter().find(|m| m.id == envelope.mailbox_id).map(|m| m.role);
        let look = ToolsLook {
            fill: theme.elevated,
            border: theme.border_subtle,
            hover: theme.hover,
            pressed: theme.selected,
            ink: theme.text_muted,
            flag: envelope.flags.is_flagged().then_some(theme.icon_flag),
            tick: (self.settings.messages.density == Density::Detail)
                .then(|| self.is_ticked(envelope)),
            accent: theme.accent,
            on_accent: theme.text_on_accent,
            right: match self.settings.messages.density {
                Density::Detail => ROW_RIGHT - 6.,
                Density::Slim => 8.,
            },
            top: match self.settings.messages.density {
                Density::Detail => 6.,
                Density::Slim => (f32::from(self.settings.messages.row_height()) - TOOLS_HEIGHT) / 2.,
            },
        };
        let tools: Vec<RowTool> = [
            Some(RowTool::Flag),
            (role != Some(MailboxRole::Archive)).then_some(RowTool::Archive),
            // From the Trash it would be for good, which a button that turns
            // up under the pointer is no way to ask for.
            (role != Some(MailboxRole::Trash)).then_some(RowTool::Delete),
        ]
        .into_iter()
        .flatten()
        .collect();
        let workspace = cx.weak_entity();

        row.on_hover(move |over| {
            let is_this = hovered.get_untracked() == Some(id);
            if over && !is_this {
                hovered.set(Some(id));
            } else if !over && is_this {
                hovered.set(None);
            }
        })
        .child(region(move || {
            (hovered.get() == Some(id)).then(|| row_tools(id, &tools, look, &workspace))
        }))
    }
}

/// What the buttons on a row do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowTool {
    Flag,
    Archive,
    Delete,
}

/// The colours the buttons on a row are drawn in, and how far down it.
#[derive(Clone, Copy)]
struct ToolsLook {
    fill: Hsla,
    border: Hsla,
    hover: Hsla,
    pressed: Hsla,
    ink: Hsla,
    /// The flag's own colour, where there is one to clear.
    flag: Option<Hsla>,
    /// Whether the row is ticked, where it has a box for it.
    tick: Option<bool>,
    accent: Hsla,
    on_accent: Hsla,
    right: f32,
    top: f32,
}

const TOOLS_HEIGHT: f32 = 28.;

fn row_tools(
    id: MessageId,
    tools: &[RowTool],
    look: ToolsLook,
    workspace: &WeakEntity<Workspace>,
) -> AnyElement {
    // Over the avatar, which gives way to it as in every mail app. The row
    // takes the press, by where it is (`on_tick`): this is gone once the
    // pointer leaves the row, and a drag that began on it would be too.
    let tick = look.tick.map(|on| {
        div()
            .id("row-tick")
            .only_shown()
            .absolute()
            .left(px(ROW_LEFT))
            .top_0()
            .bottom_0()
            .flex()
            .items_center()
            .child(lead().h(px(tokens::AVATAR)).rounded_full().bg(look.fill).child(tick_box(
                on,
                look.accent,
                look.on_accent,
                look.ink,
            )))
    });
    let buttons = div()
        .absolute()
        .right(px(look.right))
        .top(px(look.top))
        .flex()
        .items_center()
        .h(px(TOOLS_HEIGHT))
        .p_0p5()
        .rounded(px(tokens::CONTROL_RADIUS))
        .bg(look.fill)
        .border_1()
        .border_color(look.border)
        .shadow_sm()
        // A press between two buttons is not a press on the row.
        .occlude()
        .children(tools.iter().map(|&tool| {
            let (icon, tip) = match tool {
                RowTool::Flag if look.flag.is_some() => (crate::icons::FLAG, tr("Clear flag")),
                RowTool::Flag => (crate::icons::FLAG, tr("Flag")),
                RowTool::Archive => (crate::icons::ARCHIVE, tr("Archive")),
                RowTool::Delete => (crate::icons::FOLDER_TRASH, tr("Delete")),
            };
            let ink = match (tool, look.flag) {
                (RowTool::Flag, Some(flag)) => flag,
                _ => look.ink,
            };
            let workspace = workspace.clone();
            div()
                .id(("row-tool", tool as usize))
                .flex()
                .items_center()
                .justify_center()
                .w(px(28.))
                .h_full()
                .rounded(px(tokens::MENU_ROW_RADIUS - 1.))
                .cursor_pointer()
                .hover(|s| s.bg(look.hover))
                .pressed(|s| s.bg(look.pressed))
                .tooltip(tip)
                .on_click(move |_, _, app| {
                    if let Some(workspace) = workspace.upgrade() {
                        workspace.update(app, |this, cx| this.use_row_tool(tool, id, cx));
                    }
                })
                .child(svg().path(icon).size(px(15.)).text_color(ink))
        }));
    // Over the whole row and gone once the pointer leaves it: a press that
    // landed on this would end with it, and so would a drag to a folder.
    div().absolute().inset_0().lets_through().children(tick).child(buttons).into_any_element()
}

/// One line of columns.
fn slim_row(
    row: crate::ui::Div,
    envelope: &Envelope,
    now: i64,
    columns: &Columns,
    list_width: f32,
    theme: &Theme,
    marks: Vec<AnyElement>,
    found: Option<&Marks>,
) -> Div {
    let unread = envelope.any_unread();
    let weight = if unread { FontWeight::SEMIBOLD } else { FontWeight::NORMAL };

    // Widths are computed rather than left to flex, so the columns line up
    // down the list.
    let (from_width, subject_width) = slim_widths(columns, list_width);

    row.items_center()
        .children(columns.shows(Column::Unread).then(|| {
            // The bar itself is drawn at the row's edge; this is its room.
            div().flex_shrink_0().w(px(UNREAD_WIDTH))
        }))
        .children(columns.shows(Column::Flag).then(|| {
            div()
                .w(px(FLAG_WIDTH))
                .flex_shrink_0()
                .flex()
                .items_center()
                .children(envelope.flags.is_flagged().then(|| flag_icon(theme.icon_flag)))
        }))
        .children(columns.shows(Column::From).then(|| {
            one_line(div().w(px(from_width)).flex_shrink_0())
                .text_color(theme.text)
                .font_weight(weight)
                .child(marked_words(
                    senders(envelope),
                    |text| found.map_or_else(Vec::new, |found| found.in_sender(text)),
                    px(from_width),
                    1,
                    theme,
                ))
        }))
        .children(columns.shows(Column::Subject).then(|| {
            div()
                .w(px(subject_width))
                .flex_shrink_0()
                .overflow_hidden()
                .flex()
                .items_baseline()
                .gap_1p5()
                .text_color(theme.text)
                .font_weight(weight)
                // Ahead of the subject rather than after it: the subject is
                // what gets truncated, and a mark on the far side of the
                // ellipsis is a mark that disappears exactly when the column
                // is narrow enough for one to be useful.
                .children(reply_markers(envelope, theme))
                .child(marked_subject(envelope, found, theme))
                .children(conversation_count(envelope, theme))
                // After the subject and before the fixed columns, so a badge
                // takes room from the subject rather than pushing the date off
                // the edge of the pane.
                .children(marks)
        }))
        .children(columns.shows(Column::Attachments).then(|| {
            // A fixed slot whether or not this message has one, so the date
            // stays in the same place down the whole list.
            div().w(px(ATTACHMENT_WIDTH)).flex_shrink_0().flex().items_center().children(
                envelope.has_attachments.then(|| {
                    svg().path(crate::icons::PAPERCLIP).size(px(12.)).text_color(theme.text_faint)
                }),
            )
        }))
        .children(
            columns
                .shows(Column::Date)
                .then(|| timestamp(envelope, now, theme).w(px(DATE_WIDTH)).flex_shrink_0()),
        )
}

/// The subject in as much room as it takes, with what a search found marked.
fn marked_subject(envelope: &Envelope, found: Option<&Marks>, theme: &Theme) -> Div {
    let subject = subject(envelope);
    let spans = found.map_or_else(Vec::new, |found| found.in_subject(&subject));
    let mut line = one_line(div());
    if spans.is_empty() {
        return line.child(subject);
    }
    line = line.child(with_marks(nsh_core::element::text(SharedString::default()), &subject, spans, theme));
    line
}

/// The subject as a row shows it.
fn subject(envelope: &Envelope) -> SharedString {
    if envelope.subject.trim().is_empty() {
        tr("(no subject)").into()
    } else {
        envelope.subject.clone().into()
    }
}

/// The flag on a flagged row: the toolbar's mark, in the flag colour.
fn flag_icon(color: crate::ui::Hsla) -> crate::ui::Div {
    div().flex_shrink_0().child(svg().path(crate::icons::FLAG).size(px(12.)).text_color(color))
}

/// The little arrow that says this message has been dealt with.
///
/// `\u{21A9}` for a reply and `\u{21AA}` for a forward — the same pair of
/// hooked arrows every mail client has used for thirty years, pointing back at
/// the sender or on past them. Both when both happened, in that order, because
/// that is the order they happened in far more often than not.
fn reply_markers(envelope: &Envelope, theme: &Theme) -> Option<crate::ui::Div> {
    let mark = reply_mark(envelope.flags)?;
    Some(div().flex_shrink_0().text_color(theme.preview).child(mark))
}

/// Which arrows a message has earned. Split out from the element so the
/// four cases can be read back in a test.
fn reply_mark(flags: peakmail_core::Flags) -> Option<&'static str> {
    match (flags.is_answered(), flags.is_forwarded()) {
        (false, false) => None,
        (true, false) => Some("\u{21A9}"),
        (false, true) => Some("\u{21AA}"),
        (true, true) => Some("\u{21A9}\u{21AA}"),
    }
}

/// When the message arrived: the day against the left of its column, the time
/// against the right.
///
/// Pushed apart rather than run together, because the times are the half worth
/// comparing and a ragged column puts them at a different place on every line.
fn timestamp(envelope: &Envelope, now: i64, theme: &Theme) -> crate::ui::Div {
    let offset = local_offset(envelope.date);
    let (day, time) = dates::parts(envelope.date, now, offset);
    // Today's rows are under a heading that says so.
    let today = dates::group(envelope.date, now, offset) == tr("Today");
    let day = if today { String::new() } else { day };

    div()
        .flex()
        .items_baseline()
        .text_size(theme.small_text_size)
        .text_color(if envelope.any_unread() { theme.accent } else { theme.text_muted })
        .child(div().flex_shrink_0().child(SharedString::from(day)))
        .child(div().flex_1())
        .child(div().flex_shrink_0().child(SharedString::from(time)))
}

/// Who the row is from: the conversation's participants, or one sender.
///
/// Named rather than numbered — "Ana, Bo, Cass" says more at a glance than
/// "3 people", and the count is next to the subject for the cases where it
/// does not fit.
fn senders(envelope: &Envelope) -> SharedString {
    match &envelope.group {
        Some(group) if group.participants.len() > 1 => group.participants.join(", ").into(),
        _ => envelope.from.short().to_string().into(),
    }
}

/// The first name [`senders`] shows, which is whose badge the row wears.
fn first_sender(envelope: &Envelope) -> &str {
    match &envelope.group {
        Some(group) if group.participants.len() > 1 => &group.participants[0],
        _ => envelope.from.short(),
    }
}

/// How many messages the conversation of a row has, or nothing for one.
///
/// Beside the subject rather than after the sender, because it belongs to the
/// conversation and the subject is what names it. Absent at one, which is most
/// rows: a column of "1"s is noise.
fn conversation_count(envelope: &Envelope, theme: &Theme) -> Option<crate::ui::Div> {
    let count = envelope.conversation_size();
    if count < 2 {
        return None;
    }

    Some(
        div()
            .flex_shrink_0()
            .text_size(theme.small_text_size)
            .text_color(theme.text_faint)
            .font_weight(FontWeight::NORMAL)
            .child(SharedString::from(count.to_string())),
    )
}

const UNREAD_WIDTH: f32 = 7.;
const FROM_WIDTH: f32 = 148.;
const DATE_WIDTH: f32 = 96.;
const ATTACHMENT_WIDTH: f32 = 14.;

/// The flag column: one icon, the same slot on every row whether or not
/// that message is flagged, so the sender's name starts in one place.
const FLAG_WIDTH: f32 = 12.;

/// Smallest a subject may be squeezed to before `From` starts giving way.
const SUBJECT_MIN: f32 = 90.;
/// Smallest a sender column may be squeezed to. Below this even initials stop
/// being useful.
const FROM_MIN: f32 = 64.;

/// How the two flexible columns share what the fixed ones leave.
///
/// `From` gives up its width before the subject does: a truncated name is
/// still recognisable, while a subject cut to three characters tells you
/// nothing. Both are returned together so their sum can be guaranteed not to
/// exceed the row — a resizable pane makes overflow reachable by dragging,
/// where a fixed one only ever hit it by turning every column on.
fn slim_widths(columns: &Columns, list_width: f32) -> (f32, f32) {
    let others: f32 = [
        (Column::Unread, UNREAD_WIDTH),
        (Column::Flag, FLAG_WIDTH),
        (Column::Date, DATE_WIDTH),
        (Column::Attachments, ATTACHMENT_WIDTH),
    ]
    .iter()
    .filter(|(column, _)| columns.shows(*column))
    .map(|(_, width)| width)
    .sum();

    let gaps = SLIM_GAP * (columns.count().saturating_sub(1)) as f32;
    let available = (slim_row_width(list_width) - others - gaps).max(0.);

    match (columns.shows(Column::From), columns.shows(Column::Subject)) {
        (true, true) => {
            let from = (available - SUBJECT_MIN).clamp(FROM_MIN, FROM_WIDTH).min(available);
            (from, available - from)
        }
        (true, false) => (available, 0.),
        (false, true) => (0., available),
        (false, false) => (0., 0.),
    }
}

/// The gap between a detail row's subject and what follows it.
const SUBJECT_GAP: f32 = 6.;
/// Room for one arrow of [`reply_mark`].
const MARK_WIDTH: f32 = 14.;

/// Room for a date as [`dates::row`] writes it, in type of `size`.
///
/// By the shape of the date and not by its digits, so that the rows of one
/// stretch of the list agree and a cell keeps its width while they go by. Each
/// is a little more than the widest date of that shape takes in semibold.
fn date_width(date: &str, size: f32) -> f32 {
    let (letters, words) = (date.contains(char::is_alphabetic), date.split(' ').count());
    let ems = match (letters, date.contains(':'), words) {
        // "12:28 PM"
        (_, true, ..=2) => 5.,
        // "Wed 12:28 PM"
        (_, true, _) => 7.4,
        // "Wed Nov 26", and "T2 26/10"
        (true, false, 3..) => 6.4,
        (true, false, _) => 5.,
        // "12/16/25"
        (false, ..) => 4.8,
    };
    (ems * size).ceil()
}

/// Avatar, then three lines: who; what, with when; and a glance at the body.
#[allow(clippy::too_many_arguments)]
fn detail_row(
    row: crate::ui::Div,
    envelope: &Envelope,
    now: i64,
    preview: Preview,
    selected: bool,
    ticked: bool,
    logo: Option<std::sync::Arc<Picture>>,
    list_width: f32,
    theme: &Theme,
    marks: Vec<AnyElement>,
    found: Option<&Marks>,
) -> Div {
    let text_width = detail_text_width(list_width);
    let unread = envelope.any_unread();
    let weight = if unread { FontWeight::SEMIBOLD } else { FontWeight::NORMAL };
    let first = first_sender(envelope);
    let (circle, letters) = theme.badge(first);
    // Unread is said in blue on the subject and the time, and the greys step
    // up on the selected row, where the fill behind them is lighter.
    let marked = match (unread, selected) {
        (true, false) => theme.accent,
        (true, true) => theme.accent_selected,
        (false, _) => theme.text,
    };
    let quiet = if selected { theme.preview_selected } else { theme.preview };

    // Every width is worked out here instead of left to the words, so that a
    // cell taking another message is not measured and laid out again: that
    // was most of what dragging the scroll bar cost.
    let mark = reply_mark(envelope.flags);
    let beside: f32 = [
        mark.map_or(0., |m| m.chars().count() as f32 * MARK_WIDTH),
        if envelope.has_attachments { 12. } else { 0. },
        if envelope.flags.is_flagged() { 12. } else { 0. },
    ]
    .iter()
    .filter(|width| **width > 0.)
    .map(|width| width + 8.)
    .sum();
    let date = dates::row(envelope.date, now, local_offset(envelope.date));
    let date_width = date_width(&date, theme.small_text_size.0);
    let subject_width = (text_width - date_width - 2. * SUBJECT_GAP).max(0.);
    let count = conversation_count(envelope, theme);
    // What follows the subject stands right after its last word, which only
    // measuring it can place.
    let subject = if count.is_none() && marks.is_empty() {
        marked_words(
            subject(envelope),
            |text| found.map_or_else(Vec::new, |found| found.in_subject(text)),
            px(subject_width),
            1,
            theme,
        )
        .into_any_element()
    } else {
        marked_subject(envelope, found, theme).flex_shrink().into_any_element()
    };

    row.items_center()
        .children(ticked.then(|| {
            lead().child(tick_box(true, theme.accent, theme.text_on_accent, theme.text_muted))
        }))
        .children(logo.as_ref().map(|logo| crate::logos::round(logo, tokens::AVATAR)))
        .children((!ticked && logo.is_none()).then(|| {
            div()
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
                .child(
                    boxed_words(initials(first), px(tokens::AVATAR), 1).text_center(),
                )
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .w(px(text_width))
                .flex_shrink_0()
                // Line one: who.
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .child(
                            marked_words(
                                senders(envelope),
                                |text| found.map_or_else(Vec::new, |found| found.in_sender(text)),
                                px((text_width - beside).max(0.)),
                                1,
                                theme,
                            )
                            .text_color(theme.text)
                            .font_weight(weight),
                        )
                        .children(mark.map(|mark| {
                            let width = mark.chars().count() as f32 * MARK_WIDTH;
                            boxed_words(mark, px(width), 1).text_color(theme.preview)
                        }))
                        .children(envelope.has_attachments.then(|| {
                            svg()
                                .path(crate::icons::PAPERCLIP)
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(quiet)
                        }))
                        .children(envelope.flags.is_flagged().then(|| flag_icon(theme.icon_flag))),
                )
                // Line two: the subject, how many messages carry it, and when.
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .text_color(marked)
                        .font_weight(weight)
                        .child(subject)
                        .children(count)
                        .children(marks)
                        .child(div().flex_1())
                        .child(
                            boxed_words(date, px(date_width), 1)
                                .text_right()
                                .text_size(theme.small_text_size)
                                .text_color(if unread { marked } else { quiet }),
                        ),
                )
                // Line three: the preview computed once, at ingest.
                .children((preview.lines() > 0).then(|| {
                    marked_words(
                        envelope.snippet.clone(),
                        |text| found.map_or_else(Vec::new, |found| found.in_body(text)),
                        px(text_width),
                        preview.lines() as u32,
                        theme,
                    )
                    .text_size(theme.small_text_size)
                    .text_color(quiet)
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default slim width, which the width-dependent tests measure against.
    fn default_slim_width() -> f32 {
        crate::settings::PaneWidths::default().list_slim
    }

    fn envelope(from: &str, subject: &str) -> Envelope {
        Envelope {
            id: peakmail_core::MessageId(1),
            account_id: peakmail_core::AccountId(1),
            mailbox_id: peakmail_core::MailboxId(1),
            thread_id: peakmail_core::ThreadId(1),
            from: peakmail_core::Address::new(from, "someone@example.com"),
            subject: subject.into(),
            date: 0,
            snippet: String::new(),
            flags: peakmail_core::Flags::default(),
            has_attachments: false,
            size: 0,
            group: None,
        }
    }

    #[test]
    fn the_tabs_say_no_more_than_the_list_has_room_for() {
        use crate::settings::PaneWidths;
        let vietnamese = ["Chính", "Quảng cáo", "Mạng xã hội", "Nội dung cập nhật", "Diễn đàn"];
        let english = ["Primary", "Promotions", "Social", "Updates", "Forums"];
        let many = [258, 15_274, 17_056, 11_523, 1_496];

        // Where the count of the open one ran into the marks beside it.
        assert_eq!(tab_room(PaneWidths::LIST_RANGE.0, vietnamese, many), TabRoom::Marks);
        assert_eq!(tab_room(PaneWidths::default().list_detail, vietnamese, many), TabRoom::Counts);
        // The names took more than this, and the open one lost its own.
        assert_eq!(tab_room(650., vietnamese, many), TabRoom::Counts);
        assert_eq!(tab_room(900., vietnamese, many), TabRoom::Names);
        assert_eq!(tab_room(640., english, [3, 0, 0, 0, 0]), TabRoom::Names);
        // Nothing to say takes no room.
        assert_eq!(tab_room(PaneWidths::LIST_RANGE.0, vietnamese, [0; 5]), TabRoom::Counts);
    }

    #[test]
    fn the_arrows_say_what_was_done_with_a_message() {
        use peakmail_core::Flags;

        assert_eq!(reply_mark(Flags::default()), None, "an untouched message is unmarked");
        assert_eq!(reply_mark(Flags(Flags::ANSWERED)), Some("\u{21A9}"));
        assert_eq!(reply_mark(Flags(Flags::FORWARDED)), Some("\u{21AA}"));

        // Replied to and then passed on: both, in the order they happened.
        assert_eq!(reply_mark(Flags(Flags::ANSWERED | Flags::FORWARDED)), Some("\u{21A9}\u{21AA}"));

        // The flags that say nothing about this say nothing about this.
        assert_eq!(reply_mark(Flags(Flags::SEEN | Flags::FLAGGED)), None);
    }

    #[test]
    fn a_conversation_row_names_who_is_in_it() {
        let mut row = envelope("Cass Ando", "Re: The proposal");
        row.group = Some(peakmail_core::Group {
            ids: vec![peakmail_core::MessageId(1), peakmail_core::MessageId(2)],
            unread: 0,
            whole: 0,
            participants: vec!["Ana".into(), "Bo".into(), "Cass".into()],
        });

        assert_eq!(senders(&row).to_string(), "Ana, Bo, Cass");
    }

    #[test]
    fn a_row_wears_the_badge_of_the_first_name_it_shows() {
        let mut row = envelope("Wes Jones", "Re: The proposal");
        assert_eq!(initials(first_sender(&row)), "WJ");

        row.group = Some(peakmail_core::Group {
            ids: vec![peakmail_core::MessageId(1), peakmail_core::MessageId(2)],
            unread: 0,
            whole: 0,
            participants: vec!["Bo".into(), "Wes".into()],
        });
        assert_eq!(initials(first_sender(&row)), "B");
        assert!(senders(&row).starts_with(first_sender(&row)));

        // One person, one colour: as a participant's first name alone, and
        // by the whole name.
        let theme = Theme::new(crate::theme::ThemeId::Dark);
        assert_eq!(theme.badge("Bo"), theme.badge("Bo Chen"));
    }

    #[test]
    fn a_conversation_of_one_reads_as_its_sender() {
        // A thread with a single message is not a conversation, and listing
        // one participant where every other row shows a sender would be a
        // difference that means nothing.
        let mut row = envelope("Cass Ando", "The proposal");
        row.group = Some(peakmail_core::Group {
            ids: vec![peakmail_core::MessageId(1)],
            unread: 0,
            whole: 0,
            participants: vec!["Cass".into()],
        });

        assert_eq!(senders(&row).to_string(), envelope("Cass Ando", "").from.short());
        assert_eq!(row.message_count(), 1, "so no count is drawn either");
    }

    #[test]
    fn an_ungrouped_row_reads_as_its_sender() {
        let row = envelope("Cass Ando", "The proposal");
        assert_eq!(senders(&row).to_string(), row.from.short());
    }

    #[test]
    fn the_sender_column_gives_way_before_the_subject_does() {
        let columns = Columns::default();

        // With room to spare, From takes its preferred width and the subject
        // gets everything else.
        let (from, subject) = slim_widths(&columns, 700.);
        assert_eq!(from, FROM_WIDTH);
        assert!(subject > SUBJECT_MIN);

        // Squeezed, From is the one at its floor — it yields first.
        let (from, subject) = slim_widths(&columns, crate::settings::PaneWidths::LIST_RANGE.0);
        assert_eq!(from, FROM_MIN, "From should bottom out before the subject does");
        assert!(subject > 0., "the subject should still get something");

        // At the narrowest, with every column on, both are at their limits and
        // the subject dips under its preferred minimum. That is the honest
        // outcome of asking for five columns in 280 points, and it degrades
        // rather than overflowing.
        assert!(subject < SUBJECT_MIN);
    }

    #[test]
    fn the_two_flexible_columns_never_exceed_what_is_left() {
        // The property that makes dragging safe, checked across the whole
        // range a pane can be dragged to.
        for pane in [280., 320., 400., 560., 900.] {
            for mask in 0..(1 << Column::ALL.len()) {
                let columns = Columns {
                    unread: mask & 1 != 0,
                    from: mask & 2 != 0,
                    subject: mask & 4 != 0,
                    date: mask & 8 != 0,
                    attachments: mask & 16 != 0,
                    flag: mask & 32 != 0,
                };
                let (from, subject) = slim_widths(&columns, pane);
                assert!(from >= 0. && subject >= 0., "negative width at {pane}");
                assert!(
                    from + subject <= slim_row_width(pane) + 0.5,
                    "columns {columns:?} overflow a {pane}pt pane",
                );
            }
        }
    }

    #[test]
    fn the_subject_gets_the_room_left_over() {
        let pane = default_slim_width();
        let all = Columns::default();
        let width = slim_widths(&all, pane).1;

        // Every column on: what is left has to be enough to read a subject in.
        assert!(width > 200., "subject column collapsed to {width}");

        // Turning columns off gives the subject their width back.
        let fewer = Columns { from: false, ..all };
        assert!(slim_widths(&fewer, pane).1 > width);
    }

    #[test]
    fn the_columns_never_overflow_the_pane() {
        // Walk every combination, at the narrowest the pane can be dragged —
        // a layout that overflows turns the date column's ellipsis into a hard
        // clip past the edge of the pane.
        let pane = crate::settings::PaneWidths::LIST_RANGE.0;

        for mask in 0..(1 << Column::ALL.len()) {
            let columns = Columns {
                unread: mask & 1 != 0,
                from: mask & 2 != 0,
                subject: mask & 4 != 0,
                date: mask & 8 != 0,
                attachments: mask & 16 != 0,
                flag: mask & 32 != 0,
            };
            if columns.count() == 0 {
                continue;
            }

            let fixed: f32 = Column::ALL
                .iter()
                .filter(|c| columns.shows(**c))
                .map(|c| match c {
                    Column::Unread => UNREAD_WIDTH,
                    Column::Flag => FLAG_WIDTH,
                    Column::From => slim_widths(&columns, pane).0,
                    Column::Date => DATE_WIDTH,
                    Column::Attachments => ATTACHMENT_WIDTH,
                    Column::Subject => slim_widths(&columns, pane).1,
                })
                .sum();
            let gaps = SLIM_GAP * (columns.count() - 1) as f32;

            assert!(
                fixed + gaps <= slim_row_width(pane) + 0.5,
                "columns {columns:?} need {} of {}",
                fixed + gaps,
                slim_row_width(pane),
            );
        }
    }

    #[test]
    fn the_slim_pane_is_wider_because_its_columns_share_one_line() {
        let panes = crate::settings::PaneWidths::default();
        assert!(
            panes.list(Density::Slim) > panes.list(Density::Detail),
            "slim shares one line between five columns, so it needs the room",
        );
    }
}
