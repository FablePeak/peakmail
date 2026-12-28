//! The menu you get by right-clicking a folder.
//!
//! Creating, renaming and deleting mailboxes already existed — over IMAP, with
//! the local store following the server — but the only ways in were a `+` on
//! the account row and two File-menu items acting on "the selected folder".
//! That is management you have to already know about: nothing on a folder says
//! it can be renamed, and a menu at the top of the screen does not say which
//! folder it means.
//!
//! So: right-click the row itself. It acts on the row under the pointer rather
//! than on the selection, which is why every item carries its own target —
//! right-clicking a folder to rename it should not first move you into it and
//! load a thousand messages you did not ask for.
//!
//! A small popover of the app's own: placed at the pointer, over a scrim that
//! takes the next click, with rows that dispatch straight into `folder_ui`.

use crate::ui::prelude::*;
use crate::ui::{
    Action, AnyElement, Context, MouseButton, Position, SharedString, Window, div, px,
};
use peakmail_core::{AccountId, MailboxId, MailboxRole};

use crate::{
    actions::{
        Archive, DeleteMessage, Forward, MarkAsSpam, MoveToFolder, NotSpam, Reply, ReplyAll,
        ToggleFlag, ToggleRead,
    },
    folder_ui::FolderAction,
    i18n::{tr, trf},
    icons, popup,
    theme::{Theme, tokens},
    workspace::Workspace,
};

/// How wide a menu is at least, and the most it is taken to be when it is kept
/// inside the window.
const MENU_WIDTH: (f32, f32) = (200., 250.);
/// What goes around the lines of a menu, and what a divider takes.
const MENU_EDGE: f32 = 10.;
const DIVIDER: f32 = 9.;

/// What was right-clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    /// An account header: the only thing to do here is add a folder to it.
    Account(AccountId),
    Folder(MailboxId),
    /// The selected messages: the row that was right-clicked is one of them.
    Messages,
    /// The dates of the search, with a calendar open at a month.
    Dates { year: i64, month: i64 },
}

/// An open context menu.
pub struct FolderMenu {
    pub target: MenuTarget,
    /// Where the pointer was, in window coordinates.
    pub at: Position,
}

impl Workspace {
    /// Opens the menu for a sidebar row.
    pub fn open_folder_menu(
        &mut self,
        target: MenuTarget,
        at: Position,
        cx: &mut Context<Self>,
    ) {
        self.folder_menu = Some(FolderMenu { target, at });
        cx.notify();
    }

    pub fn close_folder_menu(&mut self, cx: &mut Context<Self>) {
        if self.folder_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn render_folder_menu(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.folder_menu.as_ref()?;
        if menu.target == MenuTarget::Messages {
            let (items, height) = self.message_menu_items(theme, cx)?;
            return Some(self.place_menu("message-menu", menu.at, height, items, theme, cx));
        }

        if let MenuTarget::Dates { year, month } = menu.target {
            let (items, height) = self.date_menu_items((year, month), theme, cx);
            return Some(self.place_menu("date-menu", menu.at, height, items, theme, cx));
        }

        // The account the new folder would belong to, and the folder the other
        // two would act on.
        let (account, folder) = match menu.target {
            MenuTarget::Account(account) => (Some(account), None),
            MenuTarget::Folder(id) => {
                let folder = self.mailboxes.iter().find(|m| m.id == id)?;
                (Some(folder.account_id), Some(folder))
            }
            MenuTarget::Messages | MenuTarget::Dates { .. } => return None,
        };

        // Special-use folders are load-bearing — sync files mail into them by
        // role — and the server would refuse anyway. Shown greyed rather than
        // hidden: an item that is missing is a mystery, one that is dimmed
        // with a reason beside it is an answer.
        let protected = folder.is_some_and(|f| is_protected(f.role));
        let name: SharedString = folder.map(|f| f.name.clone()).unwrap_or_default().into();

        let mut items: Vec<AnyElement> = Vec::new();

        if let Some(account) = account {
            items.push(
                self.menu_item(theme, icons::PLUS, tr("New Folder\u{2026}"), true, cx, move |this, window, cx| {
                    this.open_folder_prompt(FolderAction::Create { account }, window, cx);
                })
                .into_any_element(),
            );
        }

        if let Some(folder) = folder {
            let id = folder.id;
            items.push(popup::menu_divider(theme).into_any_element());
            items.push(
                self.menu_item(theme, icons::PENCIL, tr("Rename\u{2026}"), !protected, cx, move |this, window, cx| {
                    this.open_folder_prompt(FolderAction::Rename { mailbox: id }, window, cx);
                })
                .into_any_element(),
            );
            items.push(
                self.menu_item(theme, icons::FOLDER_TRASH, tr("Delete\u{2026}"), !protected, cx, move |this, window, cx| {
                    this.open_folder_prompt(FolderAction::Delete { mailbox: id }, window, cx);
                })
                .into_any_element(),
            );

            if protected {
                items.push(
                    div()
                        .px_2()
                        .pt_1()
                        .pb_1()
                        .max_w(px(MENU_WIDTH.0))
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_faint)
                        .child(trf(
                            "{name} is a special folder and cannot be changed",
                            &[("name", &name)],
                        ))
                        .into_any_element(),
                );
            }
        }

        let lines = if folder.is_some() { 3. } else { 1. };
        let height = MENU_EDGE
            + lines * tokens::MENU_ROW
            + if folder.is_some() { DIVIDER } else { 0. }
            + if protected { 44. } else { 0. };
        Some(self.place_menu("folder-menu", menu.at, height, items, theme, cx))
    }

