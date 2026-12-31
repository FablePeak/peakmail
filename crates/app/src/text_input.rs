//! A single-line text field: NSH's native input, with the content kept here
//! so the rest of the app can read it, set it and hear it change.
//!
//! The editing itself — the caret, selection, clipboard, undo and the input
//! method that composes Vietnamese — is the platform's.

use std::cell::RefCell;
use std::rc::Rc;

use nsh_core::element::{self, Element as _, Interactive as _, IntoElement as _, Styled as _};

use crate::ui::{
    AnyElement, App, Context, Embed, EventEmitter, FocusHandle, Focusable, SharedString,
    WeakEntity, field_colors, set_focused, utf16_range, with_app_soon,
};

/// Emitted whenever the content changes, so an owner can re-run a query
/// without polling.
pub struct InputChanged(pub SharedString);

/// Emitted when a key asks to move off the front of the field.
///
/// A field on its own has nothing to the left of its first character, so these
/// announce something that cannot happen and nobody listens. A field with
/// something beside it does: the recipient field puts pills before the caret,
/// and backspace at the start of the token has to reach the last of them
/// rather than doing nothing.
///
/// Announced rather than acted on, because this widget has no idea what is
/// next to it.
pub enum Edge {
    /// Backspace, with the caret at the start and nothing selected.
    BackspaceAtStart,
    /// Left arrow, with the caret at the start.
    LeftAtStart,
    /// Right arrow, with the caret at the start of an *empty* field.
    ///
    /// Emptiness is the condition that makes this safe to announce rather than
    /// act on: with no text there is no caret movement being swallowed, so a
    /// field beside this one is free to treat it as its own. With text in it,
    /// right means what it always means and no event is emitted.
    RightAtStart,
}

pub struct TextInput {
    pub focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    masked: bool,
    /// Whether it is written in rather than filled in: its spelling is checked.
    prose: bool,
    /// The caret's place, in UTF-16 units, as the field last reported it.
    selection: (u32, u32),
    /// Typed, and not yet in `content`: the app hears of it when it is free,
    /// and then only of the newest.
    typed: Rc<RefCell<Option<String>>>,
    this: WeakEntity<TextInput>,
}

