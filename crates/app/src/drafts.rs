//! The messages you started and have not sent, here or on another device.
//!
//! A row in the sidebar and a list in place of the messages, over the drafts
//! this computer keeps: a composer that is closed, a send that failed, one
//! left open when PeakMail quit. Pressing one goes on writing it.
//!
//! Those in the accounts' own Drafts folders are in the list too. Pressing one
//! of them reads it off the server first, and makes it one of the above.
//!
//! What is listed is read from the store each time a draft changes, and only
//! what a row shows: the body in full, and the files, are read when one is
//! opened.

use std::collections::HashSet;

use crate::ui::prelude::*;
use crate::ui::{AnyElement, Context, FontWeight, SharedString, div, panes, px, svg};
use peakmail_core::Address;
use peakmail_core::MessageId;
use peakmail_store::{DraftId, DraftSummary, Scope};

use crate::{
    clock::{local_offset, now_seconds},
    dates,
    i18n::{tr, trf, trn},
    popup::{ButtonKind, button},
    theme::{Theme, tokens},
    workspace::Workspace,
};

/// What the workspace holds about them.
#[derive(Default)]
pub struct Drafts {
    /// Every one that is not on its way out, the last touched first.
    pub list: Vec<DraftSummary>,
    /// The ones being sent. Still in the store until the server has them, and
    /// not to be opened meanwhile: that would send the message twice.
    pub sending: HashSet<i64>,
    /// The row the arrow keys are on.
    cursor: usize,
    /// The one whose Discard has been pressed once.
    confirming: Option<DraftId>,
    /// The one being read off the server to be opened.
    fetching: Option<MessageId>,
}

/// Reads a server's draft into the store, and says which row it is.
async fn fetch(store: peakmail_store::Store, message: MessageId) -> anyhow::Result<i64> {
    use anyhow::Context as _;

    let origin = store.message_origin(message)?.with_context(|| tr("That draft is gone"))?;
    let id = store.header(message, "message-id")?.unwrap_or_default();
    let config = peakmail_net::Config::load(peakmail_net::Config::default_path())?;
    let account = config
        .accounts
        .iter()
        .find(|a| a.email.eq_ignore_ascii_case(&origin.email))
        .with_context(|| trf("no account configured for {address}", &[("address", &origin.email)]))?;
    let draft = peakmail_net::drafts::fetch_draft(account, &origin, &id).await?;
    store.adopt_draft(message, &draft, now_seconds())
}

/// Who a draft is to, as its row says it.
fn recipients(draft: &DraftSummary) -> String {
    let names: Vec<&str> = draft.to.iter().map(Address::short).collect();
    match names.is_empty() {
        true => tr("(no recipients)").to_string(),
        false => trf("To {names}", &[("names", &names.join(", "))]),
    }
}

impl Drafts {
    /// The ones kept here, the last touched first.
    pub(crate) fn local(&self) -> impl Iterator<Item = (i64, &DraftSummary)> + Clone {
        self.list.iter().filter_map(|draft| match draft.id {
            DraftId::Local(id) => Some((id, draft)),
            DraftId::Server(_) => None,
        })
    }
}

impl Workspace {
    /// Whether the drafts are what the list shows: their row is chosen, and
    /// there is no search over it.
    pub(crate) fn showing_drafts(&self) -> bool {
        self.listed_scope() == Scope::Drafts
    }

    /// Reads the list again, and draws it if it is not what it was.
    pub(crate) fn refresh_drafts(&mut self, cx: &mut Context<Self>) {
        let mut list = match self.store.draft_summaries() {
            Ok(list) => list,
            Err(e) => {
                log::error!("could not read the drafts: {e}");
                return;
            }
        };
        list.retain(|draft| !matches!(draft.id, DraftId::Local(id) if self.drafts.sending.contains(&id)));
        if self.demo {
            // There is no server behind them to open one from.
            list.retain(|draft| matches!(draft.id, DraftId::Local(_)));
        }
        if list != self.drafts.list {
            self.drafts.cursor = self.drafts.cursor.min(list.len().saturating_sub(1));
            self.drafts.list = list;
            cx.notify_panes(panes::SIDEBAR | panes::LIST);
        }
    }

