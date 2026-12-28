//! The settings pane.
//!
//! A modal with a section list on the left and the section's controls on the
//! right — the shape settings panes have everywhere, chosen so that adding the
//! second and third section is layout that already exists rather than a
//! redesign.
//!
//! The theme cards paint themselves in the palette they are offering, so the
//! choice is made by looking rather than by reading four names.

use std::collections::{BTreeMap, BTreeSet};

use crate::ui::prelude::*;
use crate::ui::{
    AnyElement, App, Context, Div, ElementId, Entity, FontWeight, SharedString, Stateful, Window, div, px, svg,
};

use crate::{
    accounts_ui::AccountsState,
    i18n::{Language, tr, trf, trn},
    icons,
    settings::{Column, Density, Preview},
    text_input::TextInput,
    theme::{Theme, ThemeId, tokens},
    update::Stage,
    workspace::Workspace,
};

/// Sections in the left rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    /// First and default: setting up an account is what a new install needs,
    /// and re-authorizing one is what an old install comes here for.
    #[default]
    Accounts,
    Appearance,
    /// What the system says while you are looking at something else.
    Notifications,
    /// The AI provider, and what uses it: the composer's writing tools, the
    /// Priority sort and quick replies.
    Ai,
    Extensions,
    Updates,
}

impl Section {
    pub const ALL: [Section; 6] = [
        Section::Accounts,
        Section::Appearance,
        Section::Notifications,
        Section::Ai,
        Section::Extensions,
        Section::Updates,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Section::Accounts => crate::i18n::tr("Accounts"),
            Section::Appearance => crate::i18n::tr("General"),
            Section::Ai => crate::i18n::tr("AI"),
            Section::Extensions => crate::i18n::tr("Extensions"),
            Section::Notifications => crate::i18n::tr("Notifications"),
            Section::Updates => crate::i18n::tr("Updates"),
        }
    }

    /// The pages of the category, as the second column lists them.
    pub fn pages(self) -> Vec<&'static str> {
        use crate::i18n::tr;
        match self {
            Section::Accounts => vec![tr("Email accounts")],
            Section::Appearance => {
                vec![tr("Appearance"), tr("Message list"), tr("Folder pane"), tr("Reading")]
            }
            Section::Ai => vec![tr("AI")],
            Section::Extensions => vec![tr("Extensions")],
            Section::Notifications => vec![tr("Notifications")],
            Section::Updates => vec![tr("Updates")],
        }
    }

    /// The drawing beside its name, of the app's own.
    pub fn glyph(self) -> &'static str {
        match self {
            Section::Accounts => icons::MAIL,
            Section::Appearance => icons::PALETTE,
            Section::Ai => icons::SPARKLE,
            Section::Extensions => icons::PUZZLE,
            Section::Notifications => icons::BELL,
            Section::Updates => icons::UPDATE,
        }
    }
}

#[derive(Default)]
pub struct SettingsState {
    pub section: Section,
    /// Which of the category's pages is showing, counted from the top.
    pub page: usize,
    pub accounts: AccountsState,
    pub extensions: ExtensionSettings,
    /// Where an Anthropic API key is pasted, made when the AI section is
    /// first shown.
    pub claude_key: Option<Entity<TextInput>>,
}

/// One text field per declared setting, per extension.
///
/// Built when the section is opened rather than when the window is, because
/// most people never open it — and a field is an entity with a focus handle
/// and an event subscription, not a string.
#[derive(Default)]
pub struct ExtensionSettings {
    /// `(extension id, setting key)` to the field holding it.
    pub fields: BTreeMap<(String, String), Entity<TextInput>>,
    /// `(extension id, setting key)` to the rows of a list setting, each a
    /// field per column. A switch column is a field too, holding `true` or
    /// `false`, and drawn as a switch rather than as text.
    pub lists: BTreeMap<(String, String), Vec<BTreeMap<String, Entity<TextInput>>>>,
    /// Extensions whose fields differ from what is on disk.
    pub edited: BTreeSet<String>,
}

impl ExtensionSettings {
    pub fn field(&self, extension: &str, key: &str) -> Option<&Entity<TextInput>> {
        self.fields.get(&(extension.to_string(), key.to_string()))
    }
}

