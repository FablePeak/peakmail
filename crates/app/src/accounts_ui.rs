//! Account management: the list, the editor, and the actions behind them.
//!
//! Everything about an account lives here rather than being split between a
//! renderer and the workspace, because the state is small and the operations
//! are all one thing — read `accounts.toml`, change one entry, write it back,
//! and put the secret somewhere that is not the file.
//!
//! Two rules shape the design. **Nothing is saved until Save is pressed**, so
//! the editor works on a draft and the file is untouched until then. And
//! **secrets never enter the draft on the way out**: an existing account's
//! password is not read back into the form, so a stray keystroke cannot
//! silently replace a working credential with a truncated one.

use crate::ui::prelude::*;
use crate::ui::{
    AnyElement, Context, Div, ElementId, Entity, FontWeight, Pixels, SharedString,
    Stateful, Window, div, px, transparent_black,
};
use peakmail_net::{
    AccountConfig, Auth, Config, Issuer, Probe, Provider, ProviderId, Security, Slot,
    config::app_password, oauth, probe, secrets,
};
use peakmail_store::Scope;

use crate::{
    i18n::{tr, trf, trn},
    popup::{ButtonKind, button},
    text_area::{AreaStyle, TextArea},
    text_input::TextInput,
    theme::Theme,
    workspace::Workspace,
};

/// Every text field in the editor, in tab order.
///
/// An enum rather than named struct members so the inputs can live in one
/// array: constructing the fields, reading them and clearing them are each one
/// line instead of one per field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Email,
    Password,
    ImapHost,
    ImapPort,
    ImapUser,
    SmtpHost,
    SmtpPort,
    SmtpUser,
    /// A Google Cloud client of the user's own, instead of the app's.
    ClientId,
    ClientSecret,
    /// The same for Microsoft, which gives a desktop app no secret. A field of
    /// its own, so that changing provider does not carry one's ID to the other.
    ApplicationId,
}

impl Field {
    pub const ALL: [Field; 12] = [
        Field::Name,
        Field::Email,
        Field::Password,
        Field::ImapHost,
        Field::ImapPort,
        Field::ImapUser,
        Field::SmtpHost,
        Field::SmtpPort,
        Field::SmtpUser,
        Field::ClientId,
        Field::ClientSecret,
        Field::ApplicationId,
    ];

    /// The fields a client of the user's own is typed into. The ID is first.
    fn client(issuer: Issuer) -> &'static [Field] {
        match issuer {
            Issuer::Google => &[Field::ClientId, Field::ClientSecret],
            Issuer::Microsoft => &[Field::ApplicationId],
        }
    }

    fn label(self) -> &'static str {
        match self {
            Field::Name => tr("Account name"),
            Field::Email => tr("Email address"),
            Field::Password => tr("Password"),
            Field::ImapHost => tr("Server"),
            Field::ImapPort => tr("Port"),
            Field::ImapUser => tr("Username"),
            Field::SmtpHost => tr("Server"),
            Field::SmtpPort => tr("Port"),
            Field::SmtpUser => tr("Username"),
            Field::ClientId => tr("Client ID"),
            Field::ClientSecret => tr("Client secret"),
            Field::ApplicationId => tr("Application (client) ID"),
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Field::Name => tr("Work"),
            Field::Email => "me@example.com",
            Field::Password => tr("App-specific password"),
            Field::ImapHost => "imap.example.com",
            Field::ImapPort => "993",
            Field::ImapUser => tr("Same as the address"),
            Field::SmtpHost => "smtp.example.com",
            Field::SmtpPort => "465",
            Field::SmtpUser => tr("Same as IMAP"),
            Field::ClientId => "\u{2026}.apps.googleusercontent.com",
            Field::ClientSecret => "GOCSPX-\u{2026}",
            Field::ApplicationId => "00000000-0000-0000-0000-000000000000",
        }
    }

    /// Whether the field is drawn as bullets.
    fn is_secret(self) -> bool {
        matches!(self, Field::Password | Field::ClientSecret)
    }
}

/// How the last tr("Test connection") went.
pub enum ProbeState {
    Idle,
    Running,
    Done(Probe),
}

/// How the last sign-in through the browser went.
pub enum SignInState {
    Idle,
    /// The browser is open and the loopback listener is waiting.
    Waiting,
    Done(String),
    Failed(String),
}

/// Which OAuth client the account's stored sign-in belongs to.
///
/// Read from the keychain off the UI thread, so an existing account starts
/// out not knowing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredClient {
    Unknown,
    /// The app's own, or nothing stored yet.
    BuiltIn,
    /// One of the user's own. Held whole, secret included, so signing in
    /// again with it does not need the secret typed a second time — which
    /// is also why the secret never goes back into the form.
    Own(oauth::ClientCredentials),
}

impl StoredClient {
    fn id(&self) -> Option<&str> {
        match self {
            StoredClient::Own(client) => Some(&client.client_id),
            StoredClient::Unknown | StoredClient::BuiltIn => None,
        }
    }
}

/// Where making a client of one's own is walked through.
const GOOGLE_CLIENT_GUIDE: &str = "https://github.com/FablePeak/peakmail/blob/master/docs/accounts.md#using-your-own-google-cloud-client";
const MICROSOFT_CLIENT_GUIDE: &str = "https://github.com/FablePeak/peakmail/blob/master/docs/accounts.md#the-microsoft-client";

/// Google makes no app passwords before this is on, and says only that the
/// setting is not available.
const TWO_STEP_VERIFICATION: &str = "https://myaccount.google.com/signinoptions/twosv";

/// How tall the signature's box is: a few lines of a typed signature
/// without scrolling, and a window onto a longer one.
const SIGNATURE_HEIGHT: f32 = 96.;

pub struct AccountEditor {
    /// The account being edited, or `None` when adding.
    pub index: Option<usize>,
    pub provider: ProviderId,
    /// Everything the form does not show — folders, sync limit, the
    /// `password_command` a hand-edited config may rely on — carried through
    /// unchanged so editing an account in the UI does not quietly discard it.
    pub carried: AccountConfig,
    pub auth: Auth,
    pub imap_security: Security,
    pub smtp_security: Security,
    pub color: u8,
    pub fields: [Entity<TextInput>; Field::ALL.len()],
    /// The signature, which is the one field that is not a single line.
    pub signature: Entity<TextArea>,
    /// The signature's box, which scrolls once the signature is taller than
    /// it: an HTML signature pasted in is dozens of lines.
    pub probe: ProbeState,
    pub sign_in: SignInState,
    /// Set once a sign-in has stored a refresh token for this draft, so Save
    /// knows the account is usable even though nothing in the form shows it.
    /// Holds who with, since the provider can still be changed afterwards.
    pub signed_in: Option<Issuer>,
    /// Whether the account already had its credential when the editor opened.
    ///
    /// Kept separate from `signed_in` so that editing a working OAuth
    /// account — to rename it, say — does not demand a fresh trip through the
    /// browser, while a brand new one does.
    pub had_token: bool,
    /// Whether the client fields are showing, which is also whether signing
    /// in uses them rather than the app's client.
    pub own_client: bool,
    pub stored_client: StoredClient,
    pub problems: Vec<String>,
    /// The address Save has said will cost the mail downloaded from the one
    /// before it. Pressed again with the same address, it goes ahead.
    confirmed_address: Option<String>,
    pub busy: bool,
}

impl AccountEditor {
    fn new(
        index: Option<usize>,
        account: &AccountConfig,
        had_token: bool,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let fields = std::array::from_fn(|i| {
            let field = Field::ALL[i];
            let input = cx.new(|cx| match field.is_secret() {
                true => TextInput::masked(field.placeholder(), cx),
                false => TextInput::new(field.placeholder(), cx),
            });

            // Secrets are deliberately not loaded back in. The keychain can
            // return them, but a form pre-filled with a working password is a
            // form that can destroy one by accident.
            let value = match field {
                Field::Name => account.name.clone(),
                Field::Email => account.email.clone(),
                Field::ImapHost => account.imap_host.clone(),
                Field::ImapPort => account.imap_port.to_string(),
                Field::ImapUser => account.imap_user.clone().unwrap_or_default(),
                Field::SmtpHost => account.smtp_host.clone().unwrap_or_default(),
                Field::SmtpPort => account.smtp_port.to_string(),
                Field::SmtpUser => account.smtp_user.clone().unwrap_or_default(),
                // The client ID arrives from the keychain once it has been
                // read; see `Workspace::stored_client_loaded`.
                Field::Password
                | Field::ClientId
                | Field::ClientSecret
                | Field::ApplicationId => String::new(),
            };
            if !value.is_empty() {
                input.update(cx, |input, cx| input.set_content(value, cx));
            }
            input
        });

        let signature = cx.new(|cx| {
            let mut area = TextArea::new(tr("Signed off with\u{2026}"), cx);
            area.set_text(account.signature.clone(), cx);
            area
        });

        Self {
            index,
            provider: Provider::for_account(account).id,
            carried: account.clone(),
            auth: account.auth,
            imap_security: account.imap_security,
            smtp_security: account.smtp_security,
            color: account.color,
            fields,
            signature,
            probe: ProbeState::Idle,
            sign_in: SignInState::Idle,
            signed_in: None,
            had_token,
            // A build with no client of its own can only sign in with the
            // user's, so the fields are simply there.
            own_client: account
                .auth
                .issuer()
                .is_some_and(|issuer| !oauth::ClientCredentials::is_available(issuer)),
            stored_client: match index.is_some() && account.auth.issuer().is_some() {
                true => StoredClient::Unknown,
                false => StoredClient::BuiltIn,
            },
            problems: Vec::new(),
            confirmed_address: None,
            busy: false,
        }
    }

    /// The client ID the form says to sign in with, or `None` for the app's.
    fn chosen_client_id(&self, cx: &Context<Workspace>) -> Option<String> {
        let field = Field::client(self.auth.issuer()?)[0];
        self.own_client.then(|| self.value(field, cx)).filter(|id| !id.is_empty())
    }

