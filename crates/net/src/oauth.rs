//! The OAuth 2.0 flow for desktop apps, as Google and Microsoft run it.
//!
//! Neither accepts an ordinary password over IMAP any more, so the only way in
//! is a bearer token. What differs between the two is held by [`Issuer`]; the
//! shape of getting a token is the same:
//!
//! 1. Open a loopback listener on a port the OS picks.
//! 2. Send the user's browser to the issuer with that port as the redirect.
//! 3. The issuer redirects back to the listener with a one-time code.
//! 4. Exchange the code for an access token and a refresh token.
//!
//! The refresh token is the durable credential and goes straight to the
//! keychain; the access token lives about an hour and is kept only in memory,
//! because writing an hour-long secret to disk buys nothing.
//!
//! PKCE is used even though Google's flow has a client secret. A desktop
//! client's secret is not actually secret — it ships inside the app — so the
//! proof key is what really binds the redirect to this process. Microsoft
//! gives a desktop client no secret at all, and refuses one that is sent.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use futures::AsyncReadExt;
use futures::io::AsyncWriteExt;
use serde::{Deserialize, Serialize};

use crate::encoding::{base64_url, base64_decode, random_bytes, sha256};
use crate::http;
use crate::secrets::{self, Slot};

/// Who a sign-in is made with.
///
/// Everything about the flow that is not the same for both lives in this
/// type's methods, so adding a third is filling them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Issuer {
    Google,
    Microsoft,
}

impl Issuer {
    pub fn name(self) -> &'static str {
        match self {
            Issuer::Google => "Google",
            Issuer::Microsoft => "Microsoft",
        }
    }

    fn auth_endpoint(self) -> &'static str {
        match self {
            Issuer::Google => "https://accounts.google.com/o/oauth2/v2/auth",
            // `common` takes personal accounts and work or school ones alike.
            Issuer::Microsoft => "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
        }
    }

    /// The host and path a code or a refresh token is traded at.
    fn token_endpoint(self) -> (&'static str, &'static str) {
        match self {
            Issuer::Google => ("oauth2.googleapis.com", "/token"),
            Issuer::Microsoft => ("login.microsoftonline.com", "/common/oauth2/v2.0/token"),
        }
    }

    /// What is asked for: IMAP, SMTP, and the address.
    ///
    /// `https://mail.google.com/` is Google's scope that grants IMAP and SMTP;
    /// the narrower gmail.* scopes only reach the REST API. Microsoft's are on
    /// `outlook.office.com`, not on Graph, for the same reason, and
    /// `offline_access` is what makes it return a refresh token. The identity
    /// scopes come along so the address and the name can be filled in rather
    /// than asked for twice.
    fn scope(self) -> &'static str {
        match self {
            Issuer::Google => "https://mail.google.com/ email profile",
            Issuer::Microsoft => {
                "https://outlook.office.com/IMAP.AccessAsUser.All \
                 https://outlook.office.com/SMTP.Send \
                 offline_access openid email profile"
            }
        }
    }

    /// The parameters of the consent URL only this issuer wants.
    fn consent_params(self) -> &'static [(&'static str, &'static str)] {
        match self {
            // Without `offline` Google returns no refresh token, and without
            // `consent` it returns one only the very first time — so a user
            // who re-added an account would get a session that dies in an
            // hour.
            Issuer::Google => &[("access_type", "offline"), ("prompt", "consent")],
            // Not `consent`: that asks again even where an administrator has
            // already approved the app for everybody, and somebody who is not
            // one cannot answer. The picker keeps the browser from quietly
            // using whichever account it is signed in to.
            Issuer::Microsoft => &[("prompt", "select_account")],
        }
    }

    /// Where the browser is sent back to.
    ///
    /// Microsoft ignores the port of a registered redirect only for the name
    /// `localhost`; Google recommends the address.
    fn redirect_uri(self, port: u16) -> String {
        match self {
            Issuer::Google => format!("http://127.0.0.1:{port}"),
            Issuer::Microsoft => format!("http://localhost:{port}"),
        }
    }

    /// Where an account's refresh token is kept.
    ///
    /// One slot each, so that an address that has been signed in both ways
    /// never has one issuer's token presented to the other.
    pub fn token_slot(self) -> Slot {
        match self {
            Issuer::Google => Slot::RefreshToken,
            Issuer::Microsoft => Slot::MicrosoftToken,
        }
    }

    fn client_slot(self) -> Slot {
        match self {
            Issuer::Google => Slot::GoogleClient,
            Issuer::Microsoft => Slot::MicrosoftClient,
        }
    }
}

/// How long to wait for the browser round trip before giving up.
///
/// Long enough to find the right account and read a consent screen,
/// short enough that an abandoned attempt does not leave a socket and a task
/// alive for the rest of the session.
const CONSENT_TIMEOUT: Duration = Duration::from_secs(300);

