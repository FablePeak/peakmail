//! Actions and the keys that send them.
//!
//! A binding names a key, an action and the context it applies in. NSH binds
//! keys per window, so each window binds the ones that apply where its
//! keyboard is now, and binds again when the keyboard moves.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::window::{self, WindowId};
use super::{App, Window};

/// Something the user can ask for, by key, menu or palette.
pub trait Action: Any {
    fn boxed_clone(&self) -> Box<dyn Action>;
    fn as_any(&self) -> &dyn Any;
}

/// Defines actions that carry nothing.
#[macro_export]
macro_rules! actions {
    ($group:ident, [$($(#[$doc:meta])* $name:ident),* $(,)?]) => {
        $(
            $(#[$doc])*
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct $name;

            impl $crate::ui::Action for $name {
                fn boxed_clone(&self) -> Box<dyn $crate::ui::Action> {
                    Box::new(*self)
                }
                fn as_any(&self) -> &dyn std::any::Any {
                    self
                }
            }
        )*
    };
}

/// One row of the key table.
pub struct KeyBinding {
    /// As NSH writes it: `mod+shift+n`. Two keys in a row are split by a space.
    pub(crate) stroke: String,
    pub(crate) action: Box<dyn Action>,
    pub(crate) context: Option<&'static str>,
}

impl KeyBinding {
    pub fn new(stroke: &str, action: impl Action, context: Option<&'static str>) -> Self {
        let stroke = stroke.split(' ').map(native_stroke).collect::<Vec<_>>().join(" ");
        Self { stroke, action: Box::new(action), context }
    }
}

/// `cmd-shift-n` as NSH writes it, `mod+shift+n`.
pub fn native_stroke(stroke: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut rest = stroke;
    while let Some((modifier, after)) = rest.split_once('-') {
        let modifier = match modifier {
            "cmd" if cfg!(target_os = "macos") => "cmd",
            "cmd" => "mod",
            "ctrl" => "ctrl",
            "alt" => "alt",
            "shift" => "shift",
            _ => break,
        };
        parts.push(modifier);
        rest = after;
    }
    parts.push(match rest {
        "+" => "plus",
        key => key,
    });
    parts.join("+")
}

/// A key a window binds, and what it can lead to.
pub(super) struct Active {
    pub(super) stroke: String,
    /// The key as the table writes it, for [`pressed`].
    pub(super) keys: String,
}

/// Whether a text field does something of its own with this key.
fn edits(stroke: &str, multiline: bool) -> bool {
    let key = stroke.rsplit('+').next().unwrap_or(stroke);
    let command = stroke.contains("mod+") || stroke.contains("ctrl+") || stroke.contains("cmd+");
    if command && stroke.contains("shift+") {
        // Selecting by word, redoing, pasting as plain text. The rest are the
        // app's: discarding a draft is asked for from inside its text. Not
        // with `a`: one shift too many while selecting a search would mark a
        // whole mailbox read.
        matches!(key, "a" | "z" | "v" | "left" | "right")
    } else if command {
        matches!(key, "a" | "c" | "v" | "x" | "z" | "backspace" | "delete" | "left" | "right")
    } else {
        matches!(key, "home" | "end" | "left" | "right" | "backspace" | "delete" | "space")
            || (multiline && matches!(key, "enter" | "up" | "down" | "pageup" | "pagedown"))
            || key.chars().count() == 1
    }
}

/// The contexts in force in a window, nearest first, and whether the keyboard
/// is in a text field, and if so whether one of many lines.
fn contexts(window: WindowId) -> (Vec<Option<&'static str>>, Option<bool>) {
    let focused = window::focused(window);
    let mut chain = Vec::new();
    if let Some(context) = focused.as_ref().and_then(|f| f.context()) {
        chain.push(Some(context));
    }
    chain.push(Some(window::window_context(window)));
    chain.push(None);
    (chain, focused.filter(|f| f.editable()).map(|f| f.multiline()))
}

/// The binding a key has in this window now: the nearest context wins, and in
/// one context the row written last.
fn binding_for<'a>(app: &'a App, window: WindowId, keys: &str) -> Option<&'a KeyBinding> {
    let (chain, editing) = contexts(window);
    if editing.is_some_and(|many| edits(keys.split(' ').next().unwrap_or(keys), many)) {
        return None;
    }
    chain
        .iter()
        .find_map(|context| app.keymap.iter().rev().find(|b| b.context == *context && b.stroke == keys))
}

pub(super) fn active_bindings(app: &App, window: WindowId) -> Vec<Active> {
    let (chain, editing) = contexts(window);
    let mut out: Vec<Active> = Vec::new();
    for binding in app.keymap.iter().filter(|b| chain.contains(&b.context)) {
        let first = binding.stroke.split(' ').next().unwrap_or_default();
        if editing.is_some_and(|many| edits(first, many)) || out.iter().any(|a| a.stroke == first) {
            continue;
        }
        if !bindable(first) {
            continue;
        }
        out.push(Active { stroke: first.to_owned(), keys: first.to_owned() });
    }
    out
}

/// Whether NSH lets an app have this key here. It keeps the ones the system
/// quits and closes windows with.
fn bindable(stroke: &str) -> bool {
    let os = nsh_core::element::os();
    match nsh_core::keymap::Keystroke::parse_with(stroke, cfg!(target_os = "macos")) {
        Ok(parsed) => parsed.reserved(os).is_none(),
        Err(error) => {
            log::warn!("cannot bind {stroke:?}: {error}");
            false
        }
    }
}

thread_local! {
    /// The first key of a two-key binding, waiting for its second.
    static PENDING: RefCell<HashMap<u64, (String, Instant)>> = RefCell::new(HashMap::new());
}

/// A bound key was pressed.
pub(super) fn pressed(app: &mut App, window: WindowId, keys: &str) {
    let pending = PENDING.with(|p| p.borrow_mut().remove(&window.0));
    if let Some((first, at)) = pending
        && at.elapsed() < Duration::from_secs(1)
        && let Some(binding) = binding_for(app, window, &format!("{first} {keys}"))
    {
        let action = binding.action.boxed_clone();
        dispatch(app, window, action.as_ref());
        return;
    }
    if let Some(binding) = binding_for(app, window, keys) {
        let action = binding.action.boxed_clone();
        dispatch(app, window, action.as_ref());
        return;
    }
    let prefix = format!("{keys} ");
    if app.keymap.iter().any(|b| b.stroke.starts_with(&prefix)) {
        PENDING.with(|p| p.borrow_mut().insert(window.0, (keys.to_owned(), Instant::now())));
    }
}

/// Runs the handler the window's view gave this action: the one of the form
/// the keyboard is in, or else the window's own. Never another form's.
pub(super) fn dispatch(app: &mut App, window: WindowId, action: &dyn Action) {
    let kind: TypeId = action.as_any().type_id();
    let focused = window::focused(window).map(|f| f.id());
    let call = app.windows.get(&window.0).and_then(|slot| {
        let mut handlers = slot.actions.iter().rev().filter(|e| e.action == kind);
        handlers
            .clone()
            .find(|e| focused.is_some_and(|id| e.fields.contains(&id)))
            .or_else(|| handlers.find(|e| e.fields.is_empty()))
            .map(|e| e.call.clone())
    });
    match call {
        Some(call) => call(action, &mut Window::new(window), app),
        None => super::global_actions::run(app, action),
    }
}

#[cfg(test)]
mod tests {
    use super::edits;

    #[test]
    fn a_field_keeps_its_own_keys_and_leaves_the_apps() {
        for kept in ["mod+a", "mod+backspace", "mod+shift+left", "mod+shift+z", "mod+shift+a", "a", "backspace"] {
            assert!(edits(kept, true), "{kept}");
        }
        // Discarding a draft, opening Clients, sending.
        for given in ["mod+shift+backspace", "mod+shift+c", "mod+enter"] {
            assert!(!edits(given, true), "{given}");
        }
    }
}