    /// Who `stored_client` is a client of: whoever was last signed in with.
    fn stored_issuer(&self) -> Option<Issuer> {
        self.signed_in.or(self.carried.auth.issuer())
    }

    /// Whether there is a sign-in stored for the way the form now signs in.
    ///
    /// A password, or the other issuer's token, is not one.
    fn connected(&self) -> bool {
        has_sign_in(self.auth, self.signed_in, self.had_token.then_some(self.carried.auth))
    }

    /// Starts the sign-in part of the form over, after a change of how the
    /// account signs in: what it said was about the other way.
    fn auth_changed(&mut self) {
        self.sign_in = SignInState::Idle;
        self.probe = ProbeState::Idle;
        self.problems.clear();
        self.own_client = self.auth.issuer().is_some_and(|issuer| {
            !oauth::ClientCredentials::is_available(issuer)
                || (self.stored_issuer() == Some(issuer)
                    && matches!(self.stored_client, StoredClient::Own(_)))
        });
    }

    /// Whether the form names a different client from the one the stored
    /// sign-in belongs to, so that saving as it stands would pair a token
    /// with a client that will not honour it.
    fn client_changed(&self, cx: &Context<Workspace>) -> bool {
        client_differs(&self.stored_client, self.chosen_client_id(cx).as_deref())
    }

    fn input(&self, field: Field) -> &Entity<TextInput> {
        &self.fields[Field::ALL.iter().position(|f| *f == field).unwrap_or(0)]
    }

    fn value(&self, field: Field, cx: &Context<Workspace>) -> String {
        self.input(field).read(cx).text().trim().to_string()
    }

    /// The password to store or to test, empty for the one already stored, or
    /// what is wrong with what was typed.
    fn password(&self, cx: &Context<Workspace>) -> Result<String, &'static str> {
        // Typed before the form was switched to the browser, it is no longer
        // how this account signs in.
        if self.auth != Auth::Password {
            return Ok(String::new());
        }
        let typed = self.value(Field::Password, cx);
        match Provider::get(self.provider).app_passwords_at {
            Some(_) => {
                checked_app_password(&typed, self.had_token && self.carried.auth == Auth::Password)
            }
            None => Ok(typed),
        }
    }

    /// The account the form currently describes.
    fn to_config(&self, cx: &Context<Workspace>) -> AccountConfig {
        let optional = |value: String| Some(value).filter(|v| !v.is_empty());

        let email = self.value(Field::Email, cx);
        AccountConfig {
            // Its address is name enough for one nobody has named.
            name: optional(self.value(Field::Name, cx)).unwrap_or_else(|| email.clone()),
            email,
            imap_host: self.value(Field::ImapHost, cx),
            // An unparseable port becomes 0, which validation rejects by
            // name — better than silently substituting 993 for a typo.
            imap_port: self.value(Field::ImapPort, cx).parse().unwrap_or(0),
            imap_user: optional(self.value(Field::ImapUser, cx)),
            imap_security: self.imap_security,
            smtp_host: optional(self.value(Field::SmtpHost, cx)),
            smtp_port: self.value(Field::SmtpPort, cx).parse().unwrap_or(0),
            smtp_user: optional(self.value(Field::SmtpUser, cx)),
            smtp_security: self.smtp_security,
            auth: self.auth,
            color: self.color,
            signature: self.signature.read(cx).text().trim_end().to_string(),
            ..self.carried.clone()
        }
    }

    /// Whether this is a new account that is signed in to in the browser.
    ///
    /// Signing in then says everything there is to say, address included, so
    /// the form asks nothing else and there is no Save to press after it.
    fn adds_by_browser(&self) -> bool {
        self.index.is_none() && self.auth.issuer().is_some()
    }

    fn title(&self) -> &'static str {
        match self.index {
            Some(_) => crate::i18n::tr("Edit account"),
            None => crate::i18n::tr("Add account"),
        }
    }
}

/// Whether an account has a credential to sync with.
///
/// Answering it means asking the keychain, which shells out — so it is
/// resolved on a background thread and rendered from whatever is known so far,
/// rather than blocking a frame on `security(1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialStatus {
    Unknown,
    Present,
    Missing,
}

/// The Accounts section's state: what is on disk, and what is being edited.
#[derive(Default)]
pub struct AccountsState {
    pub accounts: Vec<AccountConfig>,
    /// One entry per account, in the same order.
    pub credentials: Vec<CredentialStatus>,
    pub editor: Option<AccountEditor>,
    /// A line under the list — an error from loading or saving, or a
    /// confirmation that something was written.
    pub notice: Option<Notice>,
    /// The account whose Remove button has been pressed once.
    ///
    /// Removing takes the downloaded mail with it, so the button asks before
    /// it does that — as a second press rather than a dialog, because the
    /// thing being confirmed is the button you are already looking at.
    pub confirming_removal: Option<usize>,
    /// The orphan whose Remove button has been pressed once.
    pub confirming_orphan: Option<peakmail_core::AccountId>,
    loaded: bool,
}

pub struct Notice {
    pub text: String,
    pub is_error: bool,
}

impl AccountsState {
    /// Reads `accounts.toml`, once per time the pane is opened.
    ///
    /// Re-reading on every frame would put a file read in the render path,
    /// which is the one thing this codebase does not do.
    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        match Config::load(Config::default_path()) {
            Ok(config) => self.set_accounts(config.accounts),
            Err(e) => {
                self.notice = Some(Notice {
                    text: trf("Could not read accounts.toml: {error}", &[("error", &format!("{e:#}"))]),
                    is_error: true,
                })
            }
        }
    }

    /// Replaces the list, resetting what is known about each credential.
    ///
    /// One method so the parallel `credentials` vector cannot drift out of
    /// step with the accounts it describes.
    fn set_accounts(&mut self, accounts: Vec<AccountConfig>) {
        self.credentials = vec![CredentialStatus::Unknown; accounts.len()];
        self.accounts = accounts;
        // Indices just moved; an armed button would now point at whichever
        // account slid into that slot.
        self.confirming_removal = None;
        self.confirming_orphan = None;
    }

    pub fn credential(&self, index: usize) -> CredentialStatus {
        self.credentials.get(index).copied().unwrap_or(CredentialStatus::Unknown)
    }
}

// ---------------------------------------------------------------- actions

impl Workspace {
    fn accounts_mut(&mut self) -> Option<&mut AccountsState> {
        self.settings_ui.as_mut().map(|state| &mut state.accounts)
    }

    fn editor_mut(&mut self) -> Option<&mut AccountEditor> {
        self.accounts_mut()?.editor.as_mut()
    }

    /// Called when the Accounts section is shown. Reads the file once, then
    /// checks the keychain off the UI thread.
    pub fn load_accounts(&mut self, cx: &mut Context<Self>) {
        let Some(accounts) = self.accounts_mut() else { return };
        if accounts.loaded {
            return;
        }
        accounts.ensure_loaded();
        self.refresh_account_credentials(cx);
    }