impl EventEmitter<InputChanged> for TextInput {}
impl EventEmitter<Edge> for TextInput {}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.set_editable();
        Self {
            focus_handle,
            content: SharedString::default(),
            placeholder: placeholder.into(),
            masked: false,
            prose: false,
            selection: (0, 0),
            typed: Rc::default(),
            this: cx.weak_entity(),
        }
    }

    /// A field whose content is drawn as bullets, for passwords and tokens.
    pub fn masked(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self { masked: true, ..Self::new(placeholder, cx) }
    }

    /// A field for words, such as a subject, with its misspellings underlined.
    pub fn prose(self) -> Self {
        Self { prose: true, ..self }
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// The short placeholder on its own, for a field built with `new`.
    pub fn set_short_placeholder(&mut self, _short: impl Into<SharedString>) {}

    /// Changes what an empty field says, after a change of language.
    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        let placeholder = placeholder.into();
        if self.placeholder != placeholder {
            self.placeholder = placeholder;
            cx.notify();
        }
    }

    pub fn set_content(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.typed.take();
        self.content = text.into();
        let end = self.content.encode_utf16().count() as u32;
        self.selection = (end, end);
        crate::ui::replace_text(&self.focus_handle, &self.content);
        cx.emit(InputChanged(self.content.clone()));
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.set_content("", cx);
    }

    pub fn select_all_text(&mut self, _cx: &mut Context<Self>) {
        let (start, end) = utf16_range(&self.content, 0..self.content.len());
        self.selection = (start, end);
        crate::ui::select_in(&self.focus_handle, start, end);
    }

    /// The native field, wired back to this state.
    fn field(&self) -> AnyElement {
        let colors = field_colors();
        let window = crate::ui::drawing_window();
        let focus = self.focus_handle.clone();
        let lost = self.focus_handle.clone();
        let changed = self.this.clone();
        let moved = self.this.clone();
        let key = self.this.clone();
        let typed = self.typed.clone();

        element::input()
            .default_value(self.content.to_string())
            .placeholder(self.placeholder.to_string())
            .placeholder_color(colors.placeholder)
            .caret_color(colors.caret)
            .selection_color(colors.selection)
            .masked(self.masked)
            // Addresses, server names, passwords and searches: nothing here
            // is for the system to correct, and only prose is for it to check.
            .auto_correct(false)
            .spell_check(self.prose && !crate::text_area::is_vietnamese(&self.content))
            .element_ref(&self.focus_handle.element())
            .w_full()
            .min_w_0()
            .on_change(move |text: &str| {
                typed.replace(Some(text.to_owned()));
                let (changed, typed) = (changed.clone(), typed.clone());
                with_app_soon(move |app: &mut App| {
                    let _ = changed.update(app, |input, cx| {
                        let Some(text) = typed.take().filter(|t| input.content.as_ref() != t) else {
                            return;
                        };
                        input.content = text.into();
                        cx.emit(InputChanged(input.content.clone()));
                        cx.notify();
                    });
                });
            })
            .on_selection_change(move |s: &element::Selection| {
                let (moved, at) = (moved.clone(), (s.start, s.end));
                with_app_soon(move |app: &mut App| {
                    let _ = moved.update(app, |input, _| input.selection = at);
                });
            })
            .on_key_down(move |event: &element::KeyEvent| {
                let (key, name) = (key.clone(), event.key.clone());
                if event.is_composing {
                    return;
                }
                with_app_soon(move |app: &mut App| {
                    let _ = key.update(app, |input, cx| {
                        if input.selection != (0, 0) {
                            return;
                        }
                        match name.as_str() {
                            "Backspace" => cx.emit(Edge::BackspaceAtStart),
                            "ArrowLeft" => cx.emit(Edge::LeftAtStart),
                            "ArrowRight" if input.content.is_empty() => cx.emit(Edge::RightAtStart),
                            _ => {}
                        }
                    });
                });
            })
            .on_focus(move || set_focused(window, Some(focus.clone())))
            .on_blur(move || crate::ui::blurred(window, &lost))
            .into_element()
    }
}

impl Embed for TextInput {
    fn embed(&self) -> AnyElement {
        crate::ui::hearing(|| self.field())
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The nearest character boundary at or before `offset`, and never past the
/// end of `text`.
///
/// Rust slices by byte, and a byte offset that lands inside a character is a
/// panic rather than an error. Rounding down rather than up keeps an edit
/// where the caret was rather than one character further on.
pub(crate) fn floor_boundary(text: &str, offset: usize) -> usize {
    let mut at = offset.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::floor_boundary;

    #[test]
    fn an_offset_inside_a_character_rounds_back_to_where_it_started() {
        // The offsets macOS can hand back, and the ones a stale selection
        // holds, are bytes into text that may have changed underneath them.
        // Every one of these would panic as a slice index.
        let text = "a\u{00e9}b";  // 'a', two bytes of 'é', 'b'
        assert_eq!(floor_boundary(text, 0), 0);
        assert_eq!(floor_boundary(text, 1), 1);
        assert_eq!(floor_boundary(text, 2), 1, "inside the accented letter");
        assert_eq!(floor_boundary(text, 3), 3);
        assert_eq!(floor_boundary(text, 4), 4, "the end");
        assert_eq!(floor_boundary(text, 40), 4, "past the end");
    }

    #[test]
    fn an_emoji_is_never_cut_in_half() {
        let text = "\u{1F680}";  // four bytes, one character
        for inside in 1..4 {
            assert_eq!(floor_boundary(text, inside), 0);
        }
        assert_eq!(floor_boundary(text, 4), 4);
    }

    #[test]
    fn nothing_can_be_asked_of_an_empty_field() {
        assert_eq!(floor_boundary("", 0), 0);
        assert_eq!(floor_boundary("", 9), 0);
    }

}
