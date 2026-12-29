//! The window's chrome: the search bar across the top, the navigation rail,
//! the command bar, and the status bar.

use std::time::Instant;

use crate::ui::prelude::*;
use crate::ui::{
    Action, AnyElement, Context, Div, FontWeight, Hsla, SharedString, Window, div, px, relative, svg,
};

use crate::{
    actions::{
        Archive, Compose, DeleteMessage, Forward, MarkAsSpam, NotSpam, OpenClients,
        OpenSettings,
        Reply, ReplyAll, ToggleCommandPalette, ToggleFlag, ToggleRead, ToggleSidebar,
    },
    activity::ActivityKind,
    i18n::{grouped, is_vietnamese, tr, trf},
    icons,
    perf::{format_count, format_duration},
    sync_flow::Flow,
    theme::{Theme, tokens},
    workspace::{FRAME_BUDGET, Workspace},
};

impl Workspace {
    /// The strip across the top: the app's name and the search field.
    pub(crate) fn render_top_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        let search = self.search.clone();
        let searching = !self.search_text.is_empty();

        div()
            .id("top-bar")
            .drags_window()
            .flex()
            .items_center()
            .gap_3()
            .h(px(tokens::TOP_BAR_HEIGHT))
            .flex_shrink_0()
            .pl_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .w(px(188.))
                    .flex_shrink()
                    .min_w_0()
                    .overflow_hidden()
                    .child(crate::ui::img(icons::app_icon()).size(px(24.)).flex_shrink_0())
                    .child(
                        div()
                            .truncate()
                            .text_size(px(tokens::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child("PeakMail"),
                    ),
            )
            .child(
                div().flex_1().min_w_0().flex().justify_center().child(
                    div()
                        .id("search-field")
                        .flex()
                        .items_center()
                        .gap_2()
                        .w_full()
                        .max_w(px(tokens::SEARCH_WIDTH))
                        .h(px(tokens::CONTROL_HEIGHT + 2.))
                        .min_w(px(120.))
                        .overflow_hidden()
                        .px_3()
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .bg(theme.background)
                        .border_1()
                        .border_color(if searching { theme.focus_ring } else { theme.border })
                        .child(
                            svg()
                                .path(icons::SEARCH)
                                .size(px(15.))
                                .flex_shrink_0()
                                .text_color(theme.text_muted),
                        )
                        .child(div().flex_1().min_w_0().child(search))
                        .child(self.render_date_button(theme, cx))
                        .children(searching.then(|| {
                            div()
                                .id("clear-search")
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_color(theme.text_faint)
                                .hover(|s| s.text_color(theme.text))
                                .tooltip(tr("Clear search"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_search(window, cx)
                                }))
                                .child("\u{2715}")
                        })),
                ),
            )
            .child(
                // Under the window's own buttons, and as wide on the right as
                // the name is on the left, so that the search is centred.
                div().flex_shrink_0().w(move || {
                    px(nsh_core::element::desktop::current_window().title_bar().right.0.max(188.))
                }),
            )
    }

    /// The slim rail at the far left: where you are in the app.
    pub(crate) fn render_rail(&self, theme: &Theme, cx: &mut Context<Self>) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        let clients = self.settings.clients;
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .w(px(tokens::RAIL_WIDTH))
            .flex_shrink_0()
            .py_1()
            .bg(theme.rail)
            .child(rail_button("rail-mail", icons::MAIL, tr("Mail"), true, None, theme, cx))
            .children(clients.then(|| {
                rail_button(
                    "rail-clients",
                    icons::PEOPLE,
                    tr("Clients"),
                    false,
                    Some(Box::new(OpenClients)),
                    theme,
                    cx,
                )
            }))
            .child(div().flex_1())
            .child(rail_button(
                "rail-settings",
                icons::SETTINGS,
                tr("Settings"),
                false,
                Some(Box::new(OpenSettings)),
                theme,
                cx,
            ))
    }

    /// The common actions, under the search bar. Every button dispatches the
    /// command its keystroke does.
    pub(crate) fn render_command_bar(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        // Labels where there is room for them; the icons alone, with their
        // names on hover, where there is not. Vietnamese needs more.
        let needed = if is_vietnamese() { 1200. } else { 1080. };
        let labels = window.width().is_none_or(|width| width >= needed);

        // Everything but New mail and the sidebar acts on a message, and there
        // is not always one.
        let selected = self.selected_envelope();
        let has = selected.is_some();
        let flagged = selected.is_some_and(|envelope| envelope.flags.is_flagged());
        let unread = selected.is_some_and(|envelope| envelope.any_unread());

        let button = |id, icon, label: &'static str, enabled, active, tint, action: Box<dyn Action>| {
            command_button(id, icon, label, labels, enabled, active, tint, action, theme, cx)
        };

        div()
            .flex()
            .items_center()
            .gap_0p5()
            .h(px(tokens::COMMAND_BAR_HEIGHT))
            .flex_shrink_0()
            .px_2()
            .rounded(px(tokens::PANE_RADIUS))
            .bg(theme.background)
            .overflow_hidden()
            .child(button(
                "toolbar-sidebar",
                icons::FOLDER_ALL,
                "",
                true,
                false,
                None,
                Box::new(ToggleSidebar),
            ))
            .child(separator(theme))
            .child(
                div()
                    .id("toolbar-new")
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(tokens::CONTROL_HEIGHT))
                    .px_3()
                    .mr_1()
                    .flex_shrink_0()
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .bg(theme.primary)
                    .text_color(theme.on_primary)
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.primary_hover))
                    .pressed(|s| s.opacity(0.85))
                    .tooltip(tr("New message"))
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(Box::new(Compose), cx);
                    }))
                    .child(svg().path(icons::COMPOSE).size(px(15.)).text_color(theme.on_primary))
                    .child(tr("New mail")),
            )
            .child(separator(theme))
            .child(button("toolbar-delete", icons::DELETE, tr("Delete"), has, false, None, Box::new(DeleteMessage)))
            .child(button(
                "toolbar-archive",
                icons::ARCHIVE,
                tr("Archive"),
                has,
                false,
                Some(theme.icon_archive),
                Box::new(Archive),
            ))
            // Out of the junk folder, for what is in it.
            .child(match selected.is_some_and(|envelope| self.is_in_junk(envelope)) {
                true => button(
                    "toolbar-not-junk",
                    icons::FOLDER_INBOX,
                    tr("Not spam"),
                    has,
                    false,
                    Some(theme.icon_junk),
                    Box::new(NotSpam),
                ),
                false => button(
                    "toolbar-junk",
                    icons::FOLDER_JUNK,
                    tr("Report junk"),
                    has,
                    false,
                    Some(theme.icon_junk),
                    Box::new(MarkAsSpam),
                ),
            })
            .child(separator(theme))
            .child(button("toolbar-reply", icons::REPLY, tr("Reply"), has, false, Some(theme.icon_reply), Box::new(Reply)))
            .child(button("toolbar-reply-all", icons::REPLY_ALL, tr("Reply all"), has, false, Some(theme.icon_reply), Box::new(ReplyAll)))
            .child(button("toolbar-forward", icons::FORWARD, tr("Forward"), has, false, Some(theme.icon_forward), Box::new(Forward)))
            .child(separator(theme))
            .child(button(
                "toolbar-read",
                icons::READ,
                if unread { tr("Read") } else { tr("Unread") },
                has,
                false,
                None,
                Box::new(ToggleRead),
            ))
            .child(button(
                "toolbar-flag",
                icons::FLAG,
                tr("Flag"),
                has,
                flagged,
                Some(theme.icon_flag),
                Box::new(ToggleFlag),
            ))
            .child(div().flex_1())
            .child(
                div()
                    .id("toolbar-commands")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(tokens::CONTROL_HEIGHT))
                    .w(px(36.))
                    .flex_shrink_0()
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .cursor_pointer()
                    .text_color(theme.text_muted)
                    .hover(|s| s.bg(theme.hover))
                    .pressed(|s| s.bg(theme.selected))
                    .tooltip(tr("All commands"))
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(Box::new(ToggleCommandPalette), cx);
                    }))
                    .child("\u{22EF}"),
            )
    }

    /// The status bar: position, activity, transient status, undo — and, in a
    /// debug build only, the performance readout. Timings are for whoever is
    /// working on the app; a release build neither records nor shows them.
    pub(crate) fn render_status_bar(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl crate::ui::ViewChild + nsh_core::element::IntoElement {
        let perf = &self.perf;

        let worst = perf.worst_frame();
        let frame_color = if worst > FRAME_BUDGET * 2 {
            theme.red
        } else if worst > FRAME_BUDGET {
            theme.yellow
        } else {
            theme.green
        };

        let position = if self.envelopes.is_empty() || (self.paged && self.marked.len() < 2) {
            String::new()
        } else if self.marked.len() > 1 {
            // With a multi-selection, how many are selected is the thing you
            // are about to act on — the cursor's position is not.
            trf(
                "{selected} of {total} selected",
                &[("selected", &grouped(self.marked.len())), ("total", &grouped(self.envelopes.len()))],
            )
        } else {
            trf(
                "{at} of {total}",
                &[("at", &grouped(self.selected + 1)), ("total", &grouped(self.envelopes.len()))],
            )
        };

        div()
            .flex()
            .items_center()
            .gap_3()
            .h(px(24.))
            .flex_shrink_0()
            .px_3()
            .bg(theme.canvas)
            .text_size(theme.small_text_size)
            .text_color(theme.text_faint)
            .child(div().flex_shrink_0().child(position))
            .children(self.render_activity(theme))
            .child(
                // Transient feedback — "Archived …", an error — takes the
                // middle, where it is visible without displacing the metrics.
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_muted)
                    .child(SharedString::from(self.status.clone())),
            )
            // An undo you have to remember a keystroke for is one most people
            // never find, and filing mail is exactly where being able to say
            // "no, put that back" matters.
            .children((!self.undo_stack.is_empty()).then(|| {
                div()
                    .id("undo")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_color(theme.accent)
                    .hover(|s| s.text_color(theme.text))
                    .on_click(cx.listener(|this, _, _, cx| this.undo_last_move(cx)))
                    .child(tr("Undo"))
            }))
            .when(cfg!(debug_assertions), |bar| bar.child(
                div()
                    .id("perf-readout")
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_shrink_0()
                    .font_family(theme.mono_font)
                    .child(
                        div()
                            .child(format!("query {}", format_duration(perf.last_query))),
                    )
                    .children((perf.last_open.as_micros() > 0).then(|| {
                        div().child(format!("open {}", format_duration(perf.last_open)))
                    }))
                    .child(
                        div().text_color(frame_color).child(format!(
                            "frame {} / max {}",
                            format_duration(perf.mean_frame()),
                            format_duration(worst),
                        )),
                    )
                    .child(
                        div()
                            .id("db-size")
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.text_muted))
                            .on_click(cx.listener(|this, _, _, cx| this.report_store_size(cx)))
                            .child(format!("{} indexed", format_count(perf.last_query_rows))),
                    ),
            ))
    }
}