impl Workspace {
    /// The settings pane: the section rail and whichever section is showing.
    ///
    /// Rendered into a window of its own rather than over the mailbox. It is
    /// the same argument as the composer: settings are a second thing you are
    /// doing, usually *because* of something in the first, and a pane that
    /// covers the mail is a pane you cannot check anything against.
    pub(crate) fn render_settings(
        &mut self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.settings_ui.as_ref()?;
        let section = state.section;
        let page = state.page.min(section.pages().len() - 1);

        // Three columns: the categories, the chosen one's pages, and the page.
        // Each chosen line is marked by a bar of the accent and bold.
        let rail = div()
            .flex()
            .flex_col()
            .gap_0p5()
            .w(px(216.))
            .flex_shrink_0()
            .p_2()
            .bg(theme.canvas)
            .children(Section::ALL.map(|item| {
                let selected = item == section;
                div()
                    .id(("settings-section", item as usize))
                    .relative()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .px_3()
                    .h(px(34.))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .cursor_pointer()
                    .when(selected, |s| s.bg(theme.folder_selected))
                    .when(!selected, |s| s.hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(state) = this.settings_ui.as_mut() {
                            if state.section != item {
                                state.page = 0;
                            }
                            state.section = item;
                        }
                        if item == Section::Accounts {
                            this.load_accounts(cx);
                        }
                        if item == Section::Extensions {
                            this.load_extension_settings(cx);
                        }
                        if item == Section::Ai {
                            this.prepare_ai_settings(cx);
                        }
                        cx.notify();
                    }))
                    .when(selected, |s| {
                        s.child(
                            div()
                                .absolute()
                                .left(px(0.))
                                .top(px(8.))
                                .w(px(3.))
                                .h(px(18.))
                                .rounded_full()
                                .bg(theme.accent),
                        )
                    })
                    .child(
                        svg()
                            .path(item.glyph())
                            .size(px(16.))
                            .flex_shrink_0()
                            .text_color(if selected { theme.accent } else { theme.text_muted }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(selected, |s| s.font_weight(FontWeight::SEMIBOLD))
                            .text_color(theme.text)
                            .child(item.name()),
                    )
            }));

