//! The app's own icons, compiled into the binary.
//!
//! A table of `include_str!` rather than files read at run time: an icon that
//! is a file on disk is an icon that can go missing between the build and the
//! run, and a mail client that has to find its installation directory before
//! it can draw a paperclip has acquired a way to fail that it did not need.
//!
//! The same reasoning as the app icon in `icons/app-icon.svg` — the artwork
//! is a source file, and what ships is derived from it. Each drawing is in one
//! colour, which is the text colour of wherever it is put.

use std::{path::PathBuf, sync::LazyLock};

use crate::ui::ImageSrc;

/// Marks a message that has files hanging off it.
pub const PAPERCLIP: &str = "paperclip";

/// Somebody, as Clients knows them: the way into Clients from a message.
pub const PERSON: &str = "person";

/// The sidebar's disclosure triangle, folded and open.
pub const CHEVRON_RIGHT: &str = "chevron-right";
pub const CHEVRON_DOWN: &str = "chevron-down";
pub const EXPAND_ALL: &str = "expand-all";
pub const COLLAPSE_ALL: &str = "collapse-all";

/// The sidebar's folder marks, one for each role a folder can have, and one
/// for the unified view above them. See `icons/folder-inbox.svg`.
pub const FOLDER_INBOX: &str = "folder-inbox";
pub const FOLDER_SENT: &str = "folder-sent";
pub const FOLDER_DRAFTS: &str = "folder-drafts";
pub const FOLDER_ARCHIVE: &str = "folder-archive";
pub const FOLDER_TRASH: &str = "folder-trash";
pub const FOLDER_JUNK: &str = "folder-junk";
pub const FOLDER: &str = "folder";
pub const FOLDER_ALL: &str = "folder-all";

/// The mark for a folder, by what it is for.
pub fn folder(role: peakmail_core::MailboxRole) -> &'static str {
    use peakmail_core::MailboxRole;
    match role {
        MailboxRole::Inbox => FOLDER_INBOX,
        MailboxRole::Sent => FOLDER_SENT,
        MailboxRole::Drafts => FOLDER_DRAFTS,
        MailboxRole::Archive => FOLDER_ARCHIVE,
        MailboxRole::Trash => FOLDER_TRASH,
        MailboxRole::Junk => FOLDER_JUNK,
        MailboxRole::Other => FOLDER,
    }
}

/// The way into Settings, at the foot of the sidebar.
pub const SETTINGS: &str = "settings";

/// Move to Trash in the toolbar, where the system font has no mark of its own
/// for it.
pub const DELETE: &str = "delete";

/// The navigation rail and the command bar.
pub const MAIL: &str = "mail";
pub const PEOPLE: &str = "people";
pub const TAB_PROMOTIONS: &str = "tab-promotions";
pub const TAB_UPDATES: &str = "tab-updates";
pub const TAB_FORUMS: &str = "tab-forums";
pub const SEARCH: &str = "search";
pub const COMPOSE: &str = "compose";
pub const ARCHIVE: &str = "folder-archive";
pub const REPLY: &str = "reply";
pub const REPLY_ALL: &str = "reply-all";
pub const FORWARD: &str = "forward";
pub const READ: &str = "read";
pub const FLAG: &str = "flag";

/// The lines of a menu.
pub const PLUS: &str = "plus";
pub const PENCIL: &str = "pencil";
pub const CHECK: &str = "check";
/// Over the message list.
pub const SORT: &str = "sort";

/// The categories of Settings.
pub const PALETTE: &str = "palette";
pub const SEND: &str = "send";
pub const SPARKLE: &str = "sparkle";
pub const PUZZLE: &str = "puzzle";
pub const BELL: &str = "bell";
pub const UPDATE: &str = "update";

/// The app's own icon, for the About window and the window frame. The artwork is
/// `icons/app-icon.svg`; the PNG and the `.ico` are rendered from it.
const APP_ICON_PNG: &[u8] = include_bytes!("../icons/peakmail.png");

/// The app icon, as an image element is given it.
pub fn app_icon() -> ImageSrc {
    ImageSrc::from(crate::ui::data_uri("image/png", APP_ICON_PNG))
}

/// The same icon as a `.ico` with every size Windows asks for, which is what a
/// window there is given. The executable carries it too; see `build.rs`.
#[cfg(windows)]
const APP_ICO: &[u8] = include_bytes!("../icons/peakmail.ico");

/// Where the window's icon is, writing it there first if it is missing or from
/// a version with a different one. `None` means the system's plain one, which
/// is no reason not to start.
#[cfg(windows)]
pub fn app_icon_path() -> Option<PathBuf> {
    let path = peakmail_core::paths::data_dir().join("peakmail.ico");
    if std::fs::read(&path).ok().as_deref() != Some(APP_ICO) {
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::write(&path, APP_ICO).ok()?;
    }
    Some(path)
}

#[cfg(not(windows))]
pub fn app_icon_path() -> Option<PathBuf> {
    None
}

