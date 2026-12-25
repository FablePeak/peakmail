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

/// The contexts to look a key up in, nearest first.
fn chain(focused: Option<&'static str>, window: &'static str) -> Vec<Option<&'static str>> {
    let mut chain: Vec<_> = focused.into_iter().map(Some).collect();
    // Pressing a folder takes the keyboard to the folders and shows a message
    // selected: a key the folders have no use for, like Delete, is for it.
    if focused == Some("Sidebar") {
        chain.push(Some("MessageList"));
    }
    chain.extend([Some(window), None]);
    chain
}

/// The contexts in force in a window, nearest first, and whether the keyboard
/// is in a text field, and if so whether one of many lines.
fn contexts(window: WindowId) -> (Vec<Option<&'static str>>, Option<bool>) {
    let focused = window::focused(window);
    let chain = chain(focused.as_ref().and_then(|f| f.context()), window::window_context(window));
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

/// Whether the last Backspace was an input method taking back a letter to put
/// an accented one in its place, rather than somebody pressing the key.
#[cfg(windows)]
static REWROTE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Asks that once of the Backspace now being handled.
///
/// Vietnamese input methods (VKey, UniKey, EVKey) send a Backspace and the new
/// letter as text, wherever the keyboard is. In the message list, where letters
/// are shortcuts, `e` twice to archive two messages came out as `ê`: the first
/// was archived and the second deleted.
pub(super) fn rewrote_a_letter() -> bool {
    #[cfg(windows)]
    return REWROTE.swap(false, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(windows))]
    false
}

/// Has an input method forget the letter that was just a shortcut.
///
/// It took it for the start of a word, and would put the next one together
/// with it: the second `e` never came. A key that is none, which nothing binds
/// and which types nothing, ends the word.
#[cfg(windows)]
pub(super) fn end_the_word(stroke: &str) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    };

    /// Unassigned, and left alone by everyone for this.
    const NO_KEY: u16 = 0xE8;

    if !types_a_letter(stroke) {
        return;
    }
    let press = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: NO_KEY, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    };
    let presses = [press(0), press(KEYEVENTF_KEYUP)];
    // SAFETY: two whole events, and their size as the call wants it.
    unsafe { SendInput(2, presses.as_ptr(), size_of::<INPUT>() as i32) };
}

/// See the other one.
#[cfg(not(windows))]
pub(super) fn end_the_word(_: &str) {}

/// Whether a key would type a letter, if it were not a shortcut.
#[cfg(any(windows, test))]
fn types_a_letter(stroke: &str) -> bool {
    let key = stroke.strip_prefix("shift+").unwrap_or(stroke);
    key.len() == 1 && key.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Starts looking at each Backspace as a window takes it, which is the only
/// place what comes behind it can be seen: NSH says which key it was, later and
/// on another thread.
#[cfg(not(windows))]
pub(super) fn watch_input_method() {}

/// See the other one.
#[cfg(windows)]
pub(super) fn watch_input_method() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, SetWindowsHookExW, WH_GETMESSAGE,
    };

    /// The thread the windows belong to, once it is watched.
    static WATCHED: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn ours(window: HWND, thread: LPARAM) -> i32 {
        // SAFETY: plain questions about a window the enumeration just named,
        // and `thread` is the caller's local, alive until it returns.
        unsafe {
            let mut owner = 0;
            let id = GetWindowThreadProcessId(window, &mut owner);
            if owner != GetCurrentProcessId() || IsWindowVisible(window) == 0 {
                return 1;
            }
            *(thread as *mut u32) = id;
        }
        0
    }

    if WATCHED.load(Ordering::Relaxed) != 0 {
        return;
    }
    let mut thread = 0u32;
    // SAFETY: `ours` writes to `thread` only during the call, and a hook on
    // one of this program's own threads needs no module.
    unsafe {
        EnumWindows(Some(ours), &raw mut thread as LPARAM);
        if thread != 0
            && !SetWindowsHookExW(WH_GETMESSAGE, Some(taking), std::ptr::null_mut(), thread).is_null()
        {
            WATCHED.store(thread, Ordering::Relaxed);
        }
    }
}