        let pages = div()
            .flex()
            .flex_col()
            .gap_0p5()
            .w(px(180.))
            .flex_shrink_0()
            .p_2()
            .bg(theme.canvas)
            .border_l_1()
            .border_color(theme.border_subtle)
            .children(section.pages().into_iter().enumerate().map(|(index, name)| {
                let selected = index == page;
                div()
                    .id(("settings-page", index))
                    .flex()
                    .items_center()
                    .px_3()
                    .h(px(34.))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .cursor_pointer()
                    .text_color(theme.text)
                    .when(selected, |s| {
                        s.bg(theme.folder_selected).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |s| s.hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(state) = this.settings_ui.as_mut() {
                            state.page = index;
                        }
                        cx.notify();
                    }))
                    .child(div().min_w_0().truncate().child(name))
            }));

        let body = match section {
            Section::Accounts => self.render_accounts(theme, window, cx),
            Section::Appearance => self.render_general(page, theme, cx),
            Section::Ai => self.render_ai(theme, window, cx),
            Section::Extensions => self.render_extensions(theme, window, cx),
            Section::Notifications => self.render_notification_settings(theme, cx),
            Section::Updates => self.render_update_settings(theme, cx),
        };

        // The page's name, a rule, and what it holds.
        Some(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .bg(theme.canvas)
                .child(rail)
                .child(pages)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .bg(theme.background)
                        .overflow_hidden()
                        .child(
                            div()
                                .px_4()
                                .pt_3()
                                .pb_2p5()
                                .flex_shrink_0()
                                .border_b_1()
                                .border_color(theme.border_subtle)
                                .text_size(px(tokens::TITLE))
                                .line_height(px(tokens::TITLE * 1.4))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(section.pages()[page]),
                        )
                        .child(div().flex().flex_1().min_w_0().min_h_0().child(body)),
                )
                .into_any_element(),
        )
    }

    /// The General category's pages.
    fn render_general(&self, page: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let column = || {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_3()
                .p_4()
                .overflow_y_scroll()
        };
        match page {
            1 => column()
                .id("settings-message-list")
                .child(self.render_message_list_settings(theme, cx))
                .into_any_element(),
            2 => column()
                .id("settings-folder-pane")
                .child(self.render_sidebar_settings(theme, cx))
                .into_any_element(),
            3 => column()
                .id("settings-reading")
                .child(self.render_reading_settings(theme, cx))
                .into_any_element(),
            _ => column()
                .id("settings-appearance")
                .child(self.render_appearance(theme, cx))
                .into_any_element(),
        }
    }

    fn render_notification_settings(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        page("settings-notifications")
            .child(heading(
                theme,
                tr("Notify me about"),
                tr("Shown by the system while you are in another app."),
            ))
            .child(
                checkbox("notify-mail", theme, self.settings.notify_mail, tr("New mail").into())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_mail_notifications(cx))),
            )
            .child(
                checkbox(
                    "notify-updates",
                    theme,
                    self.settings.notify_updates,
                    tr("New versions of PeakMail").into(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_update_notifications(cx))),
            )
            .into_any_element()
    }

    /// Which version this is, the way to a newer one, and how much of that
    /// happens by itself.
    fn render_update_settings(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let state = self.update.as_ref();
        let failed = state.is_some_and(|s| matches!(s.stage, Stage::Failed(_)));
        let action = state.and_then(|s| s.action());
        let release = state.and_then(|s| s.release());
        let line: SharedString = match (state, self.update_checked) {
            (Some(state), _) => state.label().into(),
            (None, Some(at)) => {
                let of_day = (at + crate::clock::local_offset(at)).rem_euclid(86_400);
                let time = format!("{:02}:{:02}", of_day / 3600, of_day / 60 % 60);
                trf("No newer version at {time}", &[("time", &time)]).into()
            }
            (None, None) => tr("Not looked for a newer version yet").into(),
        };

        page("settings-updates")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(tokens::HEADING))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text)
                                    .child(SharedString::from(format!("PeakMail {}", crate::update::current()))),
                            )
                            .child(
                                div()
                                    .text_size(theme.small_text_size)
                                    .text_color(if failed { theme.red } else { theme.text_muted })
                                    .child(line),
                            ),
                    )
                    .children((release.is_none() && !failed && !state.is_some_and(|s| s.busy())).then(|| {
                        toggle("update-check", theme, false)
                            .on_click(cx.listener(|this, _, _, cx| this.check_for_updates(true, cx)))
                            .child(tr("Check for Updates\u{2026}"))
                    }))
                    .children(action.map(|label| {
                        toggle("update-advance", theme, true)
                            .on_click(cx.listener(|this, _, _, cx| this.advance_update(cx)))
                            .child(label)
                    })),
            )
            .children(release.map(|release| {
                let url = release.page_url.clone();
                div()
                    .id("update-notes")
                    .cursor_pointer()
                    .text_size(theme.small_text_size)
                    .text_color(theme.accent)
                    .hover(|s| s.underline())
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .child(tr("Release Notes"))
            }))
            .child(div().h(px(1.)).flex_shrink_0().my_2().bg(theme.border_subtle))
            .child(heading(
                theme,
                tr("Automatically"),
                tr("Nothing is installed until you press the button."),
            ))
            .child(
                checkbox(
                    "check-updates",
                    theme,
                    self.settings.check_updates,
                    tr("Look for new versions every hour").into(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_update_checks(cx))),
            )
            .child(
                checkbox(
                    "download-updates",
                    theme,
                    self.settings.download_updates,
                    tr("Download new versions as they are found").into(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_update_downloads(cx))),
            )
            .child(
                checkbox(
                    "announce-updates",
                    theme,
                    self.settings.notify_updates,
                    tr("Notify me about new versions").into(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_update_notifications(cx))),
            )
            .into_any_element()
    }

    /// The theme, as three pictures to pick from, and the language. Both take
    /// effect as they are pressed.
    fn render_appearance(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let follows = self.settings.theme_follows_system;
        let active = self.settings.theme;
        let language = self.settings.language;
        let light = Theme::new(ThemeId::Light);
        let dark = Theme::new(ThemeId::Dark);

        let cards = div()
            .flex()
            .flex_wrap()
            .gap_3()
            .children(ThemeId::ALL.map(|id| {
                let shown = if id == ThemeId::Light { &light } else { &dark };
                theme_card(
                    ("theme", id as usize),
                    theme,
                    !follows && id == active,
                    id.name(),
                    vec![picture(shown, PICTURE_WIDTH)],
                )
                .on_click(cx.listener(move |this, _, _, cx| this.choose_theme(id, cx)))
            }))
            .child(
                theme_card(
                    ("theme", ThemeId::ALL.len()),
                    theme,
                    follows,
                    tr("Use system setting"),
                    vec![
                        picture(&light, PICTURE_WIDTH / 2.),
                        picture(&dark, PICTURE_WIDTH / 2.),
                    ],
                )
                .on_click(cx.listener(|this, _, _, cx| this.follow_system_theme(cx))),
            );

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(theme, tr("Theme"), tr("Applies immediately.")))
            .child(cards)
            .child(div().h(px(1.)).flex_shrink_0().my_2().bg(theme.border_subtle))
            .child(heading(theme, tr("Language"), tr("Applies immediately.")))
            .child(div().flex().flex_col().gap_1().children(Language::ALL.map(|option| {
                radio(("language", option as usize), theme, option == language, option.name().into(), None)
                    .on_click(cx.listener(move |this, _, _, cx| this.apply_language(option, cx)))
            })))
            .into_any_element()
    }

    /// What is installed, what it is allowed to do, and what it still needs.
    ///
    /// Everything here is read from manifests and from the registry, so the
    /// list is complete whether or not a single component has been compiled —
    /// which is the whole point of an extension declaring itself in a file
    /// rather than at runtime. Nothing on this screen enters a sandbox.
    fn render_extensions(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let mut pane = div()
            .id("settings-extensions")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_3()
            .p_4()
            .overflow_y_scroll();

        // Built in, so it is offered whether or not this build can run
        // anybody else's.
        pane = pane.child(self.render_clients_extension(theme, cx));

        let Some(host) = &self.extensions else {
            return pane
                .child(
                    div()
                        .text_color(theme.text_muted)
                        .child(tr("Other extensions are not available in this build.")),
                )
                .into_any_element();
        };

        let installed = host.installed();

        pane = pane.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().font_weight(FontWeight::MEDIUM).text_color(theme.text).child(
                    match installed.len() {
                        0 => tr("No extensions installed").to_string(),
                        n => trn(n, "{n} extension", "{n} extensions"),
                    },
                ))
                .child(
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_faint)
                        .child(SharedString::from(trf(
                            "Installed in {path}. Switching one off takes effect at the next launch.",
                            &[("path", &host.root().display())],
                        ))),
                ),
        );

        for extension in installed {
            pane = pane.child(self.render_one_extension(&extension, theme, window, cx));
        }

        // Directories that would not load. Shown rather than only logged: an
        // extension that is installed and invisible is worse than one that is
        // installed and visibly broken.
        for problem in host.problems() {
            pane = pane.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.red.opacity(0.4))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(SharedString::from(
                                problem
                                    .dir
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_else(|| problem.dir.display().to_string()),
                            )),
                    )
                    .child(
                        div()
                            .text_size(theme.small_text_size)
                            .text_color(theme.red)
                            .child(SharedString::from(problem.why.clone())),
                    ),
            );
        }

        pane.into_any_element()
    }

    /// Clients, which comes with the app: added and taken away here, with
    /// nothing to install, and at once rather than at the next launch.
    fn render_clients_extension(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let on = self.settings.clients;

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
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
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(tr("Clients")),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme.small_text_size)
                            .text_color(theme.text_faint)
                            .child(if on { tr("Added") } else { tr("Built in") }),
                    )
                    .when(on, |row| {
                        row.child(
                            toggle("clients-open", theme, false)
                                .on_click(cx.listener(|_, _, window, cx| {
                                    window.dispatch_action(Box::new(crate::actions::OpenClients), cx)
                                }))
                                .child(tr("Open")),
                        )
                    })
                    .child(
                        toggle("clients-add", theme, !on)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_clients_enabled(!on, cx)))
                            .child(if on { tr("Remove") } else { tr("Add") }),
                    ),
            )
            .child(
                div()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_muted)
                    .child(trf(
                        "A client book and a sales board, built from your mail: everyone you write to and \
                         everything you have said to each other, notes and tags, a board of where each sale \
                         stands, and a way to write to a group of them at once. Opens from the Window menu, \
                         {shortcut}, or the mark beside a sender.",
                        &[("shortcut", &crate::keys::label("cmd-shift-c"))],
                    )),
            )
            .children(on.then(|| self.render_client_books(theme, cx)))
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(theme.text_faint)
                    .child(match on {
                        false => tr("Adding it indexes who is on each message, a few seconds' work in the background. \
                                  Nothing leaves this computer."),
                        true => tr("Removing it stops the index and puts Clients away. The book \u{2014} notes, tags, \
                                 the board \u{2014} is kept for if you add it back."),
                    }),
            )
            .into_any_element()
    }

    /// Which accounts' books Clients uses. A book switched off leaves the
    /// Clients sidebar, and so do the people whose mail is only in it.
    fn render_client_books(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let hidden: Vec<String> = cx
            .try_global::<crate::clients::ClientBook>()
            .map(|c| c.snapshot.hidden_books.clone())
            .unwrap_or_default();
        let mut list = div().flex().flex_col().gap_1().child(
            div()
                .text_size(theme.small_text_size)
                .text_color(theme.text_muted)
                .child(tr("Books to keep clients in")),
        );
        for account in &self.accounts {
            let email = peakmail_core::address::normalize(&account.email);
            let shown = !hidden.contains(&email);
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        switch(("client-book", account.id.0 as usize), theme, shown).on_click(cx.listener(
                            move |_, _, _, cx| {
                                let Some(book) = cx.try_global::<crate::clients::ClientBook>().map(|c| c.book.clone())
                                else {
                                    return;
                                };
                                if let Err(e) = book.set_book_hidden(&email, shown) {
                                    log::warn!("putting a book away: {e:#}");
                                }
                                crate::clients::reload(cx);
                            },
                        )),
                    )
                    .child(div().size(px(7.)).rounded_full().bg(theme.account_color(account.color)))
                    .child(
                        div()
                            .text_size(theme.small_text_size)
                            .text_color(if shown { theme.text } else { theme.text_faint })
                            .child(account.email.clone()),
                    ),
            );
        }
        list.into_any_element()
    }

    /// One extension: what it is, what it may do, and what it wants.
    fn render_one_extension(
        &self,
        extension: &peakmail_ext::registry::Installed,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host = self.extensions.as_ref().expect("checked by the caller");
        let status = host.status(extension);
        let id = extension.id().to_string();
        // What it will be at the next launch, where that has been changed
        // since this one: switching takes effect then, and the switch should
        // show what was chosen rather than spring back.
        let pending = self.extension_switches.get(&id).copied();
        let enabled = pending.unwrap_or(extension.enabled);
        let summary = match pending.filter(|on| *on != extension.enabled) {
            Some(true) => tr("On at next launch").to_string(),
            Some(false) => tr("Off at next launch").to_string(),
            None => status.summary(),
        };

        let manifest = &extension.manifest;

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            // Name, status and the switch.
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
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(SharedString::from(manifest.name.clone())),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme.small_text_size)
                            .text_color(match status.wants_attention() && pending.is_none() {
                                true => theme.red,
                                false => theme.text_faint,
                            })
                            .child(SharedString::from(summary)),
                    )
                    .child({
                        let for_toggle = id.clone();
                        switch(SharedString::from(format!("ext-{id}")), theme, enabled).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.set_extension_enabled(&for_toggle, !enabled, cx);
                            }),
                        )
                    }),
            )
            .children((!manifest.description.trim().is_empty()).then(|| {
                div()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_muted)
                    .child(SharedString::from(manifest.description.clone()))
            }))
            // What it was told, and what it is still waiting for.
            .children((!manifest.settings().is_empty()).then(|| {
                div().flex().flex_col().gap_2().children(
                    manifest
                        .settings()
                        .iter()
                        .map(|decl| self.render_extension_setting(&id, decl, theme, window, cx)),
                )
            }))
            // Saving is explicit. A secret written to disk on every keystroke
            // is a secret written to disk forty times, and the half-typed ones
            // are as real as the last.
            .children((!manifest.settings().is_empty()).then(|| {
                let for_save = id.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(10.))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(trf(
                                "Saved to {path}",
                                &[("path", &extension.config_file().display())],
                            ))),
                    )
                    .child(
                        toggle(SharedString::from(format!("save-{id}")), theme, false)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.save_extension_settings(&for_save, cx);
                            }))
                            .child(tr("Save")),
                    )
            }))
            // Why it will not start, where that is the answer. The one thing
            // somebody in this pane needs and cannot get from anywhere else.
            .children(match &status {
                crate::extensions::Status::Failed(why) => Some(
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(theme.red)
                        .child(SharedString::from(why.clone())),
                ),
                _ => None,
            })
            .into_any_element()
    }

    /// One declared setting, as a labelled field.
    ///
    /// The label and the description come from the manifest, so this screen
    /// describes a setting it has never seen before — which is the whole point
    /// of an extension declaring what it wants rather than documenting it.
    fn render_extension_setting(
        &self,
        extension: &str,
        decl: &peakmail_ext::manifest::ConfigDecl,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(state) = self.settings_ui.as_ref() else { return div().into_any_element() };
        if decl.is_list() {
            return self.render_extension_list(extension, decl, theme, window, cx);
        }
        let Some(input) = state.extensions.field(extension, decl.key.as_str()) else {
            return div().into_any_element();
        };

        let input = input.clone();
        let focused = input.read(cx).focus_handle.is_focused(window);
        let empty = input.read(cx).text().trim().is_empty();
        // A required setting with nothing in it is the one thing on this
        // screen somebody has to act on, so it is the one thing coloured.
        let wanting = empty && decl.required && decl.default.is_none();

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.small_text_size)
                            .text_color(match wanting {
                                true => theme.red,
                                false => theme.text_faint,
                            })
                            .child(SharedString::from(decl.title.clone())),
                    )
                    .children((!decl.description.trim().is_empty()).then(|| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(decl.description.clone()))
                    })),
            )
            // A short list of values is picked from rather than typed, and
            // applied as soon as it is picked: there is nothing half-done
            // about choosing one of four.
            .when(!decl.choices.is_empty(), |this| {
                let current = match input.read(cx).text().trim() {
                    "" => decl.default.clone().unwrap_or_default(),
                    text => text.to_string(),
                };
                this.child(div().flex().flex_wrap().gap_1().children(decl.choices.iter().map(|choice| {
                    let (input, choice, extension) = (input.clone(), choice.clone(), extension.to_string());
                    toggle(
                        SharedString::from(format!("choice-{extension}-{}-{choice}", decl.key)),
                        theme,
                        current == choice,
                    )
                    .child(SharedString::from(choice.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        input.update(cx, |input, cx| input.set_content(choice.clone(), cx));
                        this.save_extension_settings(&extension, cx);
                    }))
                })))
            })
            .when(decl.choices.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .px_2()
                        .py_1p5()
                        .rounded_md()
                        .bg(theme.background)
                        .border_1()
                        .border_color(match (focused, wanting) {
                            (true, _) => theme.focus_ring,
                            (false, true) => theme.red.opacity(0.5),
                            (false, false) => theme.border,
                        })
                        .child(input),
                )
            })
            .into_any_element()
    }

    /// A list setting: a card per row, a field per column, and a way to add
    /// and remove rows. Saved with the rest of the extension's settings.
    fn render_extension_list(
        &self,
        extension: &str,
        decl: &peakmail_ext::manifest::ConfigDecl,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use peakmail_ext::manifest::FieldKind;

        let key = decl.key.to_string();
        let rows = self
            .settings_ui
            .as_ref()
            .and_then(|s| s.extensions.lists.get(&(extension.to_string(), key.clone())))
            .cloned()
            .unwrap_or_default();

        let boxed = |input: Entity<TextInput>, window: &Window, cx: &App| {
            let focused = input.read(cx).focus_handle.is_focused(window);
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme.background)
                .border_1()
                .border_color(if focused { theme.focus_ring } else { theme.border })
                .child(input)
        };

        let cards = rows.iter().enumerate().map(|(index, row)| {
            let mut line = div().flex().items_center().gap_2();
            let mut below = Vec::new();
            let mut first_text = true;

            for field in &decl.fields {
                let Some(input) = row.get(field.key.as_str()).cloned() else { continue };
                match field.kind {
                    FieldKind::Switch => {
                        let on = input.read(cx).text().trim() == "true";
                        let track = SharedString::from(format!("list-{extension}-{key}-{index}-{}-track", field.key));
                        let extension = extension.to_string();
                        line = line.child(
                            div()
                                .id(SharedString::from(format!("list-{extension}-{key}-{index}-{}", field.key)))
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    input.update(cx, |input, cx| {
                                        input.set_content(if on { "false" } else { "true" }, cx)
                                    });
                                    if let Some(state) = this.settings_ui.as_mut() {
                                        state.extensions.edited.insert(extension.clone());
                                    }
                                    cx.notify();
                                }))
                                .child(switch(track, theme, on))
                                .child(
                                    div()
                                        .text_size(theme.small_text_size)
                                        .text_color(theme.text_muted)
                                        .child(SharedString::from(field.title.clone())),
                                ),
                        );
                    }
                    FieldKind::Text if first_text => {
                        first_text = false;
                        line = line.child(boxed(input, window, cx));
                    }
                    _ => below.push(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(theme.text_faint)
                                    .child(SharedString::from(field.title.clone())),
                            )
                            .child(boxed(input, window, cx)),
                    ),
                }
            }

            let (for_remove, key_remove) = (extension.to_string(), key.clone());
            line = line.child(
                div()
                    .id(SharedString::from(format!("list-{extension}-{key}-{index}-remove")))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .hover(|s| s.text_color(theme.red))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.remove_list_row(&for_remove, &key_remove, index, cx)
                    }))
                    .child(tr("Remove")),
            );

            // Each row its own raised card, so where one label ends and the
            // next begins is plain at a glance rather than read off a rule.
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .bg(theme.elevated)
                .border_1()
                .border_color(theme.border)
                .child(line)
                .children(below)
        });

        let (for_add, key_add) = (extension.to_string(), key.clone());
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.small_text_size)
                            .text_color(theme.text_faint)
                            .child(SharedString::from(decl.title.clone())),
                    )
                    .children((!decl.description.trim().is_empty()).then(|| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(10.))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(decl.description.clone()))
                    })),
            )
            .children(cards)
            .child(
                div().flex().child(
                    toggle(SharedString::from(format!("list-{extension}-{key}-add")), theme, false)
                        .on_click(cx.listener(move |this, _, _, cx| this.add_list_row(&for_add, &key_add, cx)))
                        .child(tr("Add")),
                ),
            )
            .into_any_element()
    }

    /// What the reader is allowed to fetch on your behalf.
    fn render_reading_settings(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let on = self.settings.load_remote_images;

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(
                theme,
                tr("Images"),
                tr("Fetching an image from a sender's server tells them when \
                    their mail was opened, and from where. Off, every message \
                    still offers to load its own."),
            ))
            .child(
                checkbox("remote-images", theme, on, tr("Load images in messages").into())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_remote_images_now(cx))),
            )
            .children(self.render_trusted_senders(theme, cx))
            .child(heading(
                theme,
                tr("Sender logos"),
                tr("A company's logo in place of its initials. It is asked for \
                    from the company once and kept, never for each message."),
            ))
            .child(
                checkbox("sender-logos", theme, self.settings.sender_logos, tr("Show the logos of senders").into())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sender_logos(cx))),
            )
            .into_any_element()
    }

    /// The senders whose images load without being asked for.
    ///
    /// Only when there are any: an empty list would be a heading explaining a
    /// feature nobody has used yet, and the place this is actually set up is
    /// the message itself. What this pane is for is the other half — seeing
    /// the whole list at once, and undoing one without waiting for that
    /// sender to write again.
    fn render_trusted_senders(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let domains = self.images.domains();
        if domains.is_empty() {
            return None;
        }

        Some(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_faint)
                        .child(trn(
                            domains.len(),
                            "Images always load from this sender:",
                            "Images always load from these {n} senders:",
                        )),
                )
                .children(domains.into_iter().map(|domain| {
                    let id = SharedString::from(domain.clone());
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme.panel)
                        .text_size(theme.small_text_size)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .line_clamp(1)
                                .text_color(theme.text)
                                .child(id.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("forget-sender-{id}")))
                                .flex_shrink_0()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .cursor_pointer()
                                .text_color(theme.text_muted)
                                .hover(|s| s.bg(theme.hover).text_color(theme.text)).pressed(|s| s.bg(theme.selected))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.forget_image_domain(domain.clone(), cx)
                                }))
                                .child(tr("Stop")),
                        )
                }))
                .into_any_element(),
        )
    }

    /// What the sidebar shows above the accounts.
    fn render_sidebar_settings(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let on = self.settings.unified_inbox;

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(
                theme,
                tr("Folder pane"),
                tr("\u{201c}All Mail\u{201d} stacks every account\u{2019}s inbox \
                    into one list. Useful for triage, and off unless you want it."),
            ))
            .child(
                checkbox("unified-inbox", theme, on, tr("Show All Mail").into())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_unified_inbox_now(cx))),
            )
            .child(heading(
                theme,
                tr("Inbox tabs"),
                tr("Shows a Gmail inbox in the tabs Gmail sorts it into. The number \
                    beside it is then the unread mail in the first of them."),
            ))
            .child(
                checkbox("inbox-tabs", theme, self.settings.inbox_tabs, tr("Show Gmail\u{2019}s tabs").into())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_inbox_tabs(cx))),
            )
            .into_any_element()
    }

    /// How the message list draws itself: the row shape, and what goes in it.
    fn render_message_list_settings(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = &self.settings.messages;

        let body = match settings.density {
            // Slim rows are columns, so the choice is which columns.
            Density::Slim => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(caption(theme, tr("Columns")))
                .children(Column::ALL.map(|column| {
                    let on = settings.columns.shows(column);
                    // The last remaining column cannot be turned off: a row
                    // with nothing in it is not a state worth being able to
                    // click your way into.
                    let locked = !settings.columns.can_toggle(column);
                    checkbox(("column", column as usize), theme, on, column.label().into())
                        .when(locked, |s| s.opacity(0.5))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_column(column, cx)))
                })),

            // Detail rows have a preview, and the question is how much of it.
            Density::Detail => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(caption(theme, tr("Message preview")))
                .children(Preview::ALL.map(|option| {
                    radio(("preview", option as usize), theme, option == settings.preview, option.label().into(), None)
                        .on_click(cx.listener(move |this, _, _, cx| this.choose_preview(option, cx)))
                })),
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(theme, tr("Message list"), tr("Applies immediately.")))
            .child(div().flex().flex_col().gap_1().children(Density::ALL.map(|option| {
                let selected = option == self.settings.messages.density;
                radio(
                    ("density", option as usize),
                    theme,
                    selected,
                    option.label().into(),
                    Some(option.description().into()),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.choose_density(option, cx)))
            })))
            .child(body)
            .into_any_element()
    }

}