impl Workspace {
    /// What the window is busy with, in the status bar.
    ///
    /// It used to live at the foot of the sidebar, which is always on screen —
    /// so a sync put a band of chrome under the folder list every time mail
    /// arrived, whether or not anybody wanted to watch it. Here it costs
    /// nothing when the status bar is off, which is the default, and is there
    /// to be looked at when it is on.
    ///
    /// Nothing at all when nothing is running. The bar is a readout of the
    /// window's state and an empty track reserved for news that has not
    /// arrived is a permanent fixture rather than a signal.
    ///
    /// The label is deliberately absent: the status text immediately to the
    /// right of this *is* the activity's label — the sync writes the same
    /// string to both — and showing it twice in a 24-point strip would be
    /// saying one thing with two thirds of the space.
    fn render_activity(&self, theme: &Theme) -> Option<AnyElement> {
        let activity = self.activities.current()?;
        let running = self.activities.len();

        // A sync is the one activity with a shape worth drawing: folders are
        // fetched over several connections, so there is a queue behind the
        // work and a wake in front of it. Everything else — a send, a folder
        // rename — is one thing happening once, and a bar split into three
        // parts would be two empty parts and a lie.
        let flow = match activity.kind {
            ActivityKind::Sync => {
                let counts = self.sync_flow.snapshot(self.syncing_folders.len(), Instant::now());
                counts.any().then_some(counts)
            }
            _ => None,
        };

        // What else is going on, for the tooltip. The sidebar used to expand
        // into a row per activity; a 24-point strip has nowhere to put a list,
        // and the note beside the bar can only say *how many* others there
        // are. Naming them costs no space at all.
        let others: Vec<String> = match running > 1 {
            true => self.activities.newest_first().map(|a| a.label.clone()).collect(),
            false => Vec::new(),
        };

        Some(
            div()
                .id("activity")
                .flex()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                // Fixed, so the status text beside it does not shuffle
                // sideways every time the segments move.
                .w(px(96.))
                .when(!others.is_empty(), |this| {
                    this.tooltip(others.join("\n"))
                })
                .child(div().flex_1().child(match flow {
                    Some(flow) => render_flow_bar(theme, flow),
                    None => render_progress_bar(theme, activity.fraction),
                }))
                .children(activity_note(activity.fraction, running).map(|note| {
                    div()
                        .flex_shrink_0()
                        .font_family(theme.mono_font)
                        .child(SharedString::from(note))
                }))
                .into_any_element(),
        )
    }
}

