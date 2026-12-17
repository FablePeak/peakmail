//! The app's own icons, compiled into the binary.
//!
//! gpui reads icons through an [`AssetSource`], which is normally a directory
//! it loads from at runtime. This one is a table of `include_bytes!` instead:
//! an icon that is a file on disk is an icon that can go missing between the
//! build and the run, and a mail client that has to find its installation
//! directory before it can draw a paperclip has acquired a way to fail that it
//! did not need.
//!
//! The same reasoning as the app icon in `scripts/make_icon.py` — the artwork
//! is a source file, and what ships is derived from it.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// Marks a message that has files hanging off it.
pub const PAPERCLIP: &str = "paperclip";

/// Somebody, as Clients knows them: the way into Clients from a message.
pub const PERSON: &str = "person";

/// The sidebar's disclosure triangle, folded and open.
pub const CHEVRON_RIGHT: &str = "chevron-right";
pub const CHEVRON_DOWN: &str = "chevron-down";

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
pub fn folder(role: spool_core::MailboxRole) -> &'static str {
    use spool_core::MailboxRole;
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

/// The window buttons, where the desktop leaves them to the app.
pub const WINDOW_CLOSE: &str = "window-close";
pub const WINDOW_MINIMIZE: &str = "window-minimize";
pub const WINDOW_MAXIMIZE: &str = "window-maximize";
pub const WINDOW_RESTORE: &str = "window-restore";

/// The app's own icon, for the About window: a PNG drawn by
/// `scripts/make_icon.py`, the same script the bundle's icon comes from, so
/// the two cannot drift apart. Regenerate it with:
///
///     python3 scripts/make_icon.py /tmp/icon.png
///     sips -z 256 256 /tmp/icon.png --out crates/app/icons/spool.png
pub const APP_ICON: &str = "spool.png";
const APP_ICON_PNG: &[u8] = include_bytes!("../icons/spool.png");

/// The app icon, as [`gpui::img`] has to be given it.
///
/// Not the bare name: gpui takes any string that parses as a URI for one, and
/// `spool.png` parses as a host name, so `img(APP_ICON)` went looking for it
/// on the network and drew nothing.
pub fn app_icon() -> gpui::ImageSource {
    gpui::ImageSource::Resource(gpui::Resource::Embedded(APP_ICON.into()))
}

/// Every icon, by the name [`gpui::svg`] asks for.
const FILES: &[(&str, &[u8])] = &[
    (PAPERCLIP, include_bytes!("../icons/paperclip.svg")),
    (PERSON, include_bytes!("../icons/person.svg")),
    (CHEVRON_RIGHT, include_bytes!("../icons/chevron-right.svg")),
    (CHEVRON_DOWN, include_bytes!("../icons/chevron-down.svg")),
    (FOLDER_INBOX, include_bytes!("../icons/folder-inbox.svg")),
    (FOLDER_SENT, include_bytes!("../icons/folder-sent.svg")),
    (FOLDER_DRAFTS, include_bytes!("../icons/folder-drafts.svg")),
    (FOLDER_ARCHIVE, include_bytes!("../icons/folder-archive.svg")),
    (FOLDER_TRASH, include_bytes!("../icons/folder-trash.svg")),
    (FOLDER_JUNK, include_bytes!("../icons/folder-junk.svg")),
    (FOLDER, include_bytes!("../icons/folder.svg")),
    (FOLDER_ALL, include_bytes!("../icons/folder-all.svg")),
    (SETTINGS, include_bytes!("../icons/settings.svg")),
    (DELETE, include_bytes!("../icons/delete.svg")),
    (WINDOW_CLOSE, include_bytes!("../icons/window-close.svg")),
    (WINDOW_MINIMIZE, include_bytes!("../icons/window-minimize.svg")),
    (WINDOW_MAXIMIZE, include_bytes!("../icons/window-maximize.svg")),
    (WINDOW_RESTORE, include_bytes!("../icons/window-restore.svg")),
];

pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        // `None` rather than an error for an unknown name: gpui treats a
        // missing asset as nothing to draw, and an icon that fails to load
        // should cost a blank space rather than the frame it was in.
        if path == APP_ICON {
            return Ok(Some(Cow::Borrowed(APP_ICON_PNG)));
        }
        Ok(FILES
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(FILES
            .iter()
            .map(|(name, _)| SharedString::from(*name))
            .chain(std::iter::once(SharedString::from(APP_ICON)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads_and_is_an_svg() {
        // The table is `include_bytes!`, so a missing file is a build error;
        // what this catches is a name that no longer matches its file, and
        // artwork that has been replaced by something gpui cannot rasterise.
        for (name, _) in FILES {
            let bytes = Icons.load(name).unwrap().expect(name);
            let text = std::str::from_utf8(&bytes).expect(name);
            assert!(text.contains("<svg"), "{name} is not an svg");
            assert!(text.contains("viewBox"), "{name} has no viewBox to scale by");
        }
    }

    #[test]
    fn the_app_icon_loads_and_is_a_png() {
        let bytes = Icons.load(APP_ICON).unwrap().expect("the app icon");
        assert!(bytes.starts_with(b"\x89PNG"), "not a PNG");
    }

    #[test]
    fn the_app_icon_is_looked_for_in_the_binary_and_not_on_the_network() {
        // The way it used to be asked for, which is the trap.
        assert!(matches!(
            gpui::ImageSource::from(APP_ICON),
            gpui::ImageSource::Resource(gpui::Resource::Uri(_))
        ));
        assert!(matches!(
            app_icon(),
            gpui::ImageSource::Resource(gpui::Resource::Embedded(name)) if name.as_ref() == APP_ICON
        ));
    }

    #[test]
    fn an_icon_that_is_not_there_is_not_an_error() {
        assert!(Icons.load("no-such-icon").unwrap().is_none());
    }
}