const PICTURE_WIDTH: f32 = 132.;

/// A small drawing of the window in one theme.
fn picture(shown: &Theme, width: f32) -> Div {
    let bar = |color, w: f32| div().h(px(4.)).w(px(w)).rounded_full().bg(color);
    div()
        .flex()
        .w(px(width))
        .h(px(80.))
        .flex_shrink_0()
        .overflow_hidden()
        .bg(shown.canvas)
        .child(div().w(px(width * 0.1)).h_full().flex_shrink_0().bg(shown.rail))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .p_1()
                .child(bar(shown.primary, width * 0.25))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .gap_1p5()
                        .p_1()
                        .rounded_sm()
                        .bg(shown.background)
                        .child(bar(shown.accent, width * 0.3))
                        .child(bar(shown.text_muted, width * 0.55))
                        .child(bar(shown.text_faint, width * 0.45))
                        .child(bar(shown.text_muted, width * 0.5)),
                ),
        )
}

/// A theme to pick: its picture, ringed when it is the one, over its name.
fn theme_card(
    id: impl Into<ElementId>,
    theme: &Theme,
    on: bool,
    label: &'static str,
    pictures: Vec<Div>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .items_center()
        .gap_1p5()
        .cursor_pointer()
        .child(
            div()
                .flex()
                .p(px(2.))
                .rounded(px(tokens::PANE_RADIUS))
                .border_2()
                .border_color(if on { theme.accent } else { theme.border })
                .children(pictures),
        )
        .child(
            div()
                .text_color(theme.text)
                .when(on, |s| s.font_weight(FontWeight::SEMIBOLD))
                .child(label),
        )
}

