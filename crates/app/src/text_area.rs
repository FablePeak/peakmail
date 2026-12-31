//! A multi-line text field: NSH's native input, holding the message body, a
//! signature or a note.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use nsh_core::element::{self, Element as _, Interactive as _, IntoElement as _, Styled as _};

use crate::ui::{
    AnyElement, App, Context, Embed, EventEmitter, FocusHandle, Focusable, Hsla, Image,
    ImageFormat, Pixels, SharedString, WeakEntity, byte_offset, field_colors, px, set_focused,
    utf16_range, with_app_soon,
};

/// Emitted on every content change, so an owner can react without polling.
///
/// Carries nothing: an owner that needs the text reads it from the entity,
/// and shipping a copy of the whole body on every keystroke would be waste.
pub struct AreaChanged;

/// An image was pasted into the body.
///
/// Emitted rather than handled, because a text area has no idea what to do
/// with a picture — it has no way to show one and no business attaching one.
/// The composer above it does, and this is how it finds out. A text area
/// nobody has wired this up on simply drops it, which is the same thing it did
/// before the event existed.
#[derive(Debug, Clone)]
pub struct ImagePasted(pub Image);

/// What a `TextArea` shapes with, over the window's own text style.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AreaStyle {
    pub font_family: Option<SharedString>,
    pub font_size: Option<Pixels>,
    pub line_height: Option<Pixels>,
    /// The caret and the fill behind selected text, for an area drawn on a
    /// surface that is not the window's own.
    ///
    /// The composer's body is the case these exist for: it is a white page in
    /// every theme, so the two colours cannot come from the window's palette.
    pub caret: Option<Hsla>,
    pub selection: Option<Hsla>,
    /// The text colour, when the window's default is not the right one.
    pub ink: Option<Hsla>,
}

pub struct TextArea {
    pub focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    /// In bytes of `content`, as the field last reported it.
    selected: Range<usize>,
    style: AreaStyle,
    /// The height the field never goes under.
    min_height: f32,
    /// Typed, and not yet in `content`: see `TextInput::typed`.
    typed: Rc<RefCell<Option<String>>>,
    this: WeakEntity<TextArea>,
}

impl EventEmitter<AreaChanged> for TextArea {}
impl EventEmitter<ImagePasted> for TextArea {}