/// An access token is refreshed this long before it actually expires, so a
/// sync that starts just under the wire does not fail mid-flight.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// The OAuth client this build of PeakMail is, as registered in Google Cloud.
///
/// Empty in the source. Released builds get theirs from
/// `PEAKMAIL_GOOGLE_CLIENT_ID` and `PEAKMAIL_GOOGLE_CLIENT_SECRET` at compile time
/// (`scripts/package.sh` refuses to build a release without them), so the
/// official client is not something every fork inherits.
///
/// **To give your own build one:** create an OAuth client of type *Desktop
/// app* under APIs & Services in a Google Cloud project with the Gmail API
/// enabled, then either export those two variables before `cargo build` or
/// paste the values in here — that is the whole configuration, and afterwards
/// signing in is one button for the user. A user can also bring their own
/// client for one account, in the settings pane; see
/// [`ClientCredentials::stored`].
///
/// A desktop client's secret is not a secret in the usual sense. Google says
/// so outright: it ships inside every copy of the application, so it cannot be
/// kept, and the OAuth spec calls such a client "public" for that reason. What
/// actually protects the exchange is PKCE plus the loopback redirect, both of
/// which this flow uses. Someone who lifts these strings can impersonate the
/// *app* on a consent screen; they cannot touch anyone's mail.
const BUILT_IN_CLIENT_ID: &str = "";
const BUILT_IN_CLIENT_SECRET: &str = "";

/// The same for Microsoft: the *Application (client) ID* of an app registered
/// in Microsoft Entra, or `PEAKMAIL_MICROSOFT_CLIENT_ID`. There is no secret to
/// go with it. docs/accounts.md says how to register one.
const BUILT_IN_MICROSOFT_CLIENT_ID: &str = "";

/// The credentials identifying *the app* to an issuer, as opposed to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCredentials {
    pub client_id: String,
    /// Empty for Microsoft, whose desktop clients have none.
    #[serde(default)]
    pub client_secret: String,
}

/// How every Google OAuth client ID ends.
const CLIENT_ID_SUFFIX: &str = ".apps.googleusercontent.com";

impl ClientCredentials {
    /// A client someone pasted in from their own Google Cloud project.
    ///
    /// Checked here rather than left to the consent screen, because Google's
    /// answer to a wrong string is an error page that does not say which of
    /// the two was wrong. Swapping them is the usual mistake, and the ID's
    /// fixed ending is what gives it away.
    pub fn own(client_id: &str, client_secret: &str) -> Result<Self> {
        let (client_id, client_secret) = (client_id.trim(), client_secret.trim());

        if client_id.is_empty() {
            bail!("enter the client ID from your Google Cloud project");
        }
        if !client_id.ends_with(CLIENT_ID_SUFFIX) || client_id.contains(char::is_whitespace) {
            bail!("that client ID does not look right — a Google client ID ends in {CLIENT_ID_SUFFIX}");
        }
        if client_secret.is_empty() {
            bail!("enter the client secret that goes with the client ID");
        }
        if client_secret.contains(char::is_whitespace) {
            bail!("the client secret has a space in it — paste it again from the Google Cloud console");
        }

        Ok(Self { client_id: client_id.to_string(), client_secret: client_secret.to_string() })
    }

    /// An app someone registered in Microsoft Entra themselves.
    ///
    /// Checked for the same reason as [`ClientCredentials::own`]. The usual
    /// mistake is the secret's value, or the app's name; an ID is a GUID.
    pub fn own_microsoft(client_id: &str) -> Result<Self> {
        let client_id = client_id.trim();
        if client_id.is_empty() {
            bail!("enter the application (client) ID from your Microsoft Entra app registration");
        }
        if !is_guid(client_id) {
            bail!(
                "that application ID does not look right — it is 32 letters and digits in five \
                 groups, like 00000000-0000-0000-0000-000000000000"
            );
        }
        Ok(Self { client_id: client_id.to_string(), client_secret: String::new() })
    }

    /// The client an account signed in with, when it was not the built-in one.
    ///
    /// An issuer ties a refresh token to the client that obtained it: present
    /// it with any other and the refresh fails. So a client of one's own is
    /// kept next to the token, under the same address, and written at the same
    /// moment — never in `accounts.toml`, where a draft that was never saved
    /// could leave the file naming one client and the keychain holding a token
    /// from another.
    ///
    /// `None` means the account uses [`ClientCredentials::bundled`].
    pub fn stored(issuer: Issuer, account: &str) -> Result<Option<Self>> {
        let Some(json) = secrets::load(issuer.client_slot(), account)? else {
            return Ok(None);
        };
        let name = issuer.name();
        serde_json::from_str(&json).map(Some).with_context(|| {
            format!(
                "the {name} client stored for {account} could not be read — sign in with \
                 {name} again in Settings \u{203a} Accounts"
            )
        })
    }

    /// Records which client a sign-in used. `None` is the built-in one, which
    /// is recorded by storing nothing.
    pub fn remember(issuer: Issuer, account: &str, client: Option<&Self>) -> Result<()> {
        match client {
            Some(client) => {
                let json = serde_json::to_string(client).context("serializing the client")?;
                secrets::store(issuer.client_slot(), account, &json)
            }
            None => secrets::delete(issuer.client_slot(), account),
        }
    }