    /// Goes on writing a draft, in the window it is already open in if there
    /// is one.
    pub(crate) fn open_saved_draft(&mut self, id: i64, cx: &mut Context<Self>) {
        self.drafts.confirming = None;
        if self.restored_draft == Some(id) {
            self.restored_draft = None;
        }
        match self.store.draft(id) {
            Ok(Some(draft)) => self.continue_draft(id, &draft, cx),
            Ok(None) => {
                self.say(tr("That draft is gone"), cx);
                self.refresh_drafts(cx);
            }
            Err(e) => self.say(trf("Could not open: {error}", &[("error", &e)]), cx),
        }
    }

    /// Goes on writing one of the list, wherever it is.
    fn open_listed_draft(&mut self, id: DraftId, cx: &mut Context<Self>) {
        match id {
            DraftId::Local(id) => self.open_saved_draft(id, cx),
            DraftId::Server(message) => self.open_server_draft(message, cx),
        }
    }

    /// Reads a draft begun on another device, and opens it.
    fn open_server_draft(&mut self, message: MessageId, cx: &mut Context<Self>) {
        self.drafts.confirming = None;
        if self.drafts.fetching == Some(message) {
            return;
        }
        self.drafts.fetching = Some(message);
        self.say(tr("Opening the draft\u{2026}"), cx);
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let fetched = cx.background_executor().spawn(fetch(store, message)).await;
            this.update(cx, |this, cx| {
                // Another was pressed since: that is the one that is wanted.
                if this.drafts.fetching != Some(message) {
                    return;
                }
                this.drafts.fetching = None;
                match fetched {
                    Ok(id) => {
                        this.status = String::new();
                        this.refresh_drafts(cx);
                        this.open_saved_draft(id, cx);
                    }
                    Err(e) => {
                        this.say(trf("Could not open: {error}", &[("error", &format!("{e:#}"))]), cx)
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Moves the arrow keys' row. Whether there was a list of drafts to move
    /// in.
    pub(crate) fn step_draft(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        if !self.showing_drafts() {
            return false;
        }
        let last = self.drafts.list.len().saturating_sub(1);
        self.drafts.cursor = self.drafts.cursor.saturating_add_signed(by).min(last);
        self.drafts.confirming = None;
        cx.notify_panes(panes::LIST);
        true
    }

    /// Opens the arrow keys' row. Whether there was a list of drafts.
    pub(crate) fn open_draft_at_cursor(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.showing_drafts() {
            return false;
        }
        if let Some(id) = self.drafts.list.get(self.drafts.cursor).map(|draft| draft.id) {
            self.open_listed_draft(id, cx);
        }
        true
    }

    /// The delete key on the arrow keys' row. Whether there was a list of
    /// drafts.
    pub(crate) fn discard_draft_at_cursor(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.showing_drafts() {
            return false;
        }
        if let Some(id) = self.drafts.list.get(self.drafts.cursor).map(|draft| draft.id) {
            self.discard_saved_draft(id, cx);
        }
        true
    }

    /// Asks the first time, and throws the draft away the second: there is no
    /// Trash behind this to get it back from.
    fn discard_saved_draft(&mut self, id: DraftId, cx: &mut Context<Self>) {
        // Being written right now. Its own window has a Discard, and one that
        // knows what has been typed since.
        if let DraftId::Local(local) = id
            && self.composer_of_draft(local, cx).is_some()
        {
            self.open_saved_draft(local, cx);
            return;
        }
        if self.drafts.confirming != Some(id) {
            self.drafts.confirming = Some(id);
            cx.notify_panes(panes::LIST);
            return;
        }
        self.drafts.confirming = None;
        let discarded = match id {
            DraftId::Local(id) => {
                if self.restored_draft == Some(id) {
                    self.restored_draft = None;
                }
                self.store.delete_draft(id)
            }
            DraftId::Server(message) => self.store.delete_message(message),
        };
        self.schedule_push(cx);
        match discarded {
            Ok(()) => self.say(tr("Draft discarded"), cx),
            Err(e) => self.say(trf("Could not discard the draft: {e}", &[("e", &e)]), cx),
        }
        self.refresh_drafts(cx);
    }

    /// The bar above them, in place of the one with the filters.
    pub(crate) fn render_drafts_header(&self, theme: &Theme) -> AnyElement {
        let count = self.drafts.list.len();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px(px(24.))
            .h(px(40.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border_subtle)
            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.text).child(tr("Drafts")))
            .children((count > 0).then(|| {
                div()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .child(SharedString::from(trn(count, "{n} draft", "{n} drafts")))
            }))
            .into_any_element()
    }

    /// The list itself.
    pub(crate) fn render_drafts(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.drafts.list.is_empty() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_1()
                .px_4()
                .child(
                    div()
                        .text_size(px(tokens::HEADING))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(tr("No drafts")),
                )
                .child(
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_faint)
                        .child(tr("A message you close before sending it waits here")),
                )
                .into_any_element();
        }

        let now = now_seconds();
        div()
            .id("drafts")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .children(
                self.drafts
                    .list
                    .iter()
                    .enumerate()
                    .map(|(index, draft)| self.render_draft(index, draft, now, theme, cx)),
            )
            .into_any_element()
    }

    fn render_draft(
        &self,
        index: usize,
        draft: &DraftSummary,
        now: i64,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = draft.id;
        // Local and server rows are numbered apart, so an element needs both.
        let element = match id {
            DraftId::Local(id) => id as usize * 2,
            DraftId::Server(id) => id.0 as usize * 2 + 1,
        };
        let here = index == self.drafts.cursor;
        let asking = self.drafts.confirming == Some(id);
        let subject = match draft.subject.trim() {
            "" => tr("(no subject)").to_string(),
            subject => subject.to_string(),
        };
        let line = || div().w_full().min_w_0().truncate();

        div()
            .id(("draft", element))
            .flex()
            .items_center()
            .gap_3()
            .flex_shrink_0()
            .px(px(24.))
            .py(px(10.))
            .border_b_1()
            .border_color(theme.border_subtle)
            .cursor_pointer()
            .when(here, |row| row.bg(theme.folder_selected))
            .when(!here, |row| row.hover(|s| s.bg(theme.hover)))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.list_focus);
                this.drafts.cursor = index;
                cx.notify_panes(panes::LIST);
                this.open_listed_draft(id, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.text)
                                    .child(SharedString::from(recipients(draft))),
                            )
                            .children((draft.files > 0).then(|| {
                                svg()
                                    .path(crate::icons::PAPERCLIP)
                                    .size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(theme.preview)
                            }))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(theme.small_text_size)
                                    .text_color(theme.preview)
                                    .child(SharedString::from(dates::row(
                                        draft.updated,
                                        now,
                                        local_offset(draft.updated),
                                    ))),
                            ),
                    )
                    .child(line().text_color(theme.text).child(SharedString::from(subject)))
                    .children((!draft.snippet.is_empty()).then(|| {
                        line()
                            .text_size(theme.small_text_size)
                            .text_color(theme.preview)
                            .child(SharedString::from(draft.snippet.clone()))
                    })),
            )
            .child(
                button(
                    ("discard-draft", element),
                    theme,
                    if asking { ButtonKind::Destructive } else { ButtonKind::Danger },
                )
                .on_click(cx.listener(move |this, _, _, cx| this.discard_saved_draft(id, cx)))
                .child(if asking { tr("Discard for good") } else { tr("Discard") }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_says_who_the_message_is_to() {
        let mut draft = DraftSummary::default();
        assert_eq!(recipients(&draft), "(no recipients)");
        draft.to = vec![Address::new("Ana Ruiz", "ana@example.com"), Address::new("", "bo@example.com")];
        assert_eq!(recipients(&draft), "To Ana Ruiz, bo");
    }
}