/// Every icon, by the name [`crate::ui::svg`] asks for.
const FILES: &[(&str, &str)] = &[
    (PAPERCLIP, include_str!("../icons/paperclip.svg")),
    (PERSON, include_str!("../icons/person.svg")),
    (PALETTE, include_str!("../icons/palette.svg")),
    (SEND, include_str!("../icons/send.svg")),
    (SPARKLE, include_str!("../icons/sparkle.svg")),
    (PUZZLE, include_str!("../icons/puzzle.svg")),
    (BELL, include_str!("../icons/bell.svg")),
    (UPDATE, include_str!("../icons/update.svg")),
    (CHEVRON_RIGHT, include_str!("../icons/chevron-right.svg")),
    (CHEVRON_DOWN, include_str!("../icons/chevron-down.svg")),
    (EXPAND_ALL, include_str!("../icons/expand-all.svg")),
    (COLLAPSE_ALL, include_str!("../icons/collapse-all.svg")),
    (FOLDER_INBOX, include_str!("../icons/folder-inbox.svg")),
    (FOLDER_SENT, include_str!("../icons/folder-sent.svg")),
    (FOLDER_DRAFTS, include_str!("../icons/folder-drafts.svg")),
    (FOLDER_ARCHIVE, include_str!("../icons/folder-archive.svg")),
    (FOLDER_TRASH, include_str!("../icons/folder-trash.svg")),
    (FOLDER_JUNK, include_str!("../icons/folder-junk.svg")),
    (FOLDER, include_str!("../icons/folder.svg")),
    (FOLDER_ALL, include_str!("../icons/folder-all.svg")),
    (SETTINGS, include_str!("../icons/settings.svg")),
    (DELETE, include_str!("../icons/delete.svg")),
    (MAIL, include_str!("../icons/mail.svg")),
    (PEOPLE, include_str!("../icons/people.svg")),
    (TAB_PROMOTIONS, include_str!("../icons/tab-promotions.svg")),
    (TAB_UPDATES, include_str!("../icons/tab-updates.svg")),
    (TAB_FORUMS, include_str!("../icons/tab-forums.svg")),
    (SEARCH, include_str!("../icons/search.svg")),
    (COMPOSE, include_str!("../icons/compose.svg")),
    (REPLY, include_str!("../icons/reply.svg")),
    (REPLY_ALL, include_str!("../icons/reply-all.svg")),
    (FORWARD, include_str!("../icons/forward.svg")),
    (READ, include_str!("../icons/read.svg")),
    (FLAG, include_str!("../icons/flag.svg")),
    (PLUS, include_str!("../icons/plus.svg")),
    (PENCIL, include_str!("../icons/pencil.svg")),
    (CHECK, include_str!("../icons/check.svg")),
    (SORT, include_str!("../icons/sort.svg")),
];

static MARKUP: LazyLock<Vec<(&str, String)>> = LazyLock::new(|| {
    FILES.iter().map(|(name, svg)| (*name, svg.replace("#000", "currentColor"))).collect()
});

/// The drawing called `name`, painted in the colour around it. Nothing for a
/// name that is not there: a missing icon should cost a blank space rather than
/// the view it was in.
pub fn markup(name: &str) -> &'static str {
    MARKUP
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(r#"<svg viewBox="0 0 16 16"/>"#, |(_, svg)| svg.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads_and_is_an_svg() {
        // The table is `include_str!`, so a missing file is a build error;
        // what this catches is a name that no longer matches its file, and
        // artwork that has been replaced by something that cannot be drawn.
        for (name, _) in FILES {
            let text = markup(name);
            assert!(text.contains("<svg"), "{name} is not an svg");
            assert!(text.contains("viewBox"), "{name} has no viewBox to scale by");
            assert!(text.contains("currentColor"), "{name} would not take the text colour");
        }
    }

    #[test]
    fn the_app_icon_loads_and_is_a_png() {
        assert!(APP_ICON_PNG.starts_with(b"\x89PNG"), "not a PNG");
    }

    #[cfg(windows)]
    #[test]
    fn the_window_icon_has_every_size_windows_asks_for() {
        assert_eq!(&APP_ICO[..4], [0, 0, 1, 0]);
        let count = u16::from_le_bytes([APP_ICO[4], APP_ICO[5]]) as usize;
        let mut widths = Vec::new();
        for entry in APP_ICO[6..].chunks(16).take(count) {
            let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
            let (length, offset) = (number(8), number(12));
            assert!(APP_ICO[offset..offset + length].starts_with(b"\x89PNG"));
            widths.push(if entry[0] == 0 { 256 } else { entry[0] as usize });
        }
        for wanted in [16, 24, 32, 48, 256] {
            assert!(widths.contains(&wanted), "no {wanted}px icon");
        }
    }

    #[test]
    fn an_icon_that_is_not_there_is_not_an_error() {
        assert!(markup("no-such-icon").starts_with("<svg"));
    }
}