    /// The client this build signs in with.
    ///
    /// Three places, in order: the environment at run time, the environment at
    /// build time, then the constants above. The run-time variables let
    /// someone use their own project without rebuilding; the build-time ones
    /// let a release pipeline inject credentials without committing them.
    ///
    /// The errors are named precisely, because the person reading one is a
    /// developer holding a build that cannot sign in, not a user who typed
    /// something wrong.
    pub fn bundled(issuer: Issuer) -> Result<Self> {
        match issuer {
            Issuer::Google => {
                let client_id = resolve("PEAKMAIL_GOOGLE_CLIENT_ID", BUILT_IN_CLIENT_ID);
                let client_secret =
                    resolve("PEAKMAIL_GOOGLE_CLIENT_SECRET", BUILT_IN_CLIENT_SECRET);
                match (client_id, client_secret) {
                    (Some(client_id), Some(client_secret)) => {
                        Ok(Self { client_id, client_secret })
                    }
                    _ => bail!(
                        "this build has no Google OAuth client — set BUILT_IN_CLIENT_ID and \
                         BUILT_IN_CLIENT_SECRET in crates/net/src/oauth.rs, or set \
                         PEAKMAIL_GOOGLE_CLIENT_ID and PEAKMAIL_GOOGLE_CLIENT_SECRET"
                    ),
                }
            }
            Issuer::Microsoft => {
                match resolve("PEAKMAIL_MICROSOFT_CLIENT_ID", BUILT_IN_MICROSOFT_CLIENT_ID) {
                    Some(client_id) => Ok(Self { client_id, client_secret: String::new() }),
                    None => bail!(
                        "this build has no Microsoft client — set BUILT_IN_MICROSOFT_CLIENT_ID \
                         in crates/net/src/oauth.rs, or set PEAKMAIL_MICROSOFT_CLIENT_ID"
                    ),
                }
            }
        }
    }

    /// Whether this build can sign in with an issuer by itself.
    ///
    /// Lets the pane say so up front rather than after someone presses a
    /// button and waits for a browser that never opens.
    pub fn is_available(issuer: Issuer) -> bool {
        Self::bundled(issuer).is_ok()
    }
}

/// Whether a string is written like `00000000-0000-0000-0000-000000000000`.
fn is_guid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12])
        && groups.iter().all(|group| group.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A credential from the environment at run time, then at build time, then the
/// compiled-in fallback. Blank counts as absent everywhere.
fn resolve(variable: &str, built_in: &str) -> Option<String> {
    let non_empty = |value: &str| {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_string())
    };

    std::env::var(variable).ok().as_deref().and_then(non_empty)
        .or_else(|| match variable {
            "PEAKMAIL_GOOGLE_CLIENT_ID" => option_env!("PEAKMAIL_GOOGLE_CLIENT_ID"),
            "PEAKMAIL_GOOGLE_CLIENT_SECRET" => option_env!("PEAKMAIL_GOOGLE_CLIENT_SECRET"),
            "PEAKMAIL_MICROSOFT_CLIENT_ID" => option_env!("PEAKMAIL_MICROSOFT_CLIENT_ID"),
            _ => None,
        }
        .and_then(non_empty))
        .or_else(|| non_empty(built_in))
}