/// A message is being handed to a window.
#[cfg(windows)]
unsafe extern "system" fn taking(code: i32, removed: usize, message: isize) -> isize {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_BACK;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CallNextHookEx, MSG, PM_REMOVE, WM_KEYDOWN};

    // SAFETY: for this hook, and a code that is not negative, the last
    // argument is the message about to be handed over.
    unsafe {
        if code >= 0 && removed == PM_REMOVE as usize {
            let message = &*(message as *const MSG);
            if message.message == WM_KEYDOWN && message.wParam == usize::from(VK_BACK) {
                REWROTE.store(text_is_next(), std::sync::atomic::Ordering::Relaxed);
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, removed, message)
    }
}

/// Whether the next key press waiting for this thread is a character sent as
/// text. An input method sends the new letter with the Backspace, so it is
/// right behind it.
#[cfg(windows)]
fn text_is_next() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW, WM_KEYDOWN};

    // SAFETY: a look at this thread's own queue that takes nothing from it,
    // into a local that is all plain numbers.
    unsafe {
        let mut next: MSG = std::mem::zeroed();
        PeekMessageW(&mut next, std::ptr::null_mut(), WM_KEYDOWN, WM_KEYDOWN, PM_NOREMOVE) != 0
            && is_text(next.wParam)
    }
}

/// Whether a key press carries a character instead of naming a key. The low
/// half says so; the character may be in the high one.
#[cfg(windows)]
fn is_text(wparam: usize) -> bool {
    wparam as u16 == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_PACKET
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
    use super::{chain, edits};

    #[test]
    fn delete_reaches_the_selected_message_from_the_folders() {
        assert_eq!(
            chain(Some("Sidebar"), "PeakMail"),
            [Some("Sidebar"), Some("MessageList"), Some("PeakMail"), None],
            "after what the folders do with it themselves"
        );
        assert_eq!(chain(Some("MessageList"), "PeakMail"), [Some("MessageList"), Some("PeakMail"), None]);
        assert_eq!(chain(None, "PeakMail"), [Some("PeakMail"), None], "nowhere in particular, no message goes");
    }

    #[test]
    fn a_field_keeps_its_own_keys_and_leaves_the_apps() {
        for kept in ["mod+a", "mod+backspace", "mod+shift+left", "mod+shift+z", "mod+shift+a", "a", "backspace", "delete"] {
            assert!(edits(kept, true), "{kept}");
        }
        // Discarding a draft, opening Clients, sending.
        for given in ["mod+shift+backspace", "mod+shift+c", "mod+enter"] {
            assert!(!edits(given, true), "{given}");
        }
    }

    #[test]
    fn only_a_letter_starts_a_word() {
        assert!(super::types_a_letter("e") && super::types_a_letter("shift+g"));
        for none in ["mod+a", "delete", "1", "/", "shift+down"] {
            assert!(!super::types_a_letter(none), "{none}");
        }
    }

    /// What is waiting behind a Backspace is read from the real queue, past
    /// the release of the Backspace itself.
    #[cfg(windows)]
    #[test]
    fn a_backspace_that_rewrites_a_letter_is_told_from_one_that_was_pressed() {
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_PACKET};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MSG, PM_REMOVE, PeekMessageW, PostThreadMessageW, WM_KEYDOWN, WM_KEYUP,
        };

        let take = || unsafe {
            let mut msg: MSG = std::mem::zeroed();
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0
        };
        let send = |message, key: usize| {
            assert_ne!(unsafe { PostThreadMessageW(GetCurrentThreadId(), message, key, 0) }, 0);
        };
        while take() {}

        assert!(!super::text_is_next(), "nothing behind it");
        send(WM_KEYUP, VK_BACK.into());
        assert!(!super::text_is_next(), "only its own release");
        send(WM_KEYDOWN, usize::from(VK_PACKET) | 0xEA << 16);
        assert!(super::text_is_next(), "an accented letter, sent as text");
        while take() {}
        send(WM_KEYDOWN, VK_BACK.into());
        assert!(!super::text_is_next(), "Backspace held down");
        while take() {}
    }
}
