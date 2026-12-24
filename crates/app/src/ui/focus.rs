//! Keyboard focus.

use std::cell::Cell;
use std::rc::Rc;

use nsh_core::element::ElementRef;

use super::{App, Window, app, window};

/// A place the keyboard can be.
#[derive(Clone)]
pub struct FocusHandle(Rc<Handle>);

struct Handle {
    id: u64,
    element: ElementRef,
    /// The key context that applies while the keyboard is here, besides the
    /// window's own.
    context: Cell<Option<&'static str>>,
    /// A text field, which keeps the keys that edit text for itself.
    editable: Cell<bool>,
    /// A field of many lines, which also keeps Enter and the up and down
    /// arrows.
    multiline: Cell<bool>,
}

impl FocusHandle {
    pub(super) fn new() -> Self {
        Self(Rc::new(Handle {
            id: app::next_id(),
            element: window::new_element_ref(),
            context: Cell::new(None),
            editable: Cell::new(false),
            multiline: Cell::new(false),
        }))
    }

    pub(super) fn id(&self) -> u64 {
        self.0.id
    }

    pub(crate) fn element(&self) -> ElementRef {
        self.0.element
    }

    pub(super) fn context(&self) -> Option<&'static str> {
        self.0.context.get()
    }

    /// Returns whether it was not the context before.
    pub fn set_context(&self, context: &'static str) -> bool {
        self.0.context.replace(Some(context)) != Some(context)
    }

    pub(super) fn editable(&self) -> bool {
        self.0.editable.get()
    }

    pub(crate) fn set_editable(&self) {
        self.0.editable.set(true);
    }

    pub(super) fn multiline(&self) -> bool {
        self.0.multiline.get()
    }

    pub(crate) fn set_multiline(&self) {
        self.0.multiline.set(true);
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        window.is_focused(self)
    }
}

/// A view that has somewhere to put the keyboard.
// Said by each view with a keyboard of its own; nothing is generic over it.
#[allow(dead_code)]
pub trait Focusable {
    fn focus_handle(&self, cx: &App) -> FocusHandle;
}