/// What a completed sign-in yields.
pub struct Grant {
    /// The credential worth keeping. Google returns it only on the first
    /// consent, which is why its flow forces the consent screen; Microsoft
    /// returns a new one on every refresh too. Empty when there was none.
    pub refresh_token: String,
    pub access_token: AccessToken,
    /// The address the issuer says this is, from the id token. Used to fill the
    /// form in, and to catch signing in as the wrong account.
    pub email: Option<String>,
    /// What the person is called there, for naming the account.
    pub name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AccessToken {
    pub token: String,
    expires_at: Instant,
}

impl AccessToken {
    fn is_fresh(&self) -> bool {
        Instant::now() + EXPIRY_MARGIN < self.expires_at
    }
}

/// The SASL initial response for `AUTHENTICATE XOAUTH2`, per Google's spec,
/// which Microsoft follows.
///
/// The `\x01` separators are part of the format, not a typo. The result is
/// base64-encoded by whatever sends it, so this returns the raw bytes.
pub fn xoauth2(user: &str, access_token: &str) -> String {
    format!("user={user}\x01auth=Bearer {access_token}\x01\x01")
}

/// Runs the whole browser flow and returns the resulting tokens.
///
/// `open_url` is a callback rather than a hardcoded `open(1)` so the caller
/// decides how the browser is launched, and so a test can drive the flow
/// without one.
pub async fn authorize(
    issuer: Issuer,
    client: &ClientCredentials,
    login_hint: Option<&str>,
    open_url: impl FnOnce(&str),
) -> Result<Grant> {
    if client.client_id.trim().is_empty() {
        bail!(
            "this build has no {} client ID — see the BUILT_IN constants in \
             crates/net/src/oauth.rs",
            issuer.name()
        );
    }

    // Bind before building the URL: the redirect has to name the port, and
    // only the OS knows which one is free.
    let listener = smol::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("opening a local port for the sign-in redirect")?;
    let port = listener
        .local_addr()
        .context("reading the local redirect port")?
        .port();
    let redirect_uri = issuer.redirect_uri(port);

    let verifier = base64_url(&random_bytes(32)?);
    let challenge = base64_url(&sha256(verifier.as_bytes()));
    let state = base64_url(&random_bytes(16)?);

    let mut params = vec![
        ("client_id", client.client_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("response_type", "code"),
        ("scope", issuer.scope()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", state.as_str()),
    ];
    params.extend_from_slice(issuer.consent_params());
    if let Some(hint) = login_hint {
        params.push(("login_hint", hint));
    }

    let url = format!("{}?{}", issuer.auth_endpoint(), http::encode_form(&params));
    open_url(&url);

    let code = wait_for_redirect(&listener, &state, issuer.name()).await?;
    let grant = exchange(
        issuer,
        client,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect_uri),
            ("code_verifier", &verifier),
        ],
    )
    .await?;

    // Without one the account would work for an hour and then stop.
    if grant.refresh_token.is_empty() {
        bail!("{} did not grant lasting access — sign in again", issuer.name());
    }
    Ok(grant)
}

/// Trades a refresh token for a fresh access token, and for a new refresh
/// token where the issuer hands one out.
pub async fn refresh(
    issuer: Issuer,
    client: &ClientCredentials,
    refresh_token: &str,
) -> Result<Grant> {
    exchange(
        issuer,
        client,
        &[("grant_type", "refresh_token"), ("refresh_token", refresh_token)],
    )
    .await
}

/// The access token for an account, refreshing only when the cached one is
/// about to expire.
///
/// A sync runs every few minutes and a token lasts an hour, so without this
/// nearly every sync would open a second connection to the issuer before it
/// opened the first one to the mail server.
pub async fn access_token(
    issuer: Issuer,
    account: &str,
    client: &ClientCredentials,
    refresh_token: &str,
) -> Result<String> {
    let key = (issuer, account.to_string());
    if let Some(cached) = cache().lock().ok().and_then(|c| c.get(&key).cloned())
        && cached.is_fresh()
    {
        return Ok(cached.token);
    }

    let grant = refresh(issuer, client, refresh_token)
        .await
        .with_context(|| format!("refreshing the {} token for {account}", issuer.name()))?;

    if !grant.refresh_token.is_empty() && grant.refresh_token != refresh_token {
        replace_refresh_token(issuer, account, refresh_token, &grant.refresh_token);
    }
    if let Ok(mut cache) = cache().lock() {
        cache.insert(key, grant.access_token.clone());
    }
    Ok(grant.access_token.token)
}

/// Keeps the refresh token that came with a refresh.
///
/// Microsoft's run out some time after they were issued, so holding on to the
/// first one would sign the account out months later for no visible reason.
/// Stored only over the one it was traded for: somebody may have signed in
/// again, or removed the account, while the request was out.
///
/// Failing to store it is not a failure to refresh. The old one still works.
fn replace_refresh_token(issuer: Issuer, account: &str, old: &str, new: &str) {
    let slot = issuer.token_slot();
    let stored = match secrets::load(slot, account) {
        Ok(Some(current)) if current == old => secrets::store(slot, account, new),
        Ok(_) => Ok(()),
        Err(e) => Err(e),
    };
    if let Err(e) = stored {
        log::warn!("could not keep the renewed sign-in for {account}: {e:#}");
    }
}

/// Drops a cached token, so the next sync re-reads whatever was just stored.
pub fn forget(account: &str) {
    if let Ok(mut cache) = cache().lock() {
        cache.retain(|(_, cached), _| cached != account);
    }
}

/// Keyed by issuer as well as address, since an address can have been signed in
/// with both.
type Cache = Mutex<HashMap<(Issuer, String), AccessToken>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The token response. Google leaves `refresh_token` out of a refresh, and
/// `id_token` is absent unless an identity scope was granted.
#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    /// What was granted, which can be less than was asked for.
    #[serde(default)]
    scope: Option<String>,
    #[serde(default = "default_expiry")]
    expires_in: u64,
}

/// Shown when a sign-in went through without the permission to read mail.
pub const MAIL_NOT_GRANTED: &str = "Google signed you in but did not give PeakMail access to your \
     mail. Sign in again, and on Google\u{2019}s page tick the box that lets it read, compose and \
     send your Gmail.";

/// Whether `granted` leaves out the mail.
///
/// Google's page has a box to tick for it, and signs in just as well with the
/// box empty: every sync after that is refused as if the password were wrong.
/// An answer that does not say what was granted is taken at its word.
fn lacks_mail(issuer: Issuer, granted: Option<&str>) -> bool {
    issuer == Issuer::Google
        && granted.is_some_and(|granted| {
            !granted.split_whitespace().any(|scope| scope == "https://mail.google.com/")
        })
}

fn default_expiry() -> u64 {
    3600
}