/// The note beside the bar.
///
/// A percentage when there is one, because it answers "how much longer" better
/// than the bar's own length does at this width. Otherwise a count of what
/// else is running — rare, and worth saying rather than silently hiding behind
/// the newest one. A free function so the rule can be tested: it is the only
/// judgement in the strip, and everything around it is layout.
fn activity_note(fraction: Option<f32>, running: usize) -> Option<String> {
    match (fraction, running) {
        (Some(fraction), _) => Some(format!("{}%", (fraction.clamp(0., 1.) * 100.).round() as u32)),
        (None, count) if count > 1 => Some(format!("+{}", count - 1)),
        (None, _) => None,
    }
}

/// The bar itself.
///
/// Determinate work fills from the left. Indeterminate work sweeps a short
/// segment across instead, because the alternative — a bar sitting at some
/// invented fraction — claims to know something it does not, and a bar sitting
/// at zero reads as stuck.
fn render_progress_bar(theme: &Theme, fraction: Option<f32>) -> AnyElement {
    let track = div()
        .relative()
        .h(px(3.))
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(theme.border);

    match fraction {
        Some(fraction) => track
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .w(relative(fraction.clamp(0., 1.)))
                    .rounded_full()
                    .bg(theme.accent),
            )
            .into_any_element(),

        None => track
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .w(relative(SWEEP_WIDTH))
                    .rounded_full()
                    // It has no length to show, so it says it is alive.
                    .animate_pulse()
                    .bg(theme.accent),
            )
            .into_any_element(),
    }
}

