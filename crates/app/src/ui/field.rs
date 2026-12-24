//! What the app's text fields need from the rest of this layer.

use std::cell::Cell;
use std::ops::Range;

use nsh_core::color::Hsla;

use super::window::{self, WindowId};
use super::app::{BackgroundExecutor, spawn_local};
use super::{App, FocusHandle, app};

/// The colours a native field draws with, taken from the theme.
#[derive(Clone, Copy)]
pub struct FieldColors {
    pub placeholder: Hsla,
    pub caret: Hsla,
    pub selection: Hsla,
    /// Whether they sit on a dark ground: the title bars follow.
    pub dark: bool,
}

thread_local! {
    static COLORS: Cell<Option<FieldColors>> = const { Cell::new(None) };
}

thread_local! {
    static FOLLOW_SYSTEM: Cell<bool> = const { Cell::new(false) };
}

/// Says whether the windows take light or dark from the system rather than
/// from the palette's own ground.
pub fn set_follow_system(follow: bool) {
    FOLLOW_SYSTEM.with(|f| f.set(follow));
}

pub fn follows_system() -> bool {
    FOLLOW_SYSTEM.with(Cell::get)
}

pub fn set_field_colors(colors: FieldColors) {
    COLORS.with(|c| c.set(Some(colors)));
}

pub fn field_colors() -> FieldColors {
    let grey = Hsla { h: 0., s: 0., l: 0.5, a: 1. };
    COLORS.with(|c| c.get()).unwrap_or(FieldColors {
        placeholder: grey,
        caret: grey,
        selection: grey.opacity(0.3),
        dark: false,
    })
}

/// Puts `text` in the field `focus` names in place of all it holds. Nothing
/// happens before the field is on screen: it starts with what it is given
/// then.
///
/// The field keeps its own text, and only this changes it. Binding the text to
/// what was last typed would hand each letter back to the field, and NSH takes
/// a value for as new as the moment it arrives: with keys coming in faster than
/// the app draws, the one before last would undo the last. An input method such
/// as UniKey sends several at once.
pub fn replace_text(focus: &FocusHandle, text: &str) {
    let element = focus.element();
    if element.node().is_some() {
        element.commit_composition();
        element.set_selection(0, i32::MAX as u32);
        element.insert_text(text);
    }
}

/// Selects a range of a field, in UTF-16 units, once the field is there.
///
/// In a window still opening it is not, for a few frames: a reply's caret,
/// put above the quote before the composer was drawn, used to end up below it.
pub fn select_in(focus: &FocusHandle, start: u32, end: u32) {
    let element = focus.element();
    spawn_local(async move {
        for _ in 0..60 {
            if element.node().is_some() {
                element.set_selection(start, end);
                return;
            }
            BackgroundExecutor.timer(std::time::Duration::from_millis(16)).await;
        }
    })
    .detach();
}

/// Lends the app to `f`, now or on the next turn.
pub fn with_app_soon(f: impl FnOnce(&mut App) + 'static) {
    app::run_soon(f);
}

/// The keyboard left `handle` in `window`.
pub fn blurred(window: WindowId, handle: &FocusHandle) {
    if window::focused(window).is_some_and(|f| f.id() == handle.id()) {
        window::set_focused(window, None);
    }
}

pub fn set_focused(window: WindowId, handle: Option<FocusHandle>) {
    window::set_focused(window, handle);
}

pub fn drawing_window() -> WindowId {
    window::drawing_window()
}

/// A byte range of `text` as the UTF-16 units a native field counts in.
pub fn utf16_range(text: &str, range: Range<usize>) -> (u32, u32) {
    let at = |offset: usize| {
        text[..crate::text_input::floor_boundary(text, offset)].encode_utf16().count() as u32
    };
    (at(range.start), at(range.end))
}

/// The byte offset of the `units`th UTF-16 unit of `text`.
pub fn byte_offset(text: &str, units: u32) -> usize {
    let mut seen = 0;
    for (at, c) in text.char_indices() {
        if seen >= units {
            return at;
        }
        seen += c.len_utf16() as u32;
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_cross_between_bytes_and_utf16_units() {
        // Vietnamese composed letters are two or three bytes and one unit; an
        // emoji is four bytes and two units.
        let text = "Hộp \u{1F680}!";
        for (byte, c) in text.char_indices() {
            let (start, _) = utf16_range(text, byte..byte + c.len_utf8());
            assert_eq!(byte_offset(text, start), byte);
        }
        assert_eq!(byte_offset(text, 99), text.len());
    }
}