    /// Fills in which accounts actually have a credential stored.
    pub fn refresh_account_credentials(&mut self, cx: &mut Context<Self>) {
        let Some(accounts) = self.settings_ui.as_ref().map(|s| s.accounts.accounts.clone())
        else {
            return;
        };
        if accounts.is_empty() {
            return;
        }

        cx.spawn(async move |this, cx| {
            let statuses = cx
                .background_executor()
                .spawn(async move {
                    accounts
                        .iter()
                        .map(|account| match account.has_stored_credential() {
                            true => CredentialStatus::Present,
                            false => CredentialStatus::Missing,
                        })
                        .collect::<Vec<_>>()
                })
                .await;

            this.update(cx, |this, cx| {
                if let Some(accounts) = this.accounts_mut()
                    // The list can have changed while the keychain was being
                    // read; a mismatched length means these answers are about
                    // accounts that are no longer there.
                    && accounts.accounts.len() == statuses.len()
                {
                    accounts.credentials = statuses;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn add_account(&mut self, cx: &mut Context<Self>) {
        let mut account = AccountConfig {
            // A new account takes the next colour along, so accounts stay
            // visually distinct in the sidebar without anyone choosing.
            color: self
                .settings_ui
                .as_ref()
                .map_or(0, |s| s.accounts.accounts.len() as u8),
            ..Default::default()
        };
        // The one most people come with. The others are a press away.
        let google = Provider::get(ProviderId::Google);
        google.apply_to(&mut account);
        account.auth = way_in(google);

        let mut editor = AccountEditor::new(None, &account, false, cx);
        // Told, for with no address yet there is nothing to guess it from.
        editor.provider = ProviderId::Google;
        if let Some(accounts) = self.accounts_mut() {
            accounts.notice = None;
            accounts.editor = Some(editor);
        }
        cx.notify();
    }

    pub fn edit_account(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(account) = self
            .settings_ui
            .as_ref()
            .and_then(|s| s.accounts.accounts.get(index))
            .cloned()
        else {
            return;
        };

        // What is already stored decides whether Save can demand a sign-in.
        // Read from the status the pane has already computed, so opening an
        // editor never blocks a frame on the keychain.
        let had_token = self
            .settings_ui
            .as_ref()
            .is_some_and(|s| s.accounts.credential(index) != CredentialStatus::Missing);

        let editor = AccountEditor::new(Some(index), &account, had_token, cx);
        let unknown = editor.stored_client == StoredClient::Unknown;
        if let Some(accounts) = self.accounts_mut() {
            accounts.notice = None;
            accounts.editor = Some(editor);
        }
        cx.notify();

        // Which client the sign-in belongs to decides what the form shows and
        // whether Save has to ask for a new sign-in. A keychain read, so not
        // on this thread.
        if unknown && let Some(issuer) = account.auth.issuer() {
            let email = account.email.clone();
            cx.spawn(async move |this, cx| {
                let stored = cx
                    .background_executor()
                    .spawn(async move { oauth::ClientCredentials::stored(issuer, &email) })
                    .await;
                this.update(cx, |this, cx| this.stored_client_loaded(index, issuer, stored, cx))
                    .ok();
            })
            .detach();
        }
    }

    fn stored_client_loaded(
        &mut self,
        index: usize,
        issuer: Issuer,
        stored: anyhow::Result<Option<oauth::ClientCredentials>>,
        cx: &mut Context<Self>,
    ) {
        // The editor may have closed, or moved on to another account, while
        // the keychain was being asked.
        let Some(editor) = self
            .editor_mut()
            .filter(|e| e.index == Some(index) && e.stored_client == StoredClient::Unknown)
        else {
            return;
        };

        match stored {
            Ok(Some(client)) => {
                // Unless the form has moved on to another way of signing in.
                if editor.auth.issuer() == Some(issuer) {
                    editor.own_client = true;
                }
                let field = editor.input(Field::client(issuer)[0]).clone();
                let id = client.client_id.clone();
                editor.stored_client = StoredClient::Own(client);
                field.update(cx, |input, cx| input.set_content(id, cx));
            }
            Ok(None) => editor.stored_client = StoredClient::BuiltIn,
            // Left unknown, which never blocks a save; the next sync reports
            // the same failure with the account's name on it.
            Err(e) => log::warn!("could not read the account's {} client: {e:#}", issuer.name()),
        }
        cx.notify();
    }

    /// Shows or hides the client fields. Hiding them clears them, so
    /// nothing typed there can go on to matter without being seen.
    pub fn use_own_client(&mut self, own: bool, cx: &mut Context<Self>) {
        let Some(editor) = self.editor_mut() else { return };
        editor.own_client = own;
        if !own && let Some(issuer) = editor.auth.issuer() {
            let inputs: Vec<_> =
                Field::client(issuer).iter().map(|f| editor.input(*f).clone()).collect();
            for input in inputs {
                input.update(cx, |input, cx| input.set_content("", cx));
            }
        }
        cx.notify();
    }

    /// Whether the account form is open, which is the layer escape unwinds
    /// before the window itself.
    pub fn editing_account(&self) -> bool {
        self.settings_ui.as_ref().is_some_and(|state| state.accounts.editor.is_some())
    }

    pub fn close_account_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(accounts) = self.accounts_mut() {
            accounts.editor = None;
        }
        cx.notify();
    }

    /// Applies a provider preset to the open draft.
    pub fn choose_account_provider(&mut self, id: ProviderId, cx: &mut Context<Self>) {
        let Some(editor) = self.editor_mut() else { return };
        editor.provider = id;

        let provider = Provider::get(id);
        let mut draft = editor.carried.clone();
        provider.apply_to(&mut draft);

        // An account that is this provider's already keeps its own way in.
        editor.auth = match editor.index.is_some() && provider.matches(&editor.carried) {
            true => editor.carried.auth,
            false => way_in(provider),
        };
        editor.imap_security = draft.imap_security;
        editor.smtp_security = draft.smtp_security;
        // A preset that changed the servers invalidates whatever the last
        // test said about the old ones.
        editor.auth_changed();

        let host = draft.imap_host.clone();
        let smtp = draft.smtp_host.clone().unwrap_or_default();
        let (imap_port, smtp_port) = (draft.imap_port.to_string(), draft.smtp_port.to_string());

        // `Other` clears the servers rather than leaving the previous
        // provider's behind, which would look like a suggestion.
        let editor = self.editor_mut().expect("checked above");
        let fields = [
            (Field::ImapHost, host),
            (Field::ImapPort, imap_port),
            (Field::SmtpHost, smtp),
            (Field::SmtpPort, smtp_port),
        ];
        let inputs: Vec<_> = fields
            .iter()
            .map(|(field, value)| (editor.input(*field).clone(), value.clone()))
            .collect();
        for (input, value) in inputs {
            input.update(cx, |input, cx| input.set_content(value, cx));
        }
        cx.notify();
    }

    pub fn choose_account_color(&mut self, color: u8, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor_mut() {
            editor.color = color;
        }
        cx.notify();
    }

    pub fn choose_account_auth(&mut self, auth: Auth, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor_mut() {
            editor.auth = auth;
            editor.auth_changed();
        }
        cx.notify();
    }

    pub fn choose_imap_security(&mut self, security: Security, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor_mut() {
            editor.imap_security = security;
            editor.probe = ProbeState::Idle;
        }
        cx.notify();
    }

    pub fn choose_smtp_security(&mut self, security: Security, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor_mut() {
            editor.smtp_security = security;
            editor.probe = ProbeState::Idle;
        }
        cx.notify();
    }

    /// Writes the draft, its secrets, and the file.
    pub fn save_account(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.settings_ui.as_ref().and_then(|s| s.accounts.editor.as_ref())
        else {
            return;
        };

        let draft = editor.to_config(cx);
        let index = editor.index;
        let typed = editor.password(cx);
        let signed_in = editor.signed_in.is_some() && editor.signed_in == draft.auth.issuer();

        let mut problems: Vec<String> = draft
            .problems()
            .iter()
            .map(|problem| match problem.strip_suffix(" does not look like an email address.") {
                Some(address) => trf(
                    "{address} does not look like an email address.",
                    &[("address", &address)],
                ),
                None => crate::i18n::translated(problem),
            })
            .collect();
        let password = typed.unwrap_or_else(|problem| {
            problems.push(problem.to_string());
            String::new()
        });
        // An OAuth account with no token would save happily and then fail on
        // every sync, so the one thing the button cannot do for you is
        // required before it lets you leave.
        if let Some(issuer) = draft.auth.issuer() {
            let action = tr(draft.auth.label());
            if !editor.connected() {
                problems.push(trf(
                    "Press \u{201c}{action}\u{201d} to finish this account.",
                    &[("action", &action)],
                ));
            } else if editor.client_changed(cx) {
                // The client only takes effect through a sign-in, which is
                // what stores it beside a token it can refresh.
                problems.push(trf(
                    "Press \u{201c}{action}\u{201d} again to switch clients \u{2014} {issuer} \
                     only accepts a sign-in from the client that made it.",
                    &[("action", &action), ("issuer", &issuer.name())],
                ));
            }
        }
        if !problems.is_empty() {
            if let Some(editor) = self.editor_mut() {
                editor.problems = problems;
            }
            cx.notify();
            return;
        }

        // The address is the keychain key, so renaming it strands the old
        // entries. Cheaper to move them than to leave a password behind for
        // an address that no longer exists.
        let previous_email = index
            .and_then(|i| self.settings_ui.as_ref()?.accounts.accounts.get(i))
            .map(|account| account.email.clone())
            .filter(|email| *email != draft.email);

        let mut config = Config {
            accounts: self
                .settings_ui
                .as_ref()
                .map(|s| s.accounts.accounts.clone())
                .unwrap_or_default(),
        };
        // Adding an address that is already here is setting it up again, not
        // having it twice.
        let place = index.or_else(|| {
            config.accounts.iter().position(|a| a.email.eq_ignore_ascii_case(&draft.email))
        });
        let before = place.and_then(|i| config.accounts.get(i)).cloned();
        // A server or an address that changed is only seen by connecting again.
        let moved = before.as_ref().is_some_and(|before| reads_elsewhere(before, &draft));
        let readdressed = before.filter(|before| before.email != draft.email);

        // Mail from the old address goes when the new one is another mailbox,
        // and that is said before it is done.
        if let Some(before) = readdressed.as_ref().filter(|before| !same_mailbox(before, &draft)) {
            let downloaded = self.downloaded_from(&before.email);
            if downloaded > 0
                && let Some(editor) = self.editor_mut()
                && editor.confirmed_address.as_ref() != Some(&draft.email)
            {
                editor.confirmed_address = Some(draft.email.clone());
                editor.problems = vec![trf(
                    "{email} is another mailbox, so the {count} messages downloaded from {old} \
                     will be removed from this computer. Nothing is deleted on the server. \
                     Press Save again to go on.",
                    &[
                        ("email", &draft.email),
                        ("count", &crate::i18n::grouped(downloaded as usize)),
                        ("old", &before.email),
                    ],
                )];
                cx.notify();
                return;
            }
        }
        config.upsert(place, draft.clone());

        if let Some(editor) = self.editor_mut() {
            editor.problems.clear();
            editor.busy = true;
        }
        cx.notify();

        let added = index.is_none();
        // A new way in is worth trying at once, whatever came of the old one.
        let reconnected = signed_in || !password.is_empty();
        cx.spawn(async move |this, cx| {
            let email = draft.email.clone();
            let written = cx
                .background_executor()
                .spawn(async move {
                    if let Some(old) = previous_email {
                        migrate_secrets(&old, &email, signed_in);
                    }
                    if !password.is_empty() {
                        secrets::store(Slot::Password, &email, &password)?;
                    }
                    config.save().map(|()| config)
                })
                .await;

            this.update(cx, |this, cx| {
                if let Some(editor) = this.editor_mut() {
                    editor.busy = false;
                }
                match written {
                    Ok(config) => {
                        this.has_accounts = !config.accounts.is_empty();
                        if let Some(accounts) = this.accounts_mut() {
                            accounts.set_accounts(config.accounts);
                            accounts.editor = None;
                            accounts.notice = Some(Notice {
                                text: trf("Saved {email}.", &[("email", &draft.email)]),
                                is_error: false,
                            });
                        }
                        if let Some(before) = &readdressed {
                            this.leave_address(before, &draft, cx);
                        }
                        // A sync would carry the name and the colour across
                        // too, but an account that is merely configured and
                        // not yet reachable may not see one for a long time,
                        // and what you just chose should be in the sidebar.
                        if let Err(e) =
                            this.store.update_account(&draft.email, &draft.name, draft.color)
                        {
                            log::warn!("could not update {} locally: {e:#}", draft.email);
                        }
                        // The sidebar shows accounts, so it is now stale.
                        this.refresh_folders(cx);
                        this.refresh_account_credentials(cx);

                        if this.demo && this.settings.demo {
                            // An account belongs in the real mailbox, and
                            // that is where it gets synced: the copy that
                            // opens there starts on it straight away.
                            this.leave_demo(None, cx);
                        } else if added || reconnected || moved {
                            // A new account's mail, now rather than at the
                            // next launch: on a first run, an empty window
                            // after pressing Save reads as a failure.
                            this.account_problems
                                .remove(&crate::workspace::account_key(&draft.email));
                            this.watch_afresh();
                            this.sync_everything_soon(cx);
                            if added {
                                // And the window it arrives in, not the one
                                // that was in front of it.
                                this.select_scope(peakmail_store::Scope::Everything, cx);
                                this.say(
                                    trf(
                                        "Added {email}. Its mail is on its way.",
                                        &[("email", &draft.email)],
                                    ),
                                    cx,
                                );
                                this.back_to_mail(cx);
                            }
                        }
                    }
                    Err(e) => {
                        if let Some(accounts) = this.accounts_mut() {
                            accounts.notice = Some(Notice {
                                text: trf("Could not save: {error}", &[("error", &format!("{e:#}"))]),
                                is_error: true,
                            });
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Takes an account's old address out of the sidebar, once it is saved
    /// under a new one.
    ///
    /// Its mail stays when it is the same mailbox under another name, and goes
    /// when it is not: see [`peakmail_store::Store::readdress_account`].
    fn leave_address(&mut self, before: &AccountConfig, after: &AccountConfig, cx: &mut Context<Self>) {
        self.account_problems.remove(&crate::workspace::account_key(&before.email));
        self.settings.sidebar.readdress(&before.email, &after.email);
        self.persist_settings(cx);

        let local = |email: &str| {
            self.accounts.iter().find(|a| a.email.eq_ignore_ascii_case(email)).map(|a| a.id)
        };
        let Some(id) = local(&before.email) else { return };
        // Mail left from an earlier time at the new address is already the
        // account's, and there is room for one.
        let free = local(&after.email).is_none_or(|there| there == id);

        let left = if same_mailbox(before, after) && free {
            self.store.readdress_account(id, &after.email)
        } else {
            // Standing in a folder that is about to stop existing would leave
            // a live title over an empty list.
            if self.scope_belongs_to(id) {
                self.scope = Scope::Everything;
            }
            // Listed under the new address at once, not from its first login on:
            // one that is refused would otherwise be nowhere to be seen.
            self.store
                .delete_account(id)
                .and_then(|_| self.store.add_account(&after.name, &after.email, after.color))
                .map(|_| ())
        };
        if let Err(e) = left {
            log::error!("could not take {} out of the store: {e:#}", before.email);
        }
        self.reload(cx);
    }

    /// How many messages on this computer came from `email`.
    fn downloaded_from(&self, email: &str) -> u32 {
        self.accounts
            .iter()
            .filter(|a| a.email.eq_ignore_ascii_case(email))
            .flat_map(|a| self.mailboxes.iter().filter(move |m| m.account_id == a.id))
            .map(|m| m.total)
            .sum()
    }

    /// Removes an account: from the file, from the keychain, and from the
    /// local store.
    ///
    /// The downloaded mail goes with it. Leaving it behind was the earlier
    /// choice — an orphaned cache costs only disk — but it also left the
    /// account and its folders sitting in the sidebar with nothing behind
    /// them, and no way to see or reclaim what was still there. An account you
    /// removed should be gone.
    ///
    /// The first press arms the button and says how much mail is at stake; the
    /// second does it.
    pub fn remove_account(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.accounts_mut().is_some_and(|state| state.confirming_removal != Some(index)) {
            if let Some(state) = self.accounts_mut() {
                state.confirming_removal = Some(index);
                state.notice = None;
            }
            cx.notify();
            return;
        }

        let Some(accounts) = self.settings_ui.as_ref().map(|s| s.accounts.accounts.clone())
        else {
            return;
        };
        let mut config = Config { accounts };
        let Some(removed) = config.remove(index) else { return };

        // The store knows this account by address, which is the only name the
        // two halves share.
        let local = self
            .accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(&removed.email))
            .map(|a| a.id);

        let deleted = match local {
            Some(id) => {
                // Standing in a folder that is about to stop existing would
                // leave a live title over an empty list.
                if self.scope_belongs_to(id) {
                    self.scope = Scope::Everything;
                }
                match self.store.delete_account(id) {
                    Ok(count) => Some(count),
                    Err(e) => {
                        log::error!("failed to delete {} locally: {e:#}", removed.email);
                        None
                    }
                }
            }
            None => None,
        };

        self.has_accounts = !config.accounts.is_empty();
        if let Some(state) = self.accounts_mut() {
            state.set_accounts(config.accounts.clone());
            state.editor = None;
        }
        self.refresh_folders(cx);
        self.reload(cx);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let saved = cx.background_executor().spawn(async move { config.save() }).await;

            this.update(cx, |this, cx| {
                if let Some(accounts) = this.accounts_mut() {
                    accounts.notice = Some(match saved {
                        Ok(()) => Notice {
                            text: match deleted {
                                Some(0) | None => trf("Removed {email}.", &[("email", &removed.email)]),
                                Some(1) => trf(
                                    "Removed {email} and 1 downloaded message.",
                                    &[("email", &removed.email)],
                                ),
                                Some(n) => trf(
                                    "Removed {email} and {count} downloaded messages.",
                                    &[("email", &removed.email), ("count", &crate::i18n::grouped(n as usize))],
                                ),
                            },
                            is_error: false,
                        },
                        Err(e) => Notice {
                            text: trf("Could not save: {error}", &[("error", &format!("{e:#}"))]),
                            is_error: true,
                        },
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Mail on this machine belonging to an account that is no longer
    /// configured.
    ///
    /// Removing an account takes its mail with it now, but that was not always
    /// true, and a config edited by hand can leave one behind at any time. The
    /// store is what the sidebar draws from, so an account that is only in the
    /// store is an account you can see, search and click on, with no way to
    /// get rid of it. Listing them here is that way.
    fn orphaned_accounts(&self) -> Vec<(peakmail_core::AccountId, String, u32)> {
        let Some(state) = self.settings_ui.as_ref() else { return Vec::new() };

        self.accounts
            .iter()
            .filter(|local| {
                !state
                    .accounts
                    .accounts
                    .iter()
                    .any(|configured| configured.email.eq_ignore_ascii_case(&local.email))
            })
            .map(|local| {
                let downloaded =
                    self.mailboxes.iter().filter(|m| m.account_id == local.id).map(|m| m.total).sum();
                (local.id, local.email.clone(), downloaded)
            })
            .collect()
    }

    /// Deletes mail left behind by an account that is no longer configured.
    ///
    /// Two presses, like removing a configured account, and for the same
    /// reason: this is somebody's archive.
    pub fn remove_orphaned_account(
        &mut self,
        account: peakmail_core::AccountId,
        cx: &mut Context<Self>,
    ) {
        if self.accounts_mut().is_some_and(|state| state.confirming_orphan != Some(account)) {
            if let Some(state) = self.accounts_mut() {
                state.confirming_orphan = Some(account);
                state.notice = None;
            }
            cx.notify();
            return;
        }

        let email = self
            .accounts
            .iter()
            .find(|a| a.id == account)
            .map(|a| a.email.clone())
            .unwrap_or_default();

        if self.scope_belongs_to(account) {
            self.scope = Scope::Everything;
        }

        let removed = self.store.delete_account(account);
        if let Some(state) = self.accounts_mut() {
            state.confirming_orphan = None;
            state.notice = Some(match removed {
                Ok(0) => Notice { text: trf("Removed {email}.", &[("email", &email)]), is_error: false },
                Ok(1) => Notice {
                    text: trf("Removed {email} and 1 downloaded message.", &[("email", &email)]),
                    is_error: false,
                },
                Ok(n) => Notice {
                    text: trf(
                        "Removed {email} and {count} downloaded messages.",
                        &[("email", &email), ("count", &crate::i18n::grouped(n as usize))],
                    ),
                    is_error: false,
                },
                Err(e) => Notice {
                    text: trf("Could not remove: {error}", &[("error", &format!("{e:#}"))]),
                    is_error: true,
                },
            });
        }

        self.refresh_folders(cx);
        self.reload(cx);
        cx.notify();
    }

    /// Whether the view is currently inside this account.
    fn scope_belongs_to(&self, account: peakmail_core::AccountId) -> bool {
        match self.scope {
            Scope::Account(id) => id == account,
            Scope::Mailbox(id) => {
                self.mailboxes.iter().any(|m| m.id == id && m.account_id == account)
            }
            Scope::Everything | Scope::Drafts => false,
        }
    }

    /// Runs the connection test against the draft as it currently stands.
    ///
    /// Against the draft rather than the saved account on purpose: the whole
    /// point is to find out whether these settings work before committing
    /// them.
    pub fn test_account(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.settings_ui.as_ref().and_then(|s| s.accounts.editor.as_ref())
        else {
            return;
        };

        let draft = editor.to_config(cx);
        let typed = editor.password(cx);

        let mut problems = draft.problems();
        let password = typed.unwrap_or_else(|problem| {
            problems.push(problem.to_string());
            String::new()
        });
        if !problems.is_empty() {
            if let Some(editor) = self.editor_mut() {
                editor.problems = problems;
            }
            cx.notify();
            return;
        }

        if let Some(editor) = self.editor_mut() {
            editor.problems.clear();
            editor.probe = ProbeState::Running;
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // A password typed but not yet saved has to reach the
                    // test somehow, and the credential resolver only reads
                    // stored ones. Putting it in the draft keeps it in memory
                    // rather than writing a secret the user has not committed
                    // to.
                    let mut draft = draft;
                    if !password.is_empty() {
                        draft.password = Some(password);
                    }
                    probe::test_account(&draft).await
                })
                .await;

            this.update(cx, |this, cx| {
                if let Some(editor) = this.editor_mut() {
                    editor.probe = ProbeState::Done(result);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs the browser sign-in the form is set to, and stores the refresh
    /// token.
    pub fn sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.settings_ui.as_ref().and_then(|s| s.accounts.editor.as_ref())
        else {
            return;
        };

        let Some(issuer) = editor.auth.issuer() else { return };

        let hint = editor.value(Field::Email, cx);
        let own = editor.own_client;

        // Settled here rather than in the browser, so a mistake in the
        // fields shows up before anything opens. The app's client can only
        // be missing from a build that was never given one, and then the
        // fields are showing anyway.
        let client = match own {
            false => oauth::ClientCredentials::bundled(issuer),
            true if issuer == Issuer::Microsoft => {
                oauth::ClientCredentials::own_microsoft(&editor.value(Field::ApplicationId, cx))
            }
            true => {
                let id = editor.value(Field::ClientId, cx);
                let secret = editor.value(Field::ClientSecret, cx);
                match &editor.stored_client {
                    // A blank secret keeps the stored one, as a blank
                    // password does.
                    StoredClient::Own(stored) if secret.is_empty() && stored.client_id == id => {
                        Ok(stored.clone())
                    }
                    _ => oauth::ClientCredentials::own(&id, &secret),
                }
            }
        };
        let client = match client {
            Ok(client) => client,
            Err(e) => {
                if let Some(editor) = self.editor_mut() {
                    editor.sign_in = SignInState::Failed(format!("{e:#}"));
                }
                cx.notify();
                return;
            }
        };

        if let Some(editor) = self.editor_mut() {
            editor.sign_in = SignInState::Waiting;
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let grant = oauth::authorize(
                        issuer,
                        &client,
                        Some(hint.as_str()).filter(|h| !h.is_empty()),
                        open_in_browser,
                    )
                    .await?;

                    // The issuer names the account; the form's address is only a
                    // hint, and signing in as somebody else is a mistake
                    // worth catching before it becomes a mislabelled inbox.
                    let email = grant
                        .email
                        .clone()
                        .or(Some(hint).filter(|h| !h.is_empty()))
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "{} did not say which address this is — type it in \
                                 and sign in again",
                                issuer.name()
                            )
                        })?;

                    // The client first: the token is no use without it, and if
                    // the keychain refuses, it refuses before anything that
                    // worked has been replaced.
                    oauth::ClientCredentials::remember(issuer, &email, own.then_some(&client))?;
                    secrets::store(issuer.token_slot(), &email, &grant.refresh_token)?;
                    // A stale token cached for this address would outlive the
                    // sign-in that just replaced it.
                    oauth::forget(&email);

                    let stored = match own {
                        true => StoredClient::Own(client),
                        false => StoredClient::BuiltIn,
                    };
                    anyhow::Ok((email, grant.name, stored))
                })
                .await;

            this.update(cx, |this, cx| {
                // Only for a form still set to sign in this way: another
                // provider may have been picked while the browser was open.
                let editor = this.editor_mut().filter(|e| e.auth.issuer() == Some(issuer));
                match result {
                    Ok((email, called, stored)) => {
                        // Called what they are called there, unless the form
                        // already has a name of their own choosing.
                        // Two accounts of one person need telling apart, and
                        // the second keeps its address for that.
                        let taken = this.settings_ui.as_ref().is_some_and(|state| {
                            state.accounts.accounts.iter().any(|a| Some(&a.name) == called.as_ref())
                        });
                        if let Some(editor) = this.editor_mut()
                            && let Some(called) = called.filter(|_| !taken)
                        {
                            let name = editor.input(Field::Name).clone();
                            if name.read(cx).text().trim().is_empty() {
                                name.update(cx, |input, cx| input.set_content(called, cx));
                            }
                        }
                        // Borrowed anew, for the form was given back above.
                        let editor =
                            this.editor_mut().filter(|e| e.auth.issuer() == Some(issuer));
                        let fields = editor.map(|editor| {
                            editor.sign_in = SignInState::Done(email.clone());
                            editor.signed_in = Some(issuer);
                            editor.probe = ProbeState::Idle;
                            editor.stored_client = stored;
                            (editor.input(Field::Email).clone(), editor.input(Field::ClientSecret).clone())
                        });
                        if let Some((address, secret)) = fields {
                            address.update(cx, |input, cx| input.set_content(email, cx));
                            // Stored now, and secrets are not left sitting
                            // in the form; blank means "the stored one".
                            secret.update(cx, |input, cx| input.set_content("", cx));
                        }
                        // Signed in is what a new account needed to be.
                        if this.editor_mut().is_some_and(|editor| editor.adds_by_browser()) {
                            this.save_account(cx);
                        }
                    }
                    Err(e) => {
                        if let Some(editor) = editor {
                            let why = crate::i18n::translated(&format!("{e:#}"));
                            editor.sign_in = SignInState::Failed(why);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// Moves an account's secrets to a new address, after it was renamed.
///
/// `signed_in` is a sign-in made while editing, which stored its token and
/// client under the new address already. Those are the ones that work, so
/// the old address's are dropped rather than moved over them.
fn migrate_secrets(from: &str, to: &str, signed_in: bool) {
    for slot in Slot::ALL {
        if signed_in && slot != Slot::Password {
            if let Err(e) = secrets::delete(slot, from) {
                log::warn!("could not remove the {} entry for {from}: {e:#}", slot.service());
            }
            continue;
        }
        match secrets::load(slot, from) {
            Ok(Some(secret)) => {
                if secrets::store(slot, to, &secret).is_ok() {
                    secrets::delete(slot, from).ok();
                }
            }
            Ok(None) => {}
            Err(e) => log::warn!("could not move the {} entry for {from}: {e:#}", slot.service()),
        }
    }
    oauth::forget(from);
}

/// Whether an edit changed where an account's mail is read from, as opposed
/// to what it is called or how it sends.
fn reads_elsewhere(before: &AccountConfig, after: &AccountConfig) -> bool {
    before.email != after.email
        || before.imap_host != after.imap_host
        || before.imap_port != after.imap_port
        || before.imap_user != after.imap_user
        || before.imap_security != after.imap_security
        || before.auth != after.auth
}

/// Whether an account given a new address still opens the same mailbox: it
/// logs in as before, or the address is only written another way.
fn same_mailbox(before: &AccountConfig, after: &AccountConfig) -> bool {
    before.email.eq_ignore_ascii_case(&after.email)
        || (before.imap_host.eq_ignore_ascii_case(&after.imap_host)
            && before.user().eq_ignore_ascii_case(after.user()))
}

/// Whether `chosen` names a different client from the one `stored` belongs
/// to. `None` on either side is the app's own.
///
/// Not knowing yet is never a difference: an answer still on its way from
/// the keychain is no reason to refuse a save.
fn client_differs(stored: &StoredClient, chosen: Option<&str>) -> bool {
    match stored {
        StoredClient::Unknown => false,
        stored => stored.id() != chosen,
    }
}

/// Whether an account set to sign in as `auth` has a sign-in to do it with:
/// one made while editing, or the one it had, given as how it signed in then.
fn has_sign_in(auth: Auth, made: Option<Issuer>, had: Option<Auth>) -> bool {
    auth.issuer().is_some() && (made == auth.issuer() || had == Some(auth))
}

/// How a new account with `provider` signs in, in this build.
fn way_in(provider: &Provider) -> Auth {
    let ready = provider.auth.issuer().is_none_or(oauth::ClientCredentials::is_available);
    provider.way_in(ready)
}

/// The app password that was typed, or what to say about it. Nothing typed is
/// fine where one is `stored`, and comes back empty.
fn checked_app_password(typed: &str, stored: bool) -> Result<String, &'static str> {
    match typed.trim() {
        "" if stored => Ok(String::new()),
        "" => Err(tr("Paste the app password Google made for PeakMail.")),
        typed => app_password(typed).ok_or(tr(
            "That is not an app password. Google\u{2019}s have 16 letters, and your Google \
             password does not work here.",
        )),
    }
}

/// Hands a URL to the platform's browser. Not through a shell: see [`crate::links`].
pub(crate) fn open_in_browser(url: &str) {
    if !crate::links::is_openable(url) {
        log::error!("not opening a sign-in address that is not a web address");
        return;
    }
    crate::links::open(url);
}

// ---------------------------------------------------------------- rendering

impl Workspace {
    pub(crate) fn render_accounts(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.settings_ui.as_ref() else {
            return div().into_any_element();
        };

        let body = match state.accounts.editor.is_some() {
            true => self.render_account_editor(theme, window, cx),
            false => self.render_account_list(theme, cx),
        };

        div()
            .id("settings-accounts")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_3()
            .p_4()
            .overflow_y_scroll()
            .child(body)
            .children(state.accounts.notice.as_ref().map(|notice| {
                div()
                    .px_2p5()
                    .py_2()
                    .rounded_md()
                    .text_size(theme.small_text_size)
                    .bg(theme.hover)
                    .text_color(if notice.is_error { theme.red } else { theme.text_muted })
                    .child(SharedString::from(notice.text.clone()))
            }))
            .into_any_element()
    }

    fn render_account_list(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.settings_ui.as_ref() else {
            return div().into_any_element();
        };

        let rows: Vec<AnyElement> = state
            .accounts
            .accounts
            .iter()
            .enumerate()
            .map(|(index, account)| {
                self.render_account_row(index, account, state.accounts.credential(index), theme, cx)
            })
            .collect();
        let empty = rows.is_empty();

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                heading(
                    theme,
                    tr("Accounts"),
                    trf(
                        "Mail is synced from every account listed here. Passwords and sign-ins \
                         are kept in {store}, not in the config file.",
                        &[("store", &tr(peakmail_net::secrets::kept_in()))],
                    ),
                )
                .child(
                    button("accounts-add", theme, ButtonKind::Primary)
                        .on_click(cx.listener(|this, _, _, cx| this.add_account(cx)))
                        .child(tr("Add account")),
                ),
            )
            .when(empty, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .items_center()
                        .py_8()
                        .rounded_lg()
                        .border_1()
                        .border_dashed()
                        .border_color(theme.border)
                        .child(div().text_color(theme.text_muted).child(tr("No accounts yet")))
                        .child(
                            div()
                                .text_size(theme.small_text_size)
                                .text_color(theme.text_faint)
                                .child(tr("Add one to start syncing mail.")),
                        ),
                )
            })
            .child(div().flex().flex_col().gap_2().children(rows))
            .children(self.render_orphaned_accounts(theme, cx))
            // Not on Windows, where PeakMail has no way to claim them.
            .children((!cfg!(windows)).then(|| self.render_default_mail_setting(theme, cx)))
            .child(
                div()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .child(SharedString::from(trf(
                        "Stored in {path}",
                        &[("path", &Config::default_path().display())],
                    ))),
            )
            .into_any_element()
    }

    /// Which app opens email links, and the button that makes it this one.
    ///
    /// Here rather than in a section of its own: it is about where mail is
    /// written from, which is what an account is, and a General section
    /// holding one switch is a section nobody would think to open.
    fn render_default_mail_setting(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        use crate::default_mail::Handler;

        let claiming = self.claiming_default_mail;
        let mac = cfg!(target_os = "macos");
        let status: SharedString = match (&self.default_mail, claiming) {
            (_, true) if mac => tr("Waiting for macOS\u{2026}").into(),
            (_, true) => tr("Waiting for the system\u{2026}").into(),
            (Handler::PeakMail, _) => tr("PeakMail opens them.").into(),
            (Handler::Other(Some(name)), _) => trf("{name} opens them now.", &[("name", &name)]).into(),
            (Handler::Other(None), _) => tr("Another app opens them now.").into(),
            (Handler::Unbundled, _) if mac => {
                tr("Only PeakMail.app can open them \u{2014} not a build run from cargo.").into()
            }
            (Handler::Unbundled, _) => {
                tr("Only an installed PeakMail can open them \u{2014} see scripts/install-linux.sh.").into()
            }
            (Handler::System, _) => tr("Choose PeakMail for email under Default Apps in your system settings.").into(),
            (Handler::Unknown, _) => "".into(),
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .mt_2()
            .child(
                heading(
                    theme,
                    tr("Email links"),
                    tr("An address clicked in a browser, a PDF or another app opens a new \
                     message in whichever app is the default."),
                )
                .when(self.default_mail.can_claim() && !claiming, |this| {
                    this.child(
                        button("default-mail", theme, ButtonKind::Secondary)
                            .on_click(cx.listener(|this, _, _, cx| this.make_default_mail_app(cx)))
                            .child(tr("Make PeakMail the default")),
                    )
                }),
            )
            .child(hint(theme, status))
            .into_any_element()
    }

    /// Mail on this machine with no account behind it any more.
    ///
    /// Shown rather than hidden: this is the only place it can be reached, and
    /// hiding mail somebody still has on disk is how you end up with a mailbox
    /// that cannot be explained.
    fn render_orphaned_accounts(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let orphans = self.orphaned_accounts();
        if orphans.is_empty() {
            return None;
        }

        let arming = self.settings_ui.as_ref().and_then(|s| s.accounts.confirming_orphan);

        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .mt_2()
                .child(heading(
                    theme,
                    tr("Downloaded, not configured"),
                    tr("Mail left on this machine by an account that is no longer set up. It is \
                     still in the sidebar and still searchable until it is removed."),
                ))
                .children(orphans.into_iter().map(|(id, email, downloaded)| {
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .py_2p5()
                        .rounded_lg()
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .line_clamp(1)
                                        .text_color(theme.text)
                                        .child(SharedString::from(email)),
                                )
                                .child(
                                    div()
                                        .text_size(theme.small_text_size)
                                        .text_color(theme.text_faint)
                                        .child(SharedString::from(match downloaded {
                                            n => trn(n as usize, "{n} message on this machine", "{n} messages on this machine"),
                                        })),
                                ),
                        )
                        .child(
                            button(("orphan-remove", id.0 as usize), theme, ButtonKind::Danger)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_orphaned_account(id, cx)
                                }))
                                .child(match (arming == Some(id), downloaded) {
                                    (false, _) => tr("Remove").to_string(),
                                    (true, 0) => tr("Remove for good?").to_string(),
                                    (true, n) => trn(n as usize, "Delete {n} message?", "Delete {n} messages?"),
                                }),
                        )
                        .into_any_element()
                }))
                .into_any_element(),
        )
    }

    fn render_account_row(
        &self,
        index: usize,
        account: &AccountConfig,
        credential: CredentialStatus,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // By its servers first: a work account's domain says nothing.
        let provider = match Provider::for_account(account) {
            preset if preset.is_preset() => preset,
            _ => Provider::for_email(&account.email),
        };

        // Armed by the first press. The label says what the second one costs,
        // counted from the folders already in memory rather than by asking the
        // store during a render.
        let arming = self
            .settings_ui
            .as_ref()
            .is_some_and(|s| s.accounts.confirming_removal == Some(index));
        let downloaded = self.downloaded_from(&account.email);

        let mut summary = vec![account.email.clone()];
        if provider.id != ProviderId::Other {
            summary.push(tr(provider.label).to_string());
        }
        summary.push(match account.auth.issuer() {
            Some(issuer) => trf("{issuer} sign-in", &[("issuer", &issuer.name())]),
            None => format!("{}:{}", account.imap_host, account.imap_port),
        });

        // Only a definite "missing" is worth a warning; while the keychain is
        // still being read, saying nothing beats saying the wrong thing.
        let warning = (credential == CredentialStatus::Missing).then_some(match account.auth.issuer() {
            Some(_) => tr("Not signed in"),
            None => tr("No password stored"),
        });

        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2p5()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .child(
                div()
                    .size(px(9.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(theme.account_color(account.color)),
            )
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
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .line_clamp(1)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(SharedString::from(account.name.clone())),
                            )
                            .children(warning.map(|text| {
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .rounded_sm()
                                    .bg(theme.hover)
                                    .text_size(theme.small_text_size)
                                    .text_color(theme.yellow)
                                    .child(text)
                            })),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .line_clamp(1)
                            .text_size(theme.small_text_size)
                            .text_color(theme.text_faint)
                            .child(SharedString::from(summary.join(" \u{00b7} "))),
                    ),
            )
            .child(
                button(("accounts-edit", index), theme, ButtonKind::Secondary)
                    .on_click(cx.listener(move |this, _, _, cx| this.edit_account(index, cx)))
                    .child(tr("Edit")),
            )
            .child(
                button(("accounts-remove", index), theme, ButtonKind::Danger)
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_account(index, cx)))
                    .child(match (arming, downloaded) {
                        (false, _) => tr("Remove").to_string(),
                        (true, 0) => tr("Remove for good?").to_string(),
                        (true, n) => trn(
                            n as usize,
                            "Remove and delete {n} message?",
                            "Remove and delete {n} messages?",
                        ),
                    }),
            )
            .into_any_element()
    }

    fn render_account_editor(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.settings_ui.as_ref().and_then(|s| s.accounts.editor.as_ref())
        else {
            return div().into_any_element();
        };

        let provider = Provider::get(editor.provider);
        // A preset answers the questions below by existing. What is left to
        // ask about is the person, not the plumbing.
        let preset = provider.is_preset();
        let busy = editor.busy;
        let adding = editor.index.is_none();
        let by_browser = editor.adds_by_browser();
        // Only when the sign-in could not say which address it was for.
        let ask_address = !by_browser || matches!(editor.sign_in, SignInState::Failed(_));
        // The signature is shaped outside the element tree's text style, so
        // without the theme's ink it is the window's default black, whatever
        // the theme. Set on every render so a theme change follows it.
        editor.signature.update(cx, |area, cx| {
            area.set_style(AreaStyle { ink: Some(theme.text), ..Default::default() }, cx)
        });
        let signature_focused = editor.signature.read(cx).focus_handle.is_focused(window);

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(heading(theme, editor.title(), tr(provider.note_for(editor.auth))))
            // Provider
            .child(
                group(theme, tr("Provider")).child(
                    div().flex().flex_wrap().gap_1p5().children(
                        peakmail_net::config::PROVIDERS.iter().map(|option| {
                            let id = option.id;
                            chip(("provider", id as usize), theme, id == editor.provider)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_account_provider(id, cx)
                                }))
                                .child(tr(option.label))
                        }),
                    ),
                ),
            )
            // Identity
            .when(ask_address, |this| {
                this.child(
                    div()
                        .flex()
                        .gap_3()
                        .child(self.render_field(Field::Email, None, theme, window, cx))
                        .when(!by_browser, |this| {
                            this.child(self.render_field(Field::Name, None, theme, window, cx))
                        }),
                )
            })
            // Colour. Sits with the name and the address because that is what
            // it is: the account's third identifying mark, and the one doing
            // the work in a unified list where the other two are not showing.
            // A new account has one picked for it, and can be given another
            // once it is there.
            .when(!adding, |this| this.child(
                group(theme, tr("Colour"))
                    .child(
                        div().flex().flex_wrap().gap_2().children(
                            (0..theme.avatars.len() as u8).map(|index| {
                                swatch(index, theme, index == editor.color).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.choose_account_color(index, cx)
                                    }),
                                )
                            }),
                        ),
                    )
                    .child(hint(theme, tr("Marks this account's mail and folders in the sidebar."))),
            ))
            // Authentication. A preset already knows how its provider signs
            // in, so the whole choice is offered only without one. Gmail's
            // second way is a link beside the first.
            .when(!preset, |this| {
                this.child(
                    group(theme, tr("Sign in with")).child(
                        div().flex().gap_1p5().children(Auth::ALL.map(|option| {
                            chip(("auth", option as usize), theme, option == editor.auth)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_account_auth(option, cx)
                                }))
                                .child(tr(option.label()))
                        })),
                    ),
                )
            })
            .child(match editor.auth.issuer() {
                None => self.render_password_auth(theme, window, cx),
                Some(issuer) => self.render_oauth(issuer, theme, window, cx),
            })
            // Servers. A preset's hosts and ports are not a decision anyone
            // is making; they are four facts about the provider, and four fields
            // that must not be edited read as four fields that could be.
            // Stated as a line of text instead, so the form is short without
            // being a black box about what it connects to.
            .when(preset && !by_browser, |this| {
                this.child(hint(
                    theme,
                    trf(
                        "Uses {servers}. Pick \u{201c}Other\u{201d} above to set them by hand.",
                        &[("servers", &provider.servers())],
                    ),
                ))
            })
            .when(!preset, |this| {
                this.child(
                    group(theme, tr("Incoming mail (IMAP)"))
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(self.render_field(Field::ImapHost, None, theme, window, cx))
                                .child(self.render_field(Field::ImapPort, Some(px(84.)), theme, window, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .items_end()
                                .child(self.render_field(Field::ImapUser, None, theme, window, cx))
                                .child(
                                    div().flex().gap_1p5().pb_1().children(Security::ALL.map(
                                        |option| {
                                            chip(
                                                ("imap-security", option as usize),
                                                theme,
                                                option == editor.imap_security,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.choose_imap_security(option, cx)
                                            }))
                                            .child(tr(option.label()))
                                        },
                                    )),
                                ),
                        ),
                )
                .child(
                    group(theme, tr("Outgoing mail (SMTP)"))
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(self.render_field(Field::SmtpHost, None, theme, window, cx))
                                .child(self.render_field(Field::SmtpPort, Some(px(84.)), theme, window, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .items_end()
                                .child(self.render_field(Field::SmtpUser, None, theme, window, cx))
                                .child(
                                    div().flex().gap_1p5().pb_1().children(Security::ALL.map(
                                        |option| {
                                            chip(
                                                ("smtp-security", option as usize),
                                                theme,
                                                option == editor.smtp_security,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.choose_smtp_security(option, cx)
                                            }))
                                            .child(tr(option.label()))
                                        },
                                    )),
                                ),
                        ),
                )
            })
            .when(!adding, |this| this.child(
                group(theme, tr("Signature"))
                    .child(
                        // The area grows to fit what is in it, so the box
                        // around it scrolls: without that, a long signature
                        // spilled out over the hint and the buttons below.
                        div()
                            .id("signature")
                            .h(px(SIGNATURE_HEIGHT))
                            .overflow_y_scroll()
                            .px_2p5()
                            .py_1p5()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(if signature_focused {
                                theme.focus_ring
                            } else {
                                theme.border
                            })
                            .child(editor.signature.clone()),
                    )
                    .child(hint(
                        theme,
                        tr("Added above the quoted text when you reply, under a \u{201c}-- \u{201d} line. Text or HTML."),
                    )),
            ))
            // Problems, then the test results, then the buttons.
            .when(!editor.problems.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .px_2p5()
                        .py_2()
                        .rounded_md()
                        .bg(theme.hover)
                        .text_size(theme.small_text_size)
                        .text_color(theme.red)
                        .children(
                            editor
                                .problems
                                .iter()
                                .map(|problem| div().child(SharedString::from(problem.clone()))),
                        ),
                )
            })
            .children(self.render_probe(theme))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pt_1()
                    .when(!by_browser, |this| this.child(
                        button("accounts-test", theme, ButtonKind::Secondary)
                            .on_click(cx.listener(|this, _, _, cx| this.test_account(cx)))
                            .child(match editor.probe {
                                ProbeState::Running => tr("Testing\u{2026}"),
                                _ => tr("Test connection"),
                            }),
                    ))
                    .child(div().flex_1())
                    .child(
                        button("accounts-cancel", theme, ButtonKind::Secondary)
                            .on_click(cx.listener(|this, _, _, cx| this.close_account_editor(cx)))
                            .child(tr("Cancel")),
                    )
                    // Signing in saves it, so this is only for a save that
                    // failed after that.
                    .when(!by_browser || editor.connected(), |this| this.child(
                        button("accounts-save", theme, ButtonKind::Primary)
                            .on_click(cx.listener(|this, _, _, cx| this.save_account(cx)))
                            .child(if busy { tr("Saving\u{2026}") } else { tr("Save") }),
                    )),
            )
            .into_any_element()
    }

    fn render_password_auth(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.settings_ui.as_ref().and_then(|s| s.accounts.editor.as_ref())
        else {
            return div().into_any_element();
        };
        let provider = Provider::get(editor.provider);
        // One that came with a sign-in through the browser has no password.
        let editing = editor.index.is_some() && editor.carried.auth == Auth::Password;

        // No group label here: the field's own tr("Password") is the label, and a
        // heading above it would just say the word twice.
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.render_field(Field::Password, Some(px(280.)), theme, window, cx))
            .child(hint(
                theme,
                match editing {
                    // The field is empty because the stored password was
                    // deliberately not read back; say so, or it reads as
                    // "there is no password".
                    true => tr("Leave blank to keep the password already stored. Anything typed \
                             here replaces it.")
                        .to_string(),
                    false if provider.app_passwords_at.is_some() => trf(
                        "The 16 letters Google shows, with or without the spaces. Stored in \
                         {place}, never in the config file.",
                        &[("place", &tr(peakmail_net::secrets::kept_in()))],
                    ),
                    false => trf(
                        "Stored in {place}, never in the config file. Most providers want an \
                         app-specific password rather than your login password.",
                        &[("place", &tr(peakmail_net::secrets::kept_in()))],
                    ),
                },
            ))
            .when_some(provider.app_passwords_at, |this, page| {
                let browser = provider.auth;
                this.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(
                            button("accounts-app-password", theme, ButtonKind::Secondary)
                                .on_click(move |_, _, _| open_in_browser(page))
                                .child(tr("Make an App Password")),
                        )
                        .child(
                            link("accounts-two-step", theme, theme.accent)
                                .on_click(|_, _, _| open_in_browser(TWO_STEP_VERIFICATION))
                                .child(tr("Turn On 2-Step Verification")),
                        )
                        .child(
                            link("accounts-by-browser", theme, theme.text_faint)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_account_auth(browser, cx)
                                }))
                                .child(match way_in(provider) == browser {
                                    true => tr("Sign in with Google instead"),
                                    false => tr("Use your own Google Cloud client"),
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_oauth(
        &self,
        issuer: Issuer,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editor) = self.settings_ui.as_ref().and_then(|s| s.accounts.editor.as_ref())
        else {
            return div().into_any_element();
        };

        // Already connected, and nothing was done in this session: say so
        // rather than showing a button that implies something is missing.
        let connected = editor.connected() && editor.signed_in != Some(issuer);
        let stored_own = editor.stored_issuer() == Some(issuer)
            && matches!(editor.stored_client, StoredClient::Own(_));
        let name = issuer.name();

        let (status, color) = match &editor.sign_in {
            SignInState::Idle if connected => (
                match stored_own {
                    true => trf(
                        "Connected through your own client. Sign in again only if {issuer} has \
                         revoked access.",
                        &[("issuer", &name)],
                    ),
                    false => trf(
                        "Connected. Sign in again only if {issuer} has revoked access.",
                        &[("issuer", &name)],
                    ),
                },
                theme.text_faint,
            ),
            SignInState::Idle => (String::new(), theme.text_faint),
            SignInState::Waiting => (
                tr("Waiting for the browser\u{2026} approve the request there, then come back.")
                    .into(),
                theme.text_muted,
            ),
            SignInState::Done(email) => (trf("Signed in as {who}.", &[("who", &email)]), theme.green),
            SignInState::Failed(error) => (error.clone(), theme.red),
        };

        let waiting = matches!(editor.sign_in, SignInState::Waiting);
        // Without a client of the app's own there is nothing to switch back
        // to, so the fields stay and the switch is not offered.
        let available = oauth::ClientCredentials::is_available(issuer);
        let own = editor.own_client;
        let takes_app_password = Provider::get(editor.provider).app_passwords_at.is_some();

        let fields_hint = match (issuer, available, stored_own) {
            (Issuer::Google, false, _) => tr("This build has no Google client of its own, so signing in needs one \
                           from your own Google Cloud project: a Desktop app client, with the \
                           Gmail API turned on."),
            (Issuer::Google, true, false) => tr("A Desktop app client from your own Google Cloud project, with the \
                              Gmail API turned on."),
            (Issuer::Google, true, true) => tr("Leave the secret blank to keep the one already stored. Changing \
                             the client means signing in again."),
            (Issuer::Microsoft, false, _) => tr("This build has no Microsoft client of its own, so signing in needs \
                             an app you register in Microsoft Entra."),
            (Issuer::Microsoft, true, _) => tr("An app you registered in Microsoft Entra. Changing it means signing \
                             in again."),
        };
        let fields: Vec<_> = Field::client(issuer)
            .iter()
            .map(|field| {
                let width = (*field == Field::ClientSecret).then_some(px(200.));
                self.render_field(*field, width, theme, window, cx)
            })
            .collect();

        group(theme, trf("{issuer} account", &[("issuer", &name)]))
            // No hint when it works: the heading above already says the
            // browser opens and that PeakMail never sees the password, and
            // saying it twice on one short form is the redundancy this pane
            // is trying to shed.
            .when(own, |this| {
                this.child(
                    div().flex().gap_3().children(fields),
                )
                .child(hint(theme, fields_hint))
                .child(
                    div().flex().child(
                        link("accounts-client-guide", theme, theme.accent)
                            .on_click(move |_, _, _| open_in_browser(match issuer {
                                Issuer::Google => GOOGLE_CLIENT_GUIDE,
                                Issuer::Microsoft => MICROSOFT_CLIENT_GUIDE,
                            }))
                            .child(tr("Show Me How to Make One")),
                    ),
                )
            })
            // Wrapped in a row: a button is a child of a flex *column* here,
            // and a column stretches its children, which would give this one
            // the full width of the pane.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        button("accounts-signin", theme, ButtonKind::Primary)
                            .on_click(cx.listener(|this, _, _, cx| this.sign_in(cx)))
                            .child(match (waiting, connected) {
                                (true, _) => {
                                    trf("Waiting for {issuer}\u{2026}", &[("issuer", &name)])
                                }
                                (false, true) => tr("Sign in again").to_string(),
                                (false, false) => tr(editor.auth.label()).to_string(),
                            }),
                    )
                    // A link rather than a button: almost nobody needs it,
                    // and it should read as a way out, not a second step.
                    .when(available, |this| {
                        this.child(
                            link("accounts-own-client", theme, theme.text_faint)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.use_own_client(!own, cx)
                                }))
                                .child(match (own, issuer) {
                                    (true, _) => tr("Use PeakMail\u{2019}s client instead"),
                                    (false, Issuer::Google) => tr("Use your own Google Cloud client"),
                                    (false, Issuer::Microsoft) => tr("Use your own Microsoft Entra app"),
                                }),
                        )
                    })
                    .when(takes_app_password, |this| {
                        this.child(
                            link("accounts-by-password", theme, theme.text_faint)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.choose_account_auth(Auth::Password, cx)
                                }))
                                .child(tr("Use an app password instead")),
                        )
                    }),
            )
            .when(!status.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(color)
                        .child(SharedString::from(status)),
                )
            })
            .into_any_element()
    }

    /// The result of the last connection test, one line per thing checked.
    fn render_probe(&self, theme: &Theme) -> Option<AnyElement> {
        let editor = self.settings_ui.as_ref()?.accounts.editor.as_ref()?;
        let ProbeState::Done(probe) = &editor.probe else { return None };

        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .rounded_md()
                .bg(theme.panel)
                .border_1()
                .border_color(if probe.passed() { theme.border } else { theme.red })
                .children(probe.steps.iter().map(|step| {
                    let (glyph, color) = match step.outcome {
                        peakmail_net::Outcome::Passed => ("\u{2713}", theme.green),
                        peakmail_net::Outcome::Failed => ("\u{2717}", theme.red),
                        peakmail_net::Outcome::Skipped => ("\u{2013}", theme.text_faint),
                    };

                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .text_size(theme.small_text_size)
                        .child(div().w(px(12.)).flex_shrink_0().text_color(color).child(glyph))
                        .child(
                            div()
                                .w(px(190.))
                                .flex_shrink_0()
                                .font_family(theme.mono_font)
                                .text_color(theme.text_muted)
                                .child(SharedString::from(step.label.clone())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(if step.passed() {
                                    theme.text_faint
                                } else {
                                    theme.text
                                })
                                .child(SharedString::from(step.detail.clone())),
                        )
                }))
                .into_any_element(),
        )
    }

    /// A labelled text field. `width` fixes its size; `None` shares the row.
    fn render_field(
        &self,
        field: Field,
        width: Option<Pixels>,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editor) = self.settings_ui.as_ref().and_then(|s| s.accounts.editor.as_ref())
        else {
            return div().into_any_element();
        };
        let input = editor.input(field).clone();
        let focused = input.read(cx).focus_handle.is_focused(window);

        div()
            .flex()
            .flex_col()
            .gap_1()
            .map(|this| match width {
                Some(width) => this.w(width).flex_shrink_0(),
                None => this.flex_1(),
            })
            .min_w_0()
            .child(
                div()
                    .text_size(theme.small_text_size)
                    .text_color(theme.text_faint)
                    .child(field.label()),
            )
            .child(
                div()
                    .flex()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(if focused { theme.focus_ring } else { theme.border })
                    .child(input),
            )
            .into_any_element()
    }
}

