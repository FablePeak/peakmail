//! The command palette.
//!
//! Because every operation is already an [`Action`](crate::ui::Action), this is not
//! a second implementation of the menu — it is a list that dispatches the same
//! actions the keymap does. Adding a command to `actions::commands()` makes it
//! reachable here, from a keystroke, and from a click, with no further wiring.

use std::ops::Range;

use crate::ui::prelude::*;
use crate::ui::{Context, Entity, SharedString, Subscription, Window, div, px, svg};
use nsh_core::element::text;
use peakmail_core::MailboxId;

use crate::{
    actions::{Command, commands},
    text_input::{InputChanged, TextInput},
    i18n::tr,
    icons,
    message_list::with_marks,
    popup,
    theme::{Theme, tokens},
    workspace::Workspace,
};

/// What the palette is currently a list of.
///
/// Filing a message needs a picker over folders, and a palette is already a
/// picker — one that filters as you type, ranks by subsequence, and is opened
/// by the key everybody's fingers already know. Building a second one next to
/// it would be two of the same widget disagreeing about how ranking works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteMode {
    Commands,
    /// Picking where the selected messages should go.
    Folders,
}

/// A folder the current selection could be filed into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub id: MailboxId,
    /// The path as the server spells it, which is the unambiguous name —
    /// `[Gmail]/Spam` rather than a `Spam` that could be one of three.
    pub path: SharedString,
    /// The account it belongs to, shown where the row's own name does not say.
    pub account: SharedString,
}

pub struct PaletteState {
    pub input: Entity<TextInput>,
    pub filter: String,
    pub selected: usize,
    pub mode: PaletteMode,
    _subscription: Subscription,
}

impl PaletteState {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self::in_mode(PaletteMode::Commands, tr("Type a command\u{2026}"), window, cx)
    }

    /// The palette as a folder picker.
    pub fn folders(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self::in_mode(PaletteMode::Folders, tr("Move to which folder?"), window, cx)
    }

    fn in_mode(
        mode: PaletteMode,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new(placeholder, cx));

        let subscription =
            cx.subscribe(&input, |this: &mut Workspace, _, event: &InputChanged, cx| {
                if let Some(palette) = this.palette.as_mut() {
                    palette.filter = event.0.to_string();
                    // Any change to the filter invalidates the cursor, so
                    // start back at the best match.
                    palette.selected = 0;
                }
                cx.notify();
            });

        input.update(cx, |_, cx| cx.shown_in_pane(crate::ui::panes::OVERLAY));
        let handle = input.read(cx).focus_handle.clone();
        window.focus(&handle);

        Self { input, filter: String::new(), selected: 0, mode, _subscription: subscription }
    }
}

/// Subsequence match with a score, the same shape of matcher Zed's palette
/// uses: `tf` finds "Toggle flag", and consecutive hits rank above scattered
/// ones so the obvious answer stays on top.
///
/// Scored twice and given the better of the two, because the two things that
/// make a match good pull in opposite directions. Taking the *nearest* match
/// for each letter is what makes `arch` land on "Archive"; taking the one that
/// *starts a word* is what makes `mr` mean "Mark … read" rather than the `r`
/// two letters into "Mark". A single greedy pass has to pick one and gets the
/// other wrong, so both are run and the higher score wins.
///
/// The words as they were typed are looked for as well. Neither pass finds
/// them when their letters come up earlier: `den` is in "Đến", and not in
/// the "d" of one word and the "en" of another.
fn score(needle: &str, haystack: &str) -> Option<i32> {
    best_match(needle, haystack).map(|(score, _)| score)
}

/// The score, and which characters of the haystack it was given for.
fn best_match(needle: &str, haystack: &str) -> Option<(i32, Vec<usize>)> {
    if needle.trim().is_empty() {
        return Some((0, Vec::new()));
    }

    // Typed without its accents, Vietnamese still finds what it means: "thu"
    // is how "th\u{1b0}" gets typed without an input method.
    let plain = needle.is_ascii();
    // One character for each, so that a place in here is a place in the name.
    let chars: Vec<char> = haystack
        .chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .map(|c| if plain { crate::i18n::unaccented(c) } else { c })
        .collect();
    let typed: Vec<char> = needle.trim().to_lowercase().chars().collect();

    // The last of equals is taken below, so the first place comes last.
    let whole = (0..chars.len())
        .rev()
        .filter(|&at| chars[at..].starts_with(&typed))
        .map(|at| (at..at + typed.len()).filter(|&i| !chars[i].is_whitespace()).collect());

    [walk(&typed, &chars, false), walk(&typed, &chars, true)]
        .into_iter()
        .flatten()
        .chain(whole)
        .map(|found: Vec<usize>| (worth(&found, &chars), found))
        .max_by_key(|(score, _)| *score)
}