/// The error shape both return with a 4xx.
#[derive(Deserialize)]
struct TokenError {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

async fn exchange(
    issuer: Issuer,
    client: &ClientCredentials,
    extra: &[(&str, &str)],
) -> Result<Grant> {
    let (host, path) = issuer.token_endpoint();
    let fields = token_fields(issuer, client, extra);

    let name = issuer.name();
    let response = http::post_form(host, path, &fields)
        .await
        .with_context(|| format!("talking to {name}'s token endpoint"))?;

    if !response.is_success() {
        bail!("{}", describe_failure(issuer, response.status, &response.body));
    }

    let token: TokenResponse = serde_json::from_str(&response.body)
        .with_context(|| format!("{name}'s token response was not the JSON we expected"))?;
    if lacks_mail(issuer, token.scope.as_deref()) {
        bail!("{MAIL_NOT_GRANTED}");
    }

    Ok(Grant {
        refresh_token: token.refresh_token.unwrap_or_default(),
        access_token: AccessToken {
            token: token.access_token,
            expires_at: Instant::now() + Duration::from_secs(token.expires_in),
        },
        email: token.id_token.as_deref().and_then(email_from_id_token),
        name: token.id_token.as_deref().and_then(name_from_id_token),
    })
}

fn token_fields<'a>(
    issuer: Issuer,
    client: &'a ClientCredentials,
    extra: &[(&'a str, &'a str)],
) -> Vec<(&'a str, &'a str)> {
    let mut fields = vec![("client_id", client.client_id.as_str())];
    match issuer {
        Issuer::Google => fields.push(("client_secret", client.client_secret.as_str())),
        // A desktop client that sends a secret, even a blank one, is refused.
        Issuer::Microsoft => fields.push(("scope", issuer.scope())),
    }
    fields.extend_from_slice(extra);
    fields
}

/// Turns a token-endpoint refusal into a sentence worth showing.
///
/// `invalid_grant` on its own is the single least helpful string an issuer
/// returns, and it is also the most common — it is what a revoked or expired
/// refresh token looks like.
fn describe_failure(issuer: Issuer, status: u16, body: &str) -> String {
    let Ok(error) = serde_json::from_str::<TokenError>(body) else {
        return format!("{} returned HTTP {status}: {}", issuer.name(), body.trim());
    };

    let description = error.error_description.as_deref().map(without_trace);
    let hint = match (issuer, error.error.as_str()) {
        (_, "invalid_grant") => {
            Some("sign in again — the saved authorization has expired or been revoked")
        }
        (Issuer::Google, "invalid_client") => {
            Some("check the client ID and secret against the Google Cloud console")
        }
        (Issuer::Google, "unauthorized_client" | "access_denied") => {
            Some("the OAuth client may still be in testing, with this address not added as a test user")
        }
        // What an app registered as a website answers a desktop one.
        (Issuer::Microsoft, "invalid_client") => Some(
            "in the app's registration, add http://localhost under Mobile and desktop \
             applications and allow public client flows",
        ),
        (Issuer::Microsoft, "unauthorized_client") => Some(
            "check the application ID, and that the app's registration accepts this kind of \
             account",
        ),
        _ => None,
    };

    match (description, hint) {
        (Some(description), Some(hint)) => format!("{description} ({hint})"),
        (Some(description), None) => description.to_string(),
        (None, Some(hint)) => format!("{}: {hint}", error.error),
        (None, None) => error.error,
    }
}

/// Microsoft's explanation without the identifiers it ends in, which are for
/// its support staff.
fn without_trace(description: &str) -> &str {
    let end = description.find("Trace ID:").unwrap_or(description.len());
    description[..end].trim()
}

/// Pulls the address out of an id token without verifying its signature.
///
/// Safe here, and only here: the token arrived over a verified TLS connection
/// directly from the issuer in response to our own request, so there is no
/// third party who could have substituted it. It is used to label an account,
/// never to decide access.
///
/// Microsoft leaves `email` out for many work accounts. The name they sign in
/// with is then the address, unless it has no `@` in it.
fn email_from_id_token(id_token: &str) -> Option<String> {
    let claims = claims_of(id_token)?;
    claims.email.or(claims.preferred_username).filter(|address| address.contains('@'))
}

/// The name in an id token, read on the same terms as the address.
fn name_from_id_token(id_token: &str) -> Option<String> {
    let name = claims_of(id_token)?.name?;
    Some(name.trim().to_string()).filter(|name| !name.is_empty())
}

#[derive(Deserialize)]
struct Claims {
    email: Option<String>,
    preferred_username: Option<String>,
    name: Option<String>,
}

fn claims_of(id_token: &str) -> Option<Claims> {
    let json = base64_decode(id_token.split('.').nth(1)?)?;
    serde_json::from_slice(&json).ok()
}

/// Waits for the browser to come back with a code. `provider` names who the
/// person is signing in with, in the messages.
///
/// Loops rather than taking the first connection: a browser will happily
/// request `/favicon.ico` against the same origin, and answering that one and
/// stopping would strand the flow.
pub(crate) async fn wait_for_redirect(
    listener: &smol::net::TcpListener,
    state: &str,
    provider: &str,
) -> Result<String> {
    let deadline = smol::Timer::after(CONSENT_TIMEOUT);
    let accept_loop = async {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .context("waiting for the browser to redirect back")?;

            let Some(target) = read_request_target(&mut stream).await? else {
                continue;
            };
            let query = target.split_once('?').map(|(_, q)| q).unwrap_or_default();
            let params = http::parse_query(query);
            let find = |name: &str| {
                params.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
            };

            let outcome = if let Some(error) = find("error") {
                Err(match error.as_str() {
                    "access_denied" => anyhow!("sign-in was declined in the browser"),
                    other => match find("error_description") {
                        Some(why) => anyhow!("{provider} refused the sign-in: {}", without_trace(&why)),
                        None => anyhow!("{provider} refused the sign-in: {other}"),
                    },
                })
            } else if let Some(code) = find("code") {
                // The state check is what stops another page on this machine
                // from feeding us a code for an account we did not ask about.
                match find("state").as_deref() == Some(state) {
                    true => Ok(code),
                    false => Err(anyhow!("the sign-in response did not match this request")),
                }
            } else {
                // Not the redirect — a favicon, or a stray probe.
                respond(&mut stream, &format!("Waiting for {provider}\u{2026}")).await;
                continue;
            };

            // Answer before returning either way, so the tab says what
            // happened instead of showing a connection error.
            respond(
                &mut stream,
                match &outcome {
                    Ok(_) => "Signed in. You can close this tab and go back to PeakMail.",
                    Err(_) => "Sign-in failed. Go back to PeakMail for the details.",
                },
            )
            .await;

            return outcome;
        }
    };

    futures::pin_mut!(accept_loop);
    match futures::future::select(accept_loop, deadline).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(_) => {
            bail!("timed out waiting for the browser — the sign-in was never completed")
        }
    }
}