/// A section title with a sentence under it, and room for a button on the
/// right.
fn heading(theme: &Theme, title: &'static str, description: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(theme.small_text_size)
                        .text_color(theme.text_faint)
                        .child(description.into()),
                ),
        )
}

/// A labelled block of controls inside the editor.
fn group(theme: &Theme, label: impl Into<SharedString>) -> Div {
    div().flex().flex_col().gap_2().child(
        div()
            .text_size(theme.small_text_size)
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_muted)
            .child(label.into()),
    )
}

fn hint(theme: &Theme, text: impl Into<SharedString>) -> Div {
    div().text_size(theme.small_text_size).text_color(theme.text_faint).child(text.into())
}

/// Small text to press, for a way out rather than the next step.
fn link(id: &'static str, theme: &Theme, color: crate::ui::Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .text_size(theme.small_text_size)
        .text_color(color)
        .hover(|s| s.underline())
}

/// A one-of-many toggle.
fn chip(id: impl Into<ElementId>, theme: &Theme, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .text_size(theme.small_text_size)
        .border_1()
        .when(selected, |s| {
            s.border_color(theme.accent).bg(theme.selected).text_color(theme.text)
        })
        .when(!selected, |s| {
            s.border_color(theme.border)
                .text_color(theme.text_muted)
                .hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected))
        })
}