/// How much of the track the sweeping segment covers.
const SWEEP_WIDTH: f32 = 0.35;

/// How tall the flow bar is.
///
/// Twice the plain bar. Three segments and a seam between each pair need the
/// height to be read as regions rather than as one line that changes colour.
const FLOW_HEIGHT: f32 = 6.;

/// The three-part bar a sync gets instead of a progress bar.
///
/// Left to right: finished, being fetched, waiting. The order is the direction
/// the work travels, and it is the same direction a progress bar fills, so the
/// bar still reads as "further right is further along" even though none of the
/// three segments is a position.
///
/// What it is *not* is a fraction of the whole sync. The right-hand end is the
/// queue as it stands now, and the queue grows as accounts finish listing
/// their folders — so the boundaries move both ways, and the bar is a picture
/// of the present rather than a promise about the end.
fn render_flow_bar(theme: &Theme, flow: Flow) -> AnyElement {
    let (done, loading, pending) = flow.shares();

    div()
        .relative()
        .flex()
        .h(px(FLOW_HEIGHT))
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(theme.border)
        .child(
            // Finished, and the glow that rides at its head. The segment is
            // the anchor for the glow rather than the glow being placed on the
            // track, so the two cannot come apart as the boundary moves.
            div()
                .relative()
                .h_full()
                .w(relative(done))
                .bg(theme.accent)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .h_full()
                        .w(px(2.))
                        .bg(fade(theme.text, flow.freshness * 0.85)),
                ),
        )
        // Being fetched, in the paler accent.
        .child(div().h_full().w(relative(loading)).bg(theme.accent_muted))
        // Waiting. Drawn rather than left as bare track so that a queue of
        // nothing and a queue of six hundred do not look the same at the
        // moment the other two segments happen to be small.
        .child(div().h_full().w(relative(pending)).bg(theme.border))
        .into_any_element()
}

/// A colour at a different alpha.
fn fade(color: Hsla, alpha: f32) -> Hsla {
    Hsla { a: alpha.clamp(0., 1.), ..color }
}