    /// What can be done with the selected messages, in the groups the command
    /// bar has them in, and how tall that comes to.
    fn message_menu_items(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<(Vec<AnyElement>, f32)> {
        let selected = self.selected_envelope()?;
        let one = !self.is_multi_select();
        let in_junk = self
            .mailboxes
            .iter()
            .any(|m| m.id == selected.mailbox_id && m.role == MailboxRole::Junk);
        let flagged = selected.flags.is_flagged();
        let unread = selected.any_unread();

        type Line = (&'static str, &'static str, bool, Box<dyn Action>);
        let groups: [Vec<Line>; 3] = [
            vec![
                (icons::REPLY, tr("Reply"), one, Box::new(Reply)),
                (icons::REPLY_ALL, tr("Reply all"), one, Box::new(ReplyAll)),
                (icons::FORWARD, tr("Forward"), one, Box::new(Forward)),
            ],
            vec![
                (
                    icons::READ,
                    if unread { tr("Mark as read") } else { tr("Mark as unread") },
                    true,
                    Box::new(ToggleRead),
                ),
                (
                    icons::FLAG,
                    if flagged { tr("Clear flag") } else { tr("Flag") },
                    true,
                    Box::new(ToggleFlag),
                ),
            ],
            vec![
                (icons::ARCHIVE, tr("Archive"), true, Box::new(Archive)),
                (icons::FOLDER, tr("Move to folder\u{2026}"), true, Box::new(MoveToFolder)),
                match in_junk {
                    true => (icons::FOLDER_INBOX, tr("Not spam"), true, Box::new(NotSpam) as Box<dyn Action>),
                    false => (icons::FOLDER_JUNK, tr("Report junk"), true, Box::new(MarkAsSpam) as Box<dyn Action>),
                },
                (icons::FOLDER_TRASH, tr("Delete"), true, Box::new(DeleteMessage)),
            ],
        ];

        let mut height = MENU_EDGE;
        let mut items = Vec::new();
        for (index, group) in groups.into_iter().enumerate() {
            if index > 0 {
                items.push(popup::menu_divider(theme).into_any_element());
                height += DIVIDER;
            }
            for (icon, label, enabled, action) in group {
                height += tokens::MENU_ROW;
                items.push(
                    self.menu_item(theme, icon, label, enabled, cx, move |_, window, cx| {
                        window.dispatch_action(action.boxed_clone(), cx);
                    })
                    .into_any_element(),
                );
            }
        }
        Some((items, height))
    }

    /// Puts a menu at the pointer, over a scrim that takes the next press.
    fn place_menu(
        &self,
        name: &'static str,
        at: Position,
        menu_height: f32,
        items: Vec<AnyElement>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Kept inside the window, so a right-click near an edge opens the
        // menu the other way instead of off it.
        let (width, height) = crate::ui::Window::drawing()
            .window_bounds()
            .map_or((f32::MAX, f32::MAX), |(.., width, height, _)| (width, height));
        let left = at.x.0.min((width - MENU_WIDTH.1).max(0.));
        let top = at.y.0.min((height - menu_height - tokens::PANE_GAP).max(0.));

            // The same shape as the palette's scrim, and for the same reason:
            // a plain absolute overlay is what actually paints over the panes
            // drawn before it. Wrapping this in `deferred` collapsed it to
            // nothing — the layout survives, the paint does not.
            div()
                // A scrim over the whole window: the next click anywhere
                // dismisses, which is what every context menu does and what
                // stops one being left open behind a dialog.
                .id("folder-menu-scrim")
                .absolute()
                .inset_0()
                .on_click(cx.listener(|this, _, _, cx| this.close_folder_menu(cx)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| this.close_folder_menu(cx)),
                )
                .child(
                    popup::menu(name, theme)
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .min_w(px(MENU_WIDTH.0))
                        .children(items),
                )
                .into_any_element()
    }

    fn menu_item(
        &self,
        theme: &Theme,
        icon: &'static str,
        label: &'static str,
        enabled: bool,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> crate::ui::Div {
        let row = if enabled { popup::menu_choice(label, false, theme) } else { popup::menu_row(label, theme) };
        row.when(enabled, |this| {
                this.on_click(cx.listener(move |this, _, window, cx| {
                        // Closed first: the prompt that follows takes focus,
                        // and a menu still open behind it is a menu nothing
                        // will dismiss.
                        this.close_folder_menu(cx);
                        run(this, window, cx);
                    }))
            })
            .child(
                popup::menu_icon(icon, theme)
                    .when(!enabled, |s| s.text_color(theme.text_faint.opacity(0.6))),
            )
            .child(div().when(!enabled, |s| s.text_color(theme.text_faint)).child(label))
    }
}

/// Whether a folder is one the app and the server both depend on.
///
/// Sync files mail into these by role, and the server would refuse the rename
/// or delete anyway. The same rule `folder_ui` applies when an action arrives
/// from the menu bar — kept here as a function so the menu greys the items out
/// for exactly the folders the action would reject, rather than offering
/// something that fails a moment later.
fn is_protected(role: MailboxRole) -> bool {
    role != MailboxRole::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_you_made_can_be_renamed_and_deleted() {
        assert!(!is_protected(MailboxRole::Other));
    }

    #[test]
    fn the_folders_the_app_files_mail_into_cannot_be_touched() {
        // Losing any of these is not a folder gone: it is sync with nowhere to
        // put archived mail, or a delete with no Trash to move to.
        for role in [
            MailboxRole::Inbox,
            MailboxRole::Sent,
            MailboxRole::Drafts,
            MailboxRole::Archive,
            MailboxRole::Trash,
            MailboxRole::Junk,
        ] {
            assert!(is_protected(role), "{role:?} must not be renameable");
        }
    }
}