/// A page with nothing around its controls but room, which scrolls.
fn page(id: &'static str) -> Stateful<Div> {
    div().id(id).flex().flex_col().flex_1().min_w_0().gap_3().p_4().overflow_y_scroll()
}

/// A section's name, bold, and the one line that says what it is about.
fn heading(theme: &Theme, title: &'static str, detail: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_size(px(tokens::HEADING))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(title),
        )
        .child(div().text_size(theme.small_text_size).text_color(theme.text_muted).child(detail))
}

/// A label above a group of controls.
pub(crate) fn caption(theme: &Theme, text: &'static str) -> Div {
    div()
        .text_size(theme.small_text_size)
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_muted)
        .child(text)
}

/// One of several, as a ring that fills, with its words beside it.
pub(crate) fn radio(
    id: impl Into<ElementId>,
    theme: &Theme,
    on: bool,
    label: SharedString,
    detail: Option<SharedString>,
) -> Stateful<Div> {
    let ring = div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(16.))
        .rounded_full()
        .border_1()
        .border_color(if on { theme.accent } else { theme.text_faint })
        .when(on, |s| s.child(div().size(px(8.)).rounded_full().bg(theme.accent)));
    choice(id, theme, ring, label, detail)
}

/// On or off, as a box that is ticked, with its words beside it.
pub(crate) fn checkbox(id: impl Into<ElementId>, theme: &Theme, on: bool, label: SharedString) -> Stateful<Div> {
    let square = div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(16.))
        .rounded(px(3.))
        .border_1()
        .border_color(if on { theme.primary } else { theme.text_faint })
        .when(on, |s| {
            s.bg(theme.primary)
                .text_color(theme.on_primary)
                .text_size(px(11.))
                .line_height(px(14.))
                .child("\u{2713}")
        });
    choice(id, theme, square, label, None)
}