/// One button of the command bar: an icon and, where there is room, its name.
///
/// It dispatches the action rather than calling anything, so a button, its
/// keystroke and its menu item are three ways into one path — the same rule
/// the command palette follows.
#[allow(clippy::too_many_arguments)]
fn command_button(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    labels: bool,
    enabled: bool,
    active: bool,
    // The mark's own colour; its label stays the colour of the others.
    tint: Option<Hsla>,
    action: Box<dyn Action>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> Div {
    let color = match enabled {
        false => theme.text_faint.opacity(0.45),
        true => theme.text,
    };
    let mark = match (enabled, tint) {
        (true, Some(tint)) => tint,
        _ => color,
    };
    let tip = if label.is_empty() { tr("Show or hide the folders") } else { label };

    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .gap_1p5()
        .h(px(tokens::CONTROL_HEIGHT))
        .px_2()
        .flex_shrink_0()
        .rounded(px(tokens::CONTROL_RADIUS))
        .text_color(color)
        .tooltip(tip)
        .when(enabled && active, |this| this.bg(theme.selected))
        .when(enabled, |this| {
            this.cursor_pointer()
                .hover(|s| s.bg(theme.hover))
                .pressed(|s| s.bg(theme.selected))
                .on_click(cx.listener(move |_, _, window, cx| {
                    window.dispatch_action(action.boxed_clone(), cx);
                }))
        })
        .child(svg().path(icon).size(px(16.)).flex_shrink_0().text_color(mark))
        .children((labels && !label.is_empty()).then(|| div().flex_shrink_0().child(label)))
}

/// One place on the navigation rail.
fn rail_button(
    id: &'static str,
    icon: &'static str,
    tip: &'static str,
    here: bool,
    action: Option<Box<dyn Action>>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> Div {
    let color = if here { theme.accent } else { theme.text_muted };
    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .size(px(tokens::RAIL_BUTTON))
        .rounded(px(tokens::CONTROL_RADIUS))
        .when(here, |this| {
            this.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(8.))
                    .bottom(px(8.))
                    .w(px(3.))
                    .rounded_full()
                    .bg(theme.accent),
            )
        })
        .when(!here, |this| this.hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected)))
        .tooltip(tip)
        .when_some(action, |this, action| {
            this.cursor_pointer().on_click(cx.listener(move |_, _, window, cx| {
                window.dispatch_action(action.boxed_clone(), cx);
            }))
        })
        .child(svg().path(icon).size(px(20.)).text_color(color))
}

/// A small button that turns a way of looking at the list on and off, filled
/// while it is on.
pub(crate) fn toggle_button(
    id: impl Into<crate::ui::ElementId>,
    glyph: SharedString,
    tip: SharedString,
    on: bool,
    theme: &Theme,
) -> Div {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .w(px(28.))
        .h(px(24.))
        .flex_shrink_0()
        .rounded(px(tokens::CONTROL_RADIUS))
        .cursor_pointer()
        .text_size(px(14.))
        .when(on, |s| s.bg(theme.selected).text_color(theme.accent))
        .when(!on, |s| s.text_color(theme.text_muted).hover(|s| s.bg(theme.hover).text_color(theme.text)))
        .pressed(|s| s.bg(theme.selected))
        .tooltip(tip)
        .child(glyph)
}

/// A hairline between groups of buttons.
fn separator(theme: &Theme) -> Div {
    div().w(px(1.)).h(px(20.)).mx_1().flex_shrink_0().bg(theme.border)
}

#[cfg(test)]
mod tests {
    use super::activity_note;

    #[test]
    fn a_percentage_wins_because_it_answers_how_much_longer() {
        // The bar's own length says it too, but at 214 points wide it says it
        // vaguely, and "how much longer" is the question being asked.
        assert_eq!(activity_note(Some(0.42), 1).as_deref(), Some("42%"));
        assert_eq!(activity_note(Some(0.0), 1).as_deref(), Some("0%"));
        assert_eq!(activity_note(Some(1.0), 1).as_deref(), Some("100%"));
    }

    #[test]
    fn a_percentage_still_wins_when_other_things_are_running() {
        // The row is about the activity it is showing. What else is running
        // is the lesser fact, and there is only one slot.
        assert_eq!(activity_note(Some(0.42), 3).as_deref(), Some("42%"));
    }

    #[test]
    fn work_that_cannot_say_where_it_is_counts_what_else_is_going_on() {
        // Rare — two network operations at once means someone filed a folder
        // mid-sync — and worth saying rather than silently hiding behind the
        // newest one.
        assert_eq!(activity_note(None, 2).as_deref(), Some("+1"));
        assert_eq!(activity_note(None, 4).as_deref(), Some("+3"));
    }

    #[test]
    fn one_indeterminate_activity_has_nothing_to_add() {
        // "+0" is a slot filled with the absence of news.
        assert_eq!(activity_note(None, 1), None);
        assert_eq!(activity_note(None, 0), None);
    }

    #[test]
    fn a_fraction_outside_the_bar_is_not_reported_as_a_percentage_outside_it() {
        // The activity set clamps too, but the readout must not depend on
        // that: a bar showing 100% beside the text "170%" is worse than
        // either alone.
        assert_eq!(activity_note(Some(1.7), 1).as_deref(), Some("100%"));
        assert_eq!(activity_note(Some(-0.2), 1).as_deref(), Some("0%"));
    }
}
