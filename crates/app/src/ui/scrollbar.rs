//! The scroll bar of every list and scroll view.
//!
//! NSH can draw one of its own, which the window moves by itself: the content
//! goes to the new place at once and the rows for it are asked for after. That
//! is right for a wheel, whose next few steps are rows already made. Dragging
//! the thumb down fifty thousand messages passes sixty of them for every pixel,
//! so by the time the rows for one place were there the list was at another,
//! and it stayed empty until the thumb was let go.
//!
//! This one asks for the scroll from where the rows are made, and the place
//! and its rows reach the screen together.

use std::cell::Cell;

use nsh_base::{ScrollbarLook, ScrollbarMode, ScrollbarMotion, ScrollbarTheme, set_scrollbar_theme};
use nsh_core::element::{Style, StyleRefinement, Styled as _};
use nsh_core::geometry::px;

use super::Hsla;

/// Wide enough to catch with the pointer; the thumb in it is thinner.
const TRACK: f32 = 14.;
/// Short enough to say where it is in a long list, long enough to take hold of.
pub(super) const SHORTEST: f32 = 36.;
/// How long it stays after the last scroll, and how long it then takes to go,
/// in milliseconds.
pub(super) const STAYS: f64 = 700.;
pub(super) const FADES: f64 = 300.;

thread_local! {
    static INK: Cell<Option<Hsla>> = const { Cell::new(None) };
}

/// The colour of a thumb.
pub(super) fn ink() -> Hsla {
    INK.get().unwrap_or_else(nsh_core::color::transparent_black)
}

/// Where a bar lies over what it scrolls.
pub(super) fn track_style<S: nsh_core::element::Styled>(bar: S) -> S {
    bar.absolute().top_0().bottom_0().right_0().w(px(TRACK)).p(px(2.))
}

/// Draws every scroll bar in `ink`, a theme's text color.
pub fn set_scrollbar_color(ink: Hsla) {
    let mut look = ScrollbarLook::default();
    let ink = ink.opacity(0.45);
    INK.set(Some(ink));
    look.style = Style::from(track_style(StyleRefinement::default()));
    look.thumb_class = Some("self-end w-1 rounded-full group-hover:w-2 active:w-2".into());
    look.thumb_style = Style::from(StyleRefinement::default().bg(ink));

    let mut motion = ScrollbarMotion::default();
    motion.idle = STAYS;
    motion.exit = FADES;

    let mut theme = ScrollbarTheme::default();
    theme.mode = ScrollbarMode::Hover;
    theme.motion = motion;
    theme.min_thumb_length = px(SHORTEST);
    theme.vertical = Some(look);
    set_scrollbar_theme(Some(theme));
}
