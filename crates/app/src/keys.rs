//! Keystrokes, spelled for the platform they are pressed on.
//!
//! The keymaps are written once, the way a Mac has them, and everything that
//! binds or shows a keystroke goes through here. On a Mac that changes
//! nothing. Elsewhere `cmd` becomes `ctrl`, which is most of the answer but
//! not all of it: a Mac has both keys and PeakMail uses both, so a few `ctrl`
//! chords would land on top of a `cmd` one. Those move, and the list of them
//! is [`elsewhere`].
//!
//! Text fields are the other exception. What `ctrl` does in one is not what
//! `cmd` does — it moves by a word rather than a line — so `text_area.rs` and
//! `text_input.rs` each have a second set of keys instead of a translation.

use std::borrow::Cow;

use crate::ui::Action;

/// A keystroke from one of the keymaps, as this platform has it.
pub fn native(mac: &str) -> Cow<'_, str> {
    match cfg!(target_os = "macos") {
        true => Cow::Borrowed(mac),
        false => Cow::Owned(elsewhere(mac)),
    }
}

/// The same keystroke on a keyboard with no Command key.
///
/// Built on every platform rather than only where it is used, so the test
/// that no two commands end up on one chord runs on a Mac as well.
fn elsewhere(mac: &str) -> String {
    match mac {
        // `cmd-n` and the composer's neighbours want these two.
        "ctrl-n" => "alt-down".into(),
        "ctrl-p" => "alt-up".into(),
        // GNOME keeps ctrl-alt-t for a terminal, and ctrl-alt-d for showing
        // the desktop; neither would ever arrive.
        "cmd-alt-t" => "ctrl-shift-t".into(),
        "cmd-alt-d" => "ctrl-shift-l".into(),
        "ctrl-cmd-f" => "f11".into(),
        // Windows quits with alt-f4 and hands ctrl-q to nobody.
        "cmd-q" if cfg!(windows) => "alt-f4".into(),
        _ => mac.replace("cmd-", "ctrl-"),
    }
}

/// A keystroke as it is written in a sentence or on a button: `⌘⇧C` on a
/// Mac, `Ctrl+Shift+C` elsewhere.
pub fn label(mac: &str) -> String {
    match cfg!(target_os = "macos") {
        true => symbols(mac),
        false => spelled(&elsewhere(mac)),
    }
}

/// A keystroke that is already this platform's own, as it is written on a
/// button: `ctrl-shift-c` is `Ctrl+Shift+C`. Keys pressed one after another
/// stay apart.
pub fn written(native: &str) -> String {
    if native.is_empty() {
        return String::new();
    }
    native
        .split(' ')
        .map(|key| match cfg!(target_os = "macos") {
            true => symbols(key),
            false => spelled(key),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn symbols(keystroke: &str) -> String {
    parts(keystroke)
        .map(|part| match part {
            "cmd" => "\u{2318}".to_string(),
            "shift" => "\u{21e7}".to_string(),
            "alt" => "\u{2325}".to_string(),
            "ctrl" => "\u{2303}".to_string(),
            "enter" => "\u{21a9}".to_string(),
            key => key.to_uppercase(),
        })
        .collect()
}

fn spelled(keystroke: &str) -> String {
    parts(keystroke)
        .map(|part| {
            let mut letters = part.chars();
            match letters.next() {
                Some(first) => first.to_uppercase().chain(letters).collect::<String>(),
                None => "-".to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// `cmd-shift-c` in its pieces. The key can itself be a dash, as in `cmd--`,
/// and then the last piece is empty rather than missing.
fn parts(keystroke: &str) -> impl Iterator<Item = &str> {
    let (modifiers, key) = match keystroke.strip_suffix("--") {
        Some(modifiers) => (modifiers, ""),
        None => keystroke.rsplit_once('-').unwrap_or(("", keystroke)),
    };
    modifiers.split('-').filter(|part| !part.is_empty()).chain(std::iter::once(key))
}

/// [`crate::ui::KeyBinding`], by way of [`native`].
///
/// The same name and the same arguments, so a keymap imports this one and
/// reads exactly as it did.
pub struct KeyBinding;

impl KeyBinding {
    #[allow(clippy::new_ret_no_self)]
    pub fn new<A: Action>(
        keystroke: &str,
        action: A,
        context: Option<&'static str>,
    ) -> crate::ui::KeyBinding {
        crate::ui::KeyBinding::new(&native(keystroke), action, context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_native_keystroke_is_written_as_on_a_keyboard() {
        assert_eq!(written("ctrl-shift-c"), "Ctrl+Shift+C");
        assert_eq!(written("tab"), "Tab");
        assert_eq!(written("g g"), "G G");
        assert_eq!(written(""), "");
    }

    #[test]
    fn command_is_control_where_there_is_no_command() {
        assert_eq!(elsewhere("cmd-shift-n"), "ctrl-shift-n");
        assert_eq!(elsewhere("cmd--"), "ctrl--");
        assert_eq!(elsewhere("j"), "j");
        assert_eq!(elsewhere("g g"), "g g");
    }

    #[test]
    fn a_label_is_written_the_way_the_platform_writes_one() {
        assert_eq!(symbols("cmd-shift-c"), "\u{2318}\u{21e7}C");
        assert_eq!(symbols("cmd-enter"), "\u{2318}\u{21a9}");
        assert_eq!(symbols("cmd-1"), "\u{2318}1");
        assert_eq!(spelled("ctrl-shift-c"), "Ctrl+Shift+C");
        assert_eq!(spelled("ctrl-enter"), "Ctrl+Enter");
        assert_eq!(spelled("ctrl--"), "Ctrl+-");
    }

    /// Two keystrokes that are different on a Mac must not become one
    /// elsewhere, or whichever was bound second silently wins.
    ///
    /// Read out of the source, as the test in `actions.rs` does, because a
    /// `KeyBinding` will not say what it was built from. Contexts are not
    /// compared: most of these nest inside each other, so a clash across two
    /// of them is still a command somebody cannot reach.
    #[test]
    fn no_two_commands_land_on_one_chord() {
        let mut taken = std::collections::BTreeMap::<String, (String, String)>::new();
        let sources = [include_str!("actions.rs"), include_str!("menus.rs")];
        let mut seen = 0;

        for source in sources {
            let source = source.replace("\r\n", "\n");
            let keymap = source.split_once("pub fn bind_keys").expect("a keymap").1;
            let keymap = keymap.split_once("\n}\n").expect("the end of it").0;
            for piece in keymap.split("::new(\"").skip(1) {
                let (mac, rest) = piece.split_once("\", ").expect("a keystroke");
                let action = rest.split(',').next().expect("an action").to_string();
                seen += 1;

                let here = (mac.to_string(), action);
                if let Some(other) = taken.insert(elsewhere(mac), here.clone()) {
                    assert!(
                        other.0 == here.0 || other.1 == here.1,
                        "{other:?} and {here:?} are both {}",
                        elsewhere(mac),
                    );
                }
            }
        }
        assert!(seen > 100, "the parse found {seen}, so it is not checking anything");
    }
}