fn starts_word(chars: &[char], at: usize) -> bool {
    at == 0 || chars[at - 1] == ' '
}

/// One pass over the haystack: where each letter typed was found.
///
/// `prefer_boundaries` takes the next match that begins a word when there is
/// one, rather than the next match of any kind.
fn walk(needle: &[char], chars: &[char], prefer_boundaries: bool) -> Option<Vec<usize>> {
    let mut from = 0usize;
    let mut found = Vec::with_capacity(needle.len());

    for &wanted in needle.iter().filter(|c| !c.is_whitespace()) {
        let nearest = (from..chars.len()).find(|&i| chars[i] == wanted)?;
        let at = match prefer_boundaries {
            true => (from..chars.len())
                .find(|&i| chars[i] == wanted && starts_word(chars, i))
                .unwrap_or(nearest),
            false => nearest,
        };
        found.push(at);
        from = at + 1;
    }

    Some(found)
}

/// How good a match is that found the letters typed in these places.
fn worth(found: &[usize], chars: &[char]) -> i32 {
    let mut last: Option<usize> = None;
    let mut total = 0;
    for &at in found {
        total += match last {
            // Adjacent characters are worth far more than distant ones.
            Some(prev) if at == prev + 1 => 8,
            Some(_) => 1,
            None => 4,
        };
        // A match at a word boundary usually means the user typed initials.
        if starts_word(chars, at) {
            total += 6;
        }
        last = Some(at);
    }
    total
}

/// The parts of a name that what was typed was found in, to be marked.
fn marks(filter: &str, name: &str) -> Vec<Range<usize>> {
    let Some((_, found)) = best_match(filter, name) else { return Vec::new() };
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (at, c) in name.char_indices().enumerate().filter(|(i, _)| found.contains(i)).map(|(_, c)| c) {
        match spans.last_mut() {
            Some(span) if span.end == at => span.end += c.len_utf8(),
            _ => spans.push(at..at + c.len_utf8()),
        }
    }
    spans
}

/// Ranks the app's own commands against the current filter.
///
/// What the palette actually shows is [`matching_in`] over this list plus
/// whatever extensions contribute; this is the built-in half, and the one the
/// ranking tests are written against.
#[cfg_attr(not(test), allow(dead_code))]
pub fn matching(filter: &str) -> Vec<(Command, i32)> {
    matching_in(commands(), filter)
}

/// The same ranking, over a list somebody else assembled.
///
/// Extension commands arrive here having been appended to the built-ins, so
/// they are ranked by the same subsequence scoring and sit in one list rather
/// than in a section of their own. A command is a command: whether it came
/// from this binary or from a component should not change how it is found.
pub fn matching_in(list: Vec<Command>, filter: &str) -> Vec<(Command, i32)> {
    let mut matches: Vec<(Command, i32)> = list
        .into_iter()
        .filter_map(|command| score(filter, &command.name).map(|s| (command, s)))
        .collect();

    // Sort by score, then by the original ordering, which is roughly
    // frequency of use — a stable sort keeps that as the tiebreak.
    matches.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    matches
}

/// The same ranking, over folders rather than commands.
///
/// Matched against the whole path, so typing `gs` finds `[Gmail]/Spam` and
/// typing `spam` finds it too.
pub fn matching_folders(
    destinations: &[Destination],
    filter: &str,
) -> Vec<(Destination, i32)> {
    let mut matches: Vec<(Destination, i32)> = destinations
        .iter()
        .filter_map(|folder| score(filter, &folder.path).map(|s| (folder.clone(), s)))
        .collect();
    matches.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    matches
}

/// How many rows the palette shows. The arrow keys wrap within this, so it
/// has to be the same number in both places.
pub const VISIBLE: usize = 12;