fn choice(
    id: impl Into<ElementId>,
    theme: &Theme,
    mark: Div,
    label: SharedString,
    detail: Option<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2p5()
        .px_1()
        .py_1()
        .rounded(px(tokens::CONTROL_RADIUS))
        .cursor_pointer()
        .hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected))
        .child(mark)
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(div().text_color(theme.text).child(label))
                .when_some(detail, |s, detail| {
                    s.child(div().text_size(theme.small_text_size).text_color(theme.text_faint).child(detail))
                }),
        )
}

/// An on/off switch: a track with a knob that sits right when on.
///
/// The one drawing of it, for everything that is a switch rather than a
/// choice — an extension, and an extension's work in a mailbox.
pub(crate) fn switch(id: impl Into<ElementId>, theme: &Theme, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .w(px(32.))
        .h(px(18.))
        .px(px(2.))
        .rounded_full()
        .cursor_pointer()
        .bg(if on { theme.accent } else { theme.border })
        .when(on, |s| s.justify_end())
        .child(div().size(px(14.)).rounded_full().bg(if on { theme.text_on_accent } else { theme.background }))
}

/// A small on/off or one-of-many control.
pub(crate) fn toggle(id: impl Into<ElementId>, theme: &Theme, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .h(px(tokens::CONTROL_HEIGHT))
        .px_3()
        .rounded(px(tokens::CONTROL_RADIUS))
        .cursor_pointer()
        .text_size(theme.small_text_size)
        .border_1()
        // Chosen is filled with the accent, so it reads at a glance.
        .when(on, |s| {
            s.border_color(theme.accent).bg(theme.accent).text_color(theme.text_on_accent)
        })
        .when(!on, |s| {
            s.border_color(theme.border)
                .text_color(theme.text)
                .hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_has_a_label() {
        for section in Section::ALL {
            assert!(!section.name().is_empty());
            assert!(!section.glyph().is_empty());
        }
    }

    #[test]
    fn the_pane_opens_on_accounts() {
        assert_eq!(SettingsState::default().section, Section::Accounts);
    }
}