/// One colour in the account palette, as something to press.
///
/// The colour itself is the label, so there is nothing to read: a ring around
/// the chosen one says which, the way a colour well does everywhere else on
/// the machine. The ring is drawn outside the dot rather than around its edge
/// — a border on the dot would eat into the only part of it that carries the
/// information.
fn swatch(index: u8, theme: &Theme, selected: bool) -> Stateful<Div> {
    div()
        .id(("account-color", index as usize))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded_full()
        .cursor_pointer()
        .border_2()
        .when(selected, |s| s.border_color(theme.accent))
        .when(!selected, |s| {
            s.border_color(transparent_black()).hover(|s| s.border_color(theme.border))
        })
        .child(div().size(px(16.)).rounded_full().bg(theme.account_color(index)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_is_labelled_and_reachable_by_index() {
        for (index, field) in Field::ALL.iter().enumerate() {
            assert!(!field.label().is_empty(), "{field:?}");
            assert!(!field.placeholder().is_empty(), "{field:?}");
            assert_eq!(
                Field::ALL.iter().position(|f| f == field),
                Some(index),
                "the array order is what indexes the inputs"
            );
        }
    }

    #[test]
    fn only_the_secrets_are_masked() {
        let masked: Vec<_> = Field::ALL.iter().filter(|f| f.is_secret()).collect();
        assert_eq!(masked, [&Field::Password, &Field::ClientSecret]);
    }

    #[test]
    fn switching_google_clients_needs_a_sign_in_and_nothing_else_does() {
        let own = |id: &str| {
            StoredClient::Own(oauth::ClientCredentials {
                client_id: id.into(),
                client_secret: "s".into(),
            })
        };
        let mine = "1-a.apps.googleusercontent.com";

        // The account most people have: the app's client, left alone.
        assert!(!client_differs(&StoredClient::BuiltIn, None));
        // Editing an account on its own client without touching the fields.
        assert!(!client_differs(&own(mine), Some(mine)));

        // Either direction of a switch leaves the stored token orphaned.
        assert!(client_differs(&StoredClient::BuiltIn, Some(mine)));
        assert!(client_differs(&own(mine), None));
        assert!(client_differs(&own(mine), Some("2-b.apps.googleusercontent.com")));

        // A keychain that has not answered yet blocks nothing.
        assert!(!client_differs(&StoredClient::Unknown, Some(mine)));
    }

    #[test]
    fn only_an_edit_to_where_mail_is_read_from_connects_again() {
        let before = AccountConfig { email: "me@example.com".into(), ..Default::default() };

        let renamed = AccountConfig { name: "Work".into(), color: 4, ..before.clone() };
        assert!(!reads_elsewhere(&before, &renamed));

        let readdressed = AccountConfig { email: "you@example.com".into(), ..before.clone() };
        assert!(reads_elsewhere(&before, &readdressed));
        let rehosted = AccountConfig { imap_host: "imap.example.com".into(), ..before.clone() };
        assert!(reads_elsewhere(&before, &rehosted));
    }

    #[test]
    fn a_new_address_is_another_mailbox_unless_it_logs_in_as_before() {
        let before = AccountConfig {
            email: "me@example.com".into(),
            imap_host: "imap.example.com".into(),
            ..Default::default()
        };
        let to = |email: &str| AccountConfig { email: email.into(), ..before.clone() };
        assert!(same_mailbox(&before, &to("Me@Example.com")));
        assert!(!same_mailbox(&before, &to("you@example.com")), "the address is the login");

        // An alias of a mailbox with a login of its own.
        let login = |account: AccountConfig| AccountConfig { imap_user: Some("u123".into()), ..account };
        assert!(same_mailbox(&login(before.clone()), &login(to("alias@example.com"))));
        let elsewhere = AccountConfig { imap_host: "imap.example.net".into(), ..login(to("alias@example.com")) };
        assert!(!same_mailbox(&login(before.clone()), &elsewhere), "the same login somewhere else");
    }

    #[test]
    fn an_oauth_account_must_be_signed_in_before_it_can_be_saved() {
        let (google, microsoft) = (Auth::GoogleOauth, Auth::MicrosoftOauth);

        assert!(!has_sign_in(google, None, None), "a brand new account needs the browser trip");
        assert!(has_sign_in(google, Some(Issuer::Google), None), "signing in just now is enough");
        assert!(has_sign_in(microsoft, None, Some(microsoft)), "editing is not a re-auth");

        // Neither the other issuer's sign-in nor a password will do.
        assert!(!has_sign_in(microsoft, Some(Issuer::Google), Some(google)));
        assert!(!has_sign_in(microsoft, None, Some(Auth::Password)));
        assert!(!has_sign_in(Auth::Password, None, Some(Auth::Password)), "nothing to sign in to");
    }

    #[test]
    fn a_gmail_account_is_not_saved_with_a_password_that_cannot_work() {
        let made = Ok("abcdefghijklmnop".to_string());
        assert_eq!(checked_app_password("abcd efgh ijkl mnop", false), made);
        assert_eq!(checked_app_password("abcd efgh ijkl mnop", true), made, "a new one replaces it");

        // The usual mistake is the password of the Google account itself.
        assert!(checked_app_password("hunter2", false).is_err());
        assert!(checked_app_password("hunter2", true).is_err());

        assert!(checked_app_password("", false).is_err(), "nothing to sign in with");
        assert_eq!(checked_app_password("", true), Ok(String::new()), "keeps the stored one");
    }

    #[test]
    fn a_fresh_accounts_pane_knows_nothing_about_credentials() {
        // Rendering must not claim an account is missing a password before
        // the keychain has actually been asked.
        let state = AccountsState::default();
        assert_eq!(state.credential(0), CredentialStatus::Unknown);
    }
}