/// One row: a name on the left, a dimmer hint on the right.
fn row(
    theme: &Theme,
    index: usize,
    is_selected: bool,
    name: SharedString,
    hint: SharedString,
    filter: &str,
) -> crate::ui::Div {
    let marks = marks(filter, &name);
    let words = div().flex_1().min_w_0().truncate().text_color(theme.text);
    let words = match marks.is_empty() {
        true => words.child(name),
        false => words.child(with_marks(text(SharedString::default()), &name, marks, theme)),
    };
    div()
        .id(("command", index))
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .px_3()
        .min_h(px(32.))
        .flex_shrink_0()
        .rounded(px(tokens::CONTROL_RADIUS))
        .cursor_pointer()
        // Not the plain grey, which is all but that of the row under the
        // pointer: two rows looked chosen, and Enter runs one of them.
        .when(is_selected, |s| s.bg(theme.selected_row))
        .when(!is_selected, |s| s.hover(|s| s.bg(theme.hover)))
        .child(words)
        // No chip where there is nothing to put in it. A command with no
        // keystroke, or a folder with only one account to belong to, would
        // otherwise get an empty pill on every row — a column of grey blanks
        // that reads as something missing.
        .when(!hint.is_empty(), |this| {
            this.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py(px(1.))
                    .rounded(px(tokens::MENU_ROW_RADIUS))
                    .bg(theme.panel)
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .child(hint),
            )
        })
}