impl TextArea {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.set_editable();
        focus_handle.set_multiline();
        Self {
            focus_handle,
            content: SharedString::default(),
            placeholder: placeholder.into(),
            selected: 0..0,
            style: AreaStyle::default(),
            min_height: 80.,
            typed: Rc::default(),
            this: cx.weak_entity(),
        }
    }

    pub fn set_style(&mut self, style: AreaStyle, cx: &mut Context<Self>) {
        if self.style != style {
            self.style = style;
            cx.notify();
        }
    }

    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        let placeholder = placeholder.into();
        if self.placeholder != placeholder {
            self.placeholder = placeholder;
            cx.notify();
        }
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Replaces the whole text.
    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.typed.take();
        self.content = text.into();
        self.selected = self.content.len()..self.content.len();
        crate::ui::replace_text(&self.focus_handle, &self.content);
        cx.emit(AreaChanged);
        cx.notify();
    }

    /// What is selected, as byte offsets into [`Self::text`]. Empty when
    /// there is only a caret.
    pub fn selection(&self) -> Range<usize> {
        // The text can have changed since the field last said where its caret
        // is, and an offset inside a letter is not one to cut at.
        let start = crate::text_input::floor_boundary(&self.content, self.selected.start);
        let end = crate::text_input::floor_boundary(&self.content, self.selected.end).max(start);
        start..end
    }

    /// Selects a range, for an owner that has just put something there and
    /// wants it seen.
    pub fn select(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let start = crate::text_input::floor_boundary(&self.content, range.start);
        let end = crate::text_input::floor_boundary(&self.content, range.end).max(start);
        self.selected = start..end;
        let (start, end) = utf16_range(&self.content, start..end);
        crate::ui::select_in(&self.focus_handle, start, end);
        cx.notify();
    }

    /// Puts the caret at the very start, where a reply wants it — above the
    /// quoted text rather than after it.
    pub fn move_to_start(&mut self, cx: &mut Context<Self>) {
        self.select(0..0, cx);
    }

    fn field(&self) -> AnyElement {
        let colors = field_colors();
        let window = crate::ui::drawing_window();
        let focus = self.focus_handle.clone();
        let lost = self.focus_handle.clone();
        let changed = self.this.clone();
        let moved = self.this.clone();
        let pasted = self.this.clone();

        let typed = self.typed.clone();

        let mut field = element::input()
            .multiline(true)
            // Underlined and left as typed. Windows also puts other words in
            // place of what it takes for a mistake, and goes by the keyboard's
            // language: Vietnamese has mistakes in it for as long as none of
            // its own letters are written.
            .spell_check(!is_vietnamese(&self.content))
            .auto_correct(cfg!(target_os = "macos") && !is_vietnamese(&self.content))
            .default_value(self.content.to_string())
            .placeholder(self.placeholder.to_string())
            .placeholder_color(colors.placeholder)
            .caret_color(self.style.caret.unwrap_or(colors.caret))
            .selection_color(self.style.selection.unwrap_or(colors.selection))
            .element_ref(&self.focus_handle.element())
            .w_full()
            .flex_grow(1.)
            .min_h(px(self.min_height))
            .on_change(move |text: &str| {
                typed.replace(Some(text.to_owned()));
                let (changed, typed) = (changed.clone(), typed.clone());
                with_app_soon(move |app: &mut App| {
                    let _ = changed.update(app, |area, cx| {
                        let Some(text) = typed.take().filter(|t| area.content.as_ref() != t) else {
                            return;
                        };
                        area.content = text.into();
                        cx.emit(AreaChanged);
                        cx.notify();
                    });
                });
            })
            .on_selection_change(move |s: &element::Selection| {
                let (moved, start, end) = (moved.clone(), s.start, s.end);
                with_app_soon(move |app: &mut App| {
                    let _ = moved.update(app, |area, _| {
                        area.selected =
                            byte_offset(&area.content, start)..byte_offset(&area.content, end);
                    });
                });
            })
            .on_paste(move |event: &element::PasteEvent| {
                let Some(image) = event
                    .files
                    .iter()
                    .find_map(|f| ImageFormat::of(&f.mime).map(|format| (format, f.data.clone())))
                else {
                    return;
                };
                let pasted = pasted.clone();
                with_app_soon(move |app: &mut App| {
                    let _ = pasted.update(app, |_, cx| {
                        cx.emit(ImagePasted(Image::from_bytes(image.0, image.1)));
                    });
                });
            })
            .on_focus(move || set_focused(window, Some(focus.clone())))
            .on_blur(move || crate::ui::blurred(window, &lost));
        if let Some(size) = self.style.font_size {
            field = field.text_size(size);
        }
        if let Some(line) = self.style.line_height {
            field = field.line_height(line);
        }
        if let Some(ink) = self.style.ink {
            field = field.text_color(ink);
        }
        if let Some(family) = &self.style.font_family {
            field = field.font_family(family.clone());
        }
        field.into_element()
    }
}

/// Whether a text has letters that only Vietnamese is written with.
///
/// Windows checks the spelling by the keyboard's language, and Vietnamese is
/// typed on an English one, through an input method: every word of it would be
/// underlined.
pub(crate) fn is_vietnamese(text: &str) -> bool {
    text.chars().any(|c| matches!(c, 'ơ' | 'Ơ' | 'ư' | 'Ư' | '\u{1ea0}'..='\u{1ef9}'))
}

impl Embed for TextArea {
    fn embed(&self) -> AnyElement {
        crate::ui::hearing(|| self.field())
    }
}

impl Focusable for TextArea {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::is_vietnamese;

    #[test]
    fn vietnamese_is_told_by_letters_no_other_language_has() {
        for text in ["Chào anh, tôi gửi lại báo cáo.", "Cảm ơn", "ƯU TIÊN"] {
            assert!(is_vietnamese(text), "{text}");
        }
        for text in ["", "Thanks, see you at 9.", "Voilà, ça a été déjà vu", "Đorđe är från Malmö, să vii"] {
            assert!(!is_vietnamese(text), "{text}");
        }
    }
}