/// Reads the request line and returns its target, e.g. `/?code=…`.
///
/// Only the first line matters, so this reads one bufferful rather than
/// draining the request: a browser sends the whole thing in one packet, and
/// waiting for headers we ignore would just be a way to hang.
async fn read_request_target(stream: &mut smol::net::TcpStream) -> Result<Option<String>> {
    let mut buffer = [0u8; 4096];
    let read = stream.read(&mut buffer).await.context("reading the redirect request")?;
    if read == 0 {
        return Ok(None);
    }

    let text = String::from_utf8_lossy(&buffer[..read]);
    Ok(text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .map(str::to_string))
}

/// Sends a minimal HTML page. Best effort: the flow's outcome does not depend
/// on the browser receiving it.
async fn respond(stream: &mut smol::net::TcpStream, message: &str) {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>PeakMail</title>\
         <body style=\"font:16px system-ui;display:grid;place-items:center;height:90vh\">\
         <p>{message}</p>"
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.ok();
    stream.flush().await.ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sasl_string_has_googles_separators() {
        assert_eq!(
            xoauth2("me@gmail.com", "ya29.abc"),
            "user=me@gmail.com\u{1}auth=Bearer ya29.abc\u{1}\u{1}"
        );
    }

    #[test]
    fn a_sign_in_without_the_mail_is_noticed() {
        let without = Some("openid https://www.googleapis.com/auth/userinfo.email");
        assert!(lacks_mail(Issuer::Google, without));
        assert!(!lacks_mail(Issuer::Google, Some("openid https://mail.google.com/")));
        assert!(!lacks_mail(Issuer::Google, None), "not said");
        assert!(!lacks_mail(Issuer::Microsoft, without), "says it in words of its own");
    }

    #[test]
    fn the_scope_is_the_one_that_reaches_imap() {
        // The gmail.readonly / gmail.modify scopes authenticate against the
        // REST API but are rejected by imap.gmail.com, with an error that
        // does not say so.
        assert!(Issuer::Google.scope().contains("https://mail.google.com/"));
    }

    #[test]
    fn an_id_token_yields_the_address() {
        // header.payload.signature, where only the payload is read.
        let payload = crate::encoding::base64_url(br#"{"email":"me@gmail.com","sub":"1"}"#);
        let token = format!("eyJhbGciOiJSUzI1NiJ9.{payload}.signature");
        assert_eq!(email_from_id_token(&token).as_deref(), Some("me@gmail.com"));
    }

    #[test]
    fn an_id_token_yields_the_name() {
        let named = |claims: &str| {
            name_from_id_token(&format!("h.{}.s", base64_url(claims.as_bytes())))
        };
        assert_eq!(named(r#"{"name":" Ana Ruiz "}"#).as_deref(), Some("Ana Ruiz"));
        assert_eq!(named(r#"{"email":"me@gmail.com"}"#), None);
        assert_eq!(named(r#"{"name":""}"#), None);
    }

    #[test]
    fn a_malformed_id_token_is_none_rather_than_a_panic() {
        // The address is a convenience; nothing should fail because it is
        // missing or unreadable.
        assert_eq!(email_from_id_token(""), None);
        assert_eq!(email_from_id_token("a.b"), None);
        assert_eq!(email_from_id_token("a.!!!.c"), None);
        assert_eq!(email_from_id_token(&format!("a.{}.c", base64_url(b"{}"))), None);
    }

    #[test]
    fn a_token_response_parses_with_the_optional_fields_missing() {
        let json = r#"{"access_token":"ya29.a","expires_in":3599,"token_type":"Bearer"}"#;
        let token: TokenResponse = serde_json::from_str(json).unwrap();
        assert_eq!(token.access_token, "ya29.a");
        assert_eq!(token.refresh_token, None, "a refresh returns no new refresh token");
        assert_eq!(token.expires_in, 3599);
    }

    #[test]
    fn a_freshly_issued_token_is_fresh_and_an_old_one_is_not() {
        let fresh = AccessToken {
            token: "a".into(),
            expires_at: Instant::now() + Duration::from_secs(3600),
        };
        assert!(fresh.is_fresh());

        // Inside the margin: technically still valid, but not for long enough
        // to start a sync with.
        let expiring = AccessToken {
            token: "a".into(),
            expires_at: Instant::now() + Duration::from_secs(30),
        };
        assert!(!expiring.is_fresh(), "a token about to expire must be refreshed");
    }

    #[test]
    fn a_refusal_is_explained_rather_than_echoed() {
        let message = describe_failure(Issuer::Google, 400, r#"{"error":"invalid_grant"}"#);
        assert!(message.contains("sign in again"), "{message}");

        let message = describe_failure(Issuer::Google, 
            401,
            r#"{"error":"invalid_client","error_description":"The OAuth client was not found."}"#,
        );
        assert!(message.contains("The OAuth client was not found."), "{message}");
        assert!(message.contains("Google Cloud console"), "{message}");

        // Anything unparseable still surfaces the server's own words.
        let message = describe_failure(Issuer::Google, 502, "<html>bad gateway</html>");
        assert!(message.contains("502"), "{message}");
        assert!(message.contains("bad gateway"), "{message}");
    }

    #[test]
    fn a_configured_client_has_the_shape_google_issues() {
        // Pasting the wrong string from the console — a project number, or a
        // *web* client instead of a desktop one — fails at the consent screen
        // with an error that does not say which of them is wrong. Cheaper to
        // notice here.
        let Ok(client) = ClientCredentials::bundled(Issuer::Google) else {
            return; // No client compiled in; that case is covered below.
        };

        assert!(
            client.client_id.ends_with(".apps.googleusercontent.com"),
            "a Google OAuth client ID ends in .apps.googleusercontent.com"
        );
        assert!(
            !client.client_secret.contains(char::is_whitespace),
            "the client secret has whitespace in it — probably a copy-paste artefact"
        );
    }

    #[test]
    fn a_build_with_no_client_says_where_to_put_one() {
        // Only meaningful when nothing is configured — which is the state of
        // a fresh checkout, and the state this message is written for.
        if ClientCredentials::bundled(Issuer::Google).is_ok() {
            return;
        }
        let error = ClientCredentials::bundled(Issuer::Google).unwrap_err().to_string();
        assert!(error.contains("oauth.rs"), "{error}");
        assert!(error.contains("PEAKMAIL_GOOGLE_CLIENT_ID"), "{error}");
        assert!(!ClientCredentials::is_available(Issuer::Google));
    }

    #[test]
    fn a_blank_credential_counts_as_absent() {
        // An empty constant is the default state of the source file, and an
        // empty environment variable is what an unset shell variable expands
        // to in a launcher script. Neither is a client.
        assert_eq!(resolve("PEAKMAIL_TEST_UNSET_VARIABLE", "   "), None);
        assert_eq!(resolve("PEAKMAIL_TEST_UNSET_VARIABLE", " baked "), Some("baked".into()));
    }

    #[test]
    fn a_client_of_ones_own_is_checked_before_it_reaches_google() {
        let id = "1234-abc.apps.googleusercontent.com";

        // Whitespace from a copy-paste is forgiven at the ends.
        let client = ClientCredentials::own(&format!(" {id}\n"), " GOCSPX-secret ").unwrap();
        assert_eq!(client.client_id, id);
        assert_eq!(client.client_secret, "GOCSPX-secret");

        // The usual mistake: the two pasted into each other's fields.
        let error = ClientCredentials::own("GOCSPX-secret", id).unwrap_err().to_string();
        assert!(error.contains(CLIENT_ID_SUFFIX), "{error}");

        assert!(ClientCredentials::own("", "s").is_err(), "no ID");
        assert!(ClientCredentials::own(id, "  ").is_err(), "no secret");
        assert!(ClientCredentials::own(id, "GOCSPX secret").is_err(), "a broken paste");
    }

    #[test]
    fn a_stored_client_reads_back_as_it_was_written() {
        // What `remember` writes is what `stored` parses, as a string, so
        // the keychain only ever sees text.
        let client = ClientCredentials {
            client_id: "1234-abc.apps.googleusercontent.com".into(),
            client_secret: "GOCSPX-\u{e9}".into(),
        };
        let json = serde_json::to_string(&client).unwrap();
        assert_eq!(serde_json::from_str::<ClientCredentials>(&json).unwrap(), client);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_client_is_remembered_per_address_and_forgotten_with_it() {
        let account = format!("peakmail-oauth-test-{}@example.invalid", std::process::id());
        let client = ClientCredentials::own("1234-abc.apps.googleusercontent.com", "s").unwrap();

        assert_eq!(ClientCredentials::stored(Issuer::Google, &account).unwrap(), None, "starts on the built-in");

        ClientCredentials::remember(Issuer::Google, &account, Some(&client)).unwrap();
        assert_eq!(ClientCredentials::stored(Issuer::Google, &account).unwrap(), Some(client));

        // Signing in again with the built-in client takes it away.
        ClientCredentials::remember(Issuer::Google, &account, None).unwrap();
        assert_eq!(ClientCredentials::stored(Issuer::Google, &account).unwrap(), None);
    }

    #[test]
    fn authorizing_without_a_client_id_fails_before_opening_a_browser() {
        let mut opened = false;
        let client = ClientCredentials { client_id: "  ".into(), client_secret: "s".into() };
        // Matched rather than unwrapped: `Grant` deliberately has no `Debug`,
        // so that a refresh token cannot reach a log line by accident.
        let Err(error) = smol::block_on(authorize(Issuer::Google, &client, None, |_| opened = true)) else {
            panic!("a blank client ID must not produce a grant");
        };

        assert!(error.to_string().contains("client ID"), "{error}");
        assert!(!opened, "no browser should open when the request cannot succeed");
    }

    #[test]
    fn microsofts_scopes_reach_imap_and_smtp_and_last() {
        let scopes: Vec<&str> = Issuer::Microsoft.scope().split(' ').collect();
        assert!(scopes.contains(&"https://outlook.office.com/IMAP.AccessAsUser.All"), "{scopes:?}");
        assert!(scopes.contains(&"https://outlook.office.com/SMTP.Send"), "{scopes:?}");
        assert!(scopes.contains(&"offline_access"), "no refresh token without it: {scopes:?}");
        // The string is written over several lines; a stray space would be an
        // empty scope.
        assert!(scopes.iter().all(|scope| !scope.is_empty()), "{scopes:?}");
    }

    #[test]
    fn microsoft_is_never_sent_a_client_secret() {
        let client = ClientCredentials { client_id: "id".into(), client_secret: "s".into() };
        let has_secret = |issuer| {
            token_fields(issuer, &client, &[]).iter().any(|(name, _)| *name == "client_secret")
        };
        assert!(has_secret(Issuer::Google));
        assert!(!has_secret(Issuer::Microsoft), "a public client that sends one is refused");
    }

    #[test]
    fn microsofts_redirect_is_the_name_whose_port_it_ignores() {
        assert_eq!(Issuer::Microsoft.redirect_uri(50123), "http://localhost:50123");
    }

    #[test]
    fn a_work_accounts_address_comes_from_its_sign_in_name() {
        let token = |claims: &str| format!("a.{}.c", base64_url(claims.as_bytes()));

        let work = token(r#"{"preferred_username":"me@contoso.com"}"#);
        assert_eq!(email_from_id_token(&work).as_deref(), Some("me@contoso.com"));

        let both = token(r#"{"email":"me@outlook.com","preferred_username":"other@x.com"}"#);
        assert_eq!(email_from_id_token(&both).as_deref(), Some("me@outlook.com"));

        // It can be a phone number, which is no address.
        assert_eq!(email_from_id_token(&token(r#"{"preferred_username":"+84900"}"#)), None);
    }

    #[test]
    fn an_application_id_is_checked_before_it_reaches_microsoft() {
        let id = "1b730954-1685-4b74-9bfd-dac224a7b894";
        let client = ClientCredentials::own_microsoft(&format!(" {id}\n")).unwrap();
        assert_eq!(client.client_id, id);
        assert!(client.client_secret.is_empty());

        assert!(ClientCredentials::own_microsoft("").is_err());
        assert!(ClientCredentials::own_microsoft("PeakMail").is_err());
        // A secret's value, pasted in place of the ID.
        assert!(ClientCredentials::own_microsoft("abc8Q~x-1-2-3-zzzzzzzzzzzz").is_err());
    }

    #[test]
    fn microsofts_refusal_loses_the_support_identifiers() {
        let body = r#"{"error":"invalid_grant","error_description":"AADSTS70000: The grant is expired. Trace ID: abc Correlation ID: def Timestamp: 2026"}"#;
        let message = describe_failure(Issuer::Microsoft, 400, body);
        assert!(message.contains("The grant is expired."), "{message}");
        assert!(message.contains("sign in again"), "{message}");
        assert!(!message.contains("Trace ID"), "{message}");
    }

    #[test]
    fn a_browser_round_trip_with_microsoft_carries_what_it_needs() {
        // Stops at the consent page: the callback answers with a refusal, the
        // way the browser does when somebody presses Cancel.
        let client = ClientCredentials { client_id: "id".into(), client_secret: String::new() };
        let mut opened = String::new();
        let result = smol::block_on(authorize(
            Issuer::Microsoft,
            &client,
            Some("me@outlook.com"),
            |url| {
                opened = url.to_string();
                let (_, query) = url.split_once('?').unwrap();
                let redirect = http::parse_query(query)
                    .into_iter()
                    .find(|(name, _)| name == "redirect_uri")
                    .unwrap()
                    .1;
                let port: u16 = redirect.rsplit(':').next().unwrap().parse().unwrap();
                std::thread::spawn(move || {
                    use std::io::{Read as _, Write as _};
                    let mut browser = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
                    browser
                        .write_all(b"GET /?error=access_denied HTTP/1.1\r\nHost: localhost\r\n\r\n")
                        .unwrap();
                    browser.read_to_end(&mut Vec::new()).ok();
                });
            },
        ));

        let Err(error) = result else { panic!("a refusal must not produce a grant") };
        assert!(error.to_string().contains("declined"), "{error}");
        assert!(opened.starts_with("https://login.microsoftonline.com/common/"), "{opened}");
        assert!(opened.contains("code_challenge_method=S256"), "{opened}");
        assert!(opened.contains("prompt=select_account"), "{opened}");
        assert!(!opened.contains("access_type"), "that one is Google's: {opened}");
    }
}