impl Workspace {
    pub(crate) fn render_palette(
        &mut self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl crate::ui::ViewChild + nsh_core::element::IntoElement> {
        let palette = self.palette.as_ref()?;
        let input = palette.input.clone();
        let selected = palette.selected;
        let mode = palette.mode;
        let filter = palette.filter.clone();

        // Both modes draw the same row; only what a click does differs.
        let rows: Vec<crate::ui::AnyElement> = match mode {
            PaletteMode::Commands => matching_in(self.palette_commands(), &filter)
                .into_iter()
                .take(VISIBLE)
                .enumerate()
                .map(|(ix, (command, _))| {
                    let action = command.action.boxed_clone();
                    row(theme, ix, ix == selected, command.name, crate::keys::written(&command.keystroke).into(), &filter)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.palette = None;
                            window.focus(&this.list_focus);
                            window.dispatch_action(action.boxed_clone(), cx);
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect(),

            PaletteMode::Folders => matching_folders(&self.move_destinations(), &filter)
                .into_iter()
                .take(VISIBLE)
                .enumerate()
                .map(|(ix, (folder, _))| {
                    let target = folder.id;
                    row(theme, ix, ix == selected, folder.path, folder.account, &filter)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.palette = None;
                            window.focus(&this.list_focus);
                            this.move_selection_to(target, cx);
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect(),
        };

        let empty = rows.is_empty();

        Some(
            // A full-window scrim: clicking anywhere outside dismisses, which
            // is the behaviour every palette has trained people to expect.
            popup::scrim("palette-scrim", theme)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.palette = None;
                    window.focus(&this.list_focus);
                    cx.notify();
                }))
                .pt(px(96.))
                .child(
                    popup::sheet("palette", theme)
                        .w(px(560.))
                        // Room for every row of [`VISIBLE`]: the last was cut.
                        .max_h(px(460.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2p5()
                                .px_4()
                                .h(px(48.))
                                .flex_shrink_0()
                                .border_b_1()
                                .border_color(theme.border_subtle)
                                .child(
                                    svg()
                                        .path(icons::SEARCH)
                                        .size(px(16.))
                                        .flex_shrink_0()
                                        .text_color(theme.text_faint),
                                )
                                .child(input),
                        )
                        .child(
                            div()
                                .id("palette-list")
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .p_1p5()
                                .overflow_y_scroll()
                                .when(empty, |this| {
                                    this.child(
                                        div()
                                            .px_3()
                                            .py_2()
                                            .text_color(theme.text_faint)
                                            .child(match mode {
                                                PaletteMode::Commands => tr("No matching commands"),
                                                // Distinct from "no folder
                                                // matched what you typed":
                                                // a selection spanning two
                                                // accounts has nowhere legal
                                                // to go, and saying so is
                                                // more use than an empty list.
                                                PaletteMode::Folders => {
                                                    tr("No folder this can be moved to")
                                                }
                                            }),
                                    )
                                })
                                .children(rows),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_filter_keeps_every_command_in_order() {
        let all = matching("");
        assert_eq!(all.len(), commands().len());
        assert_eq!(all[0].0.name, commands()[0].name);
    }

    #[test]
    fn subsequences_match() {
        let names: Vec<String> = matching("tf").iter().map(|(c, _)| c.name.to_string()).collect();
        assert!(names.iter().any(|n| n == "Toggle flag"), "got {names:?}");
    }

    #[test]
    fn exact_prefixes_rank_first() {
        let best = matching("arch").first().map(|(c, _)| c.name.to_string());
        assert_eq!(best.as_deref(), Some("Archive message"));
    }

    #[test]
    fn a_nearer_match_still_wins_where_it_should() {
        // The other half of the two-pass scoring. Preferring word boundaries
        // must not cost the adjacent match that makes prefixes work.
        let best = matching("mov").first().map(|(c, _)| c.name.to_string());
        assert_eq!(best.as_deref(), Some("Move to folder\u{2026}"));
    }

    #[test]
    fn folders_rank_the_same_way_commands_do() {
        let folders = [
            Destination {
                id: MailboxId(1),
                path: "[Gmail]/Spam".into(),
                account: "Work".into(),
            },
            Destination { id: MailboxId(2), path: "Archive".into(), account: "Work".into() },
        ];

        let best = matching_folders(&folders, "spam").first().map(|(d, _)| d.id);
        assert_eq!(best, Some(MailboxId(1)), "matched on the whole path, brackets and all");

        assert!(matching_folders(&folders, "zzz").is_empty());
        assert_eq!(matching_folders(&folders, "").len(), 2, "no filter shows everything");
    }

    /// The parts of `name` marked for `filter`.
    fn marked<'a>(filter: &str, name: &'a str) -> Vec<&'a str> {
        marks(filter, name).into_iter().map(|span| &name[span]).collect()
    }

    #[test]
    fn what_was_typed_is_marked_where_it_was_found() {
        assert_eq!(marked("arch", "Archive message"), ["Arch"]);
        assert_eq!(marked("tf", "Toggle flag"), ["T", "f"]);
        assert_eq!(marked("", "Archive message"), [""; 0]);
        assert_eq!(marked("  ", "Archive message"), [""; 0]);
        assert_eq!(marked("zzz", "Archive message"), [""; 0]);
    }

    #[test]
    fn a_vietnamese_name_is_marked_with_or_without_the_accents_typed() {
        let name = "Nh\u{1ead}n th\u{1b0} m\u{1edb}i \u{2014} ch\u{1ec9} h\u{1ed9}p th\u{1b0} \u{111}\u{1ebf}n";
        assert_eq!(marked("thu moi", name), ["th\u{1b0}", "m\u{1edb}i"]);
        assert_eq!(marked("th\u{1b0} m\u{1edb}i", name), ["th\u{1b0}", "m\u{1edb}i"]);
        assert_eq!(marked("den", name), ["\u{111}\u{1ebf}n"], "the word, not letters on the way to it");
    }

    #[test]
    fn a_word_that_comes_twice_is_marked_where_it_comes_first() {
        assert_eq!(marks("mark", "Priority: mark or unmark this").first(), Some(&(10..14)));
    }

    #[test]
    fn the_words_typed_beat_their_letters_scattered() {
        let whole = score("den", "Nh\u{1ead}n th\u{1b0} \u{111}\u{1ebf}n");
        assert!(whole > score("den", "\u{110}\u{e1}nh d\u{1ea5}u kh\u{f4}ng c\u{1ea7}n xem"));
    }

    #[test]
    fn nonsense_matches_nothing() {
        assert!(matching("zzzqqq").is_empty());
    }

    #[test]
    fn word_initials_beat_scattered_letters() {
        // Initials, rather than the letters merely appearing somewhere.
        //
        // Not "mr": there are now three commands of the shape "Mark … read"
        // and they score identically on it, which is the honest answer — the
        // query really is ambiguous between them. "mmr" is not.
        let best = matching("mmr").first().map(|(c, _)| c.name.to_string());
        assert_eq!(best.as_deref(), Some("Mark mailbox read"));

        // And the ambiguous one still puts a "Mark … read" command on top
        // rather than something that merely contains an m and an r.
        let best = matching("mr").first().map(|(c, _)| c.name.to_string()).unwrap_or_default();
        assert!(best.starts_with("Mark"), "got {best:?}");
        assert!(best.ends_with("read"), "got {best:?}");
    }
}
