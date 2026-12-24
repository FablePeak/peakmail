//! Where written-down secrets go.
//!
//! `accounts.toml` is a plaintext file people keep in dotfile repos, so
//! nothing the app writes ever puts a password in it. Secrets go to the system
//! keychain and the config keeps only a note that one is there.
//!
//! On macOS this shells out to `security`, the same tool the documented
//! `password_command` uses — one mechanism to understand rather than two. On
//! Linux it uses the desktop's keyring through the Secret Service (GNOME
//! Keyring, KWallet, or inside a Flatpak the portal's own), with the same
//! service and account names, so `secret-tool` can read what PeakMail wrote.
//! Where there is no keyring at all — a machine with no desktop session — it
//! falls back to a file only the owner can read, which is weaker and says so.
//!
//! On Windows it is that same file, with each secret in it encrypted by DPAPI
//! to the Windows account. Not the Credential Manager, which refuses anything
//! over 2,560 bytes, and a ChatGPT sign-in can be longer than that.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::encoding::{base64, base64_decode};

/// Marks a value this app wrote, and therefore base64-encoded.
///
/// `security -w` prints a secret verbatim only while it is printable ASCII;
/// give it anything else and it prints a hex dump instead, with nothing to
/// say that it did. A password with an accent in it would come back as
/// `68756e...` and fail to authenticate for no visible reason.
///
/// Encoding on the way in sidesteps that: what is stored is always printable
/// ASCII, so what comes back is always what went in. The prefix is what tells
/// a value we wrote from one a user added by hand with the documented
/// `security add-generic-password`, which is stored raw.
const ENCODED_PREFIX: &str = "peakmail-b64:";

/// What [`ENCODED_PREFIX`] was before the app was renamed to PeakMail.
///
/// Only [`decode`] looks at it. A secret stored under the old prefix is still
/// marked as encoded, and reading it without stripping the marker would hand
/// the literal string `peakmail-b64:...` to the server as a password — an
/// authentication failure with nothing on screen to explain it.
const LEGACY_ENCODED_PREFIX: &str = "mailbox-b64:";

/// Marks a value encrypted to the Windows account, base64 of what DPAPI made.
#[cfg(windows)]
const PROTECTED_PREFIX: &str = "peakmail-dpapi:";

/// Which secret. An account can have several at once, so they need separate
/// keys rather than one entry per address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// The IMAP/SMTP password.
    Password,
    /// Google's OAuth refresh token: long-lived, and the one most worth protecting.
    RefreshToken,
    /// The Google Cloud client an account signed in with, when it brought
    /// its own rather than using the app's. Belongs with
    /// [`Slot::RefreshToken`]: Google honours a token only from the client
    /// that obtained it.
    GoogleClient,
    /// Microsoft's OAuth refresh token, apart from Google's so that neither is
    /// ever shown the other's.
    MicrosoftToken,
    /// The app registration an account signed in to Microsoft with, when it
    /// brought its own. To [`Slot::MicrosoftToken`] what
    /// [`Slot::GoogleClient`] is to [`Slot::RefreshToken`].
    MicrosoftClient,
    /// The ChatGPT sign-in the writing tools use. Not a mail account's, so
    /// it is kept out of [`Slot::ALL`] and stored under a fixed name.
    ChatGpt,
    /// The Anthropic API key Claude is asked with. Like [`Slot::ChatGpt`],
    /// one per install rather than one per mail account.
    Claude,
    /// The token a client book source sends with each pull, stored under the
    /// source's own name rather than a mail account's.
    ClientSource,
}

impl Slot {
    /// The keychain service name. Everything the app writes goes here.
    ///
    /// Renaming one orphans every secret already stored under the old name,
    /// leaving accounts that silently stop authenticating. The rename to PeakMail
    /// is survivable only because [`Slot::legacy_service`] is still read.
    pub fn service(self) -> &'static str {
        match self {
            Slot::Password => "peakmail",
            Slot::RefreshToken => "peakmail-refresh-token",
            Slot::GoogleClient => "peakmail-google-client",
            Slot::MicrosoftToken => "peakmail-microsoft-token",
            Slot::MicrosoftClient => "peakmail-microsoft-client",
            Slot::ChatGpt => "peakmail-chatgpt",
            Slot::Claude => "peakmail-claude",
            Slot::ClientSource => "peakmail-client-source",
        }
    }

    /// What [`Slot::service`] returned while the app was called Mailbox.
    ///
    /// Read from, never written to, and only when the current name holds
    /// nothing: it exists so renaming the app does not sign out every account
    /// that was already set up.
    /// `None` for a slot that arrived after the rename.
    pub fn legacy_service(self) -> Option<&'static str> {
        match self {
            Slot::Password => Some("mailbox"),
            Slot::RefreshToken => Some("mailbox-refresh-token"),
            Slot::GoogleClient
            | Slot::MicrosoftToken
            | Slot::MicrosoftClient
            | Slot::ChatGpt
            | Slot::Claude
            | Slot::ClientSource => None,
        }
    }

    /// The slots a mail account can have, which removing or renaming one
    /// walks through.
    pub const ALL: [Slot; 5] = [
        Slot::Password,
        Slot::RefreshToken,
        Slot::GoogleClient,
        Slot::MicrosoftToken,
        Slot::MicrosoftClient,
    ];
}

/// Where secrets go on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    /// The macOS keychain, through `security`.
    Keychain,
    /// The desktop's keyring, through the Secret Service.
    #[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
    Keyring,
    /// A file only the owner can read.
    File,
}

fn backend() -> Backend {
    if cfg!(target_os = "macos") {
        return Backend::Keychain;
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if keyring::available() {
        return Backend::Keyring;
    }
    Backend::File
}

/// Where secrets go, to finish a sentence that starts "kept in".
///
/// A plain file is a worse place than a keychain, and somebody typing a
/// password should be told which of the two is getting it. Asked rather than
/// fixed, because on Linux it depends on whether a keyring is running.
pub fn kept_in() -> &'static str {
    match backend() {
        Backend::Keychain => "your keychain",
        Backend::Keyring => "your keyring",
        Backend::File if cfg!(windows) => "a file encrypted to your Windows account",
        Backend::File => "a file only you can read",
    }
}

/// The shell command that reads this secret back, for display and for the
/// `password_command` a hand-edited config would use.
pub fn read_command(slot: Slot, account: &str) -> String {
    match backend() {
        Backend::Keychain => format!(
            "security find-generic-password -s {} -a {} -w",
            slot.service(),
            account
        ),
        Backend::Keyring => format!("secret-tool lookup service {} account {}", slot.service(), account),
        Backend::File => format!("(from {})", fallback_path().display()),
    }
}

pub fn store(slot: Slot, account: &str, secret: &str) -> Result<()> {
    match backend() {
        Backend::Keychain => keychain_store(slot, account, secret),
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        Backend::Keyring => {
            keyring::store(slot, account, secret)?;
            // Saved somewhere better, so not left behind somewhere worse.
            if let Err(e) = file_store(slot, account, None) {
                log::warn!("could not remove the old copy from {}: {e:#}", fallback_path().display());
            }
            Ok(())
        }
        _ => file_store(slot, account, Some(secret)),
    }
}

/// Reads a secret, distinguishing "not stored" from "could not look it up".
///
/// A missing entry is `Ok(None)`: the first time an account is set up there is
/// nothing there yet, and that is not a failure.
pub fn load(slot: Slot, account: &str) -> Result<Option<String>> {
    match backend() {
        Backend::Keychain => return keychain_load(slot, account),
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        Backend::Keyring => {
            if let Some(secret) = keyring::load(slot, account)? {
                return Ok(Some(secret));
            }
            // Stored in the file before there was a keyring to put it in. It
            // moves when it is next saved, as a renamed one does on the Mac.
        }
        _ => {}
    }
    {
        let all = file_load()?;
        all.get(slot.service())
            .and_then(|m| m.get(account))
            // Stored before the app was renamed to PeakMail.
            .or_else(|| slot.legacy_service().and_then(|l| all.get(l)).and_then(|m| m.get(account)))
            .map(|stored| unseal(stored))
            .transpose()
    }
}

pub fn delete(slot: Slot, account: &str) -> Result<()> {
    match backend() {
        Backend::Keychain => keychain_delete(slot, account),
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        Backend::Keyring => {
            keyring::delete(slot, account)?;
            file_store(slot, account, None)
        }
        _ => file_store(slot, account, None),
    }
}

/// Forgets every secret belonging to one address, for account removal.
///
/// Best effort by design: a keychain the user has locked should not stop them
/// from deleting the account, it should just leave an unused entry behind.
pub fn forget_all(account: &str) {
    for slot in Slot::ALL {
        if let Err(e) = delete(slot, account) {
            log::warn!("could not remove the {} entry for {account}: {e:#}", slot.service());
        }
    }
}

fn keychain_store(slot: Slot, account: &str, secret: &str) -> Result<()> {
    // The secret travels in the environment rather than in the argument list.
    // `ps` shows another user's arguments; it does not show their environment
    // without root. `-U` updates an existing entry instead of failing.
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(
            r#"security add-generic-password -U \
                 -s "$PEAKMAIL_SERVICE" -a "$PEAKMAIL_ACCOUNT" \
                 -w "$PEAKMAIL_SECRET" 2>&1"#,
        )
        .env("PEAKMAIL_SERVICE", slot.service())
        .env("PEAKMAIL_ACCOUNT", account)
        .env("PEAKMAIL_SECRET", encode(secret))
        .output()
        .context("running security(1)")?;

    if !output.status.success() {
        bail!(
            "could not save to the keychain: {}",
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }
    Ok(())
}

fn keychain_load(slot: Slot, account: &str) -> Result<Option<String>> {
    if let Some(secret) = keychain_find(slot.service(), account)? {
        return Ok(Some(secret));
    }
    // Stored before the app was renamed to PeakMail. Left where it is rather than
    // copied forward: a read is not the place to start writing to the
    // keychain, and re-saving the account moves it under the new name anyway.
    match slot.legacy_service() {
        Some(legacy) => keychain_find(legacy, account),
        None => Ok(None),
    }
}

fn keychain_find(service: &str, account: &str) -> Result<Option<String>> {
    let output = std::process::Command::new("security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .output()
        .context("running security(1)")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // The only failure that is not an error: nothing has been stored yet.
        if stderr.contains("could not be found") {
            return Ok(None);
        }
        bail!("could not read from the keychain: {}", stderr.trim());
    }

    let secret = String::from_utf8(output.stdout)
        .context("the keychain returned a non-UTF-8 secret")?;
    // `security` terminates its output with a newline; sending it as part of
    // a password produces a baffling authentication failure.
    decode(secret.trim_end_matches(['\n', '\r'])).map(Some)
}

fn keychain_delete(slot: Slot, account: &str) -> Result<()> {
    // Both names, or removing an account would leave the secret it was set up
    // with sitting in the keychain under the app's old name.
    keychain_forget(slot.service(), account)?;
    match slot.legacy_service() {
        Some(legacy) => keychain_forget(legacy, account),
        None => Ok(()),
    }
}

fn keychain_forget(service: &str, account: &str) -> Result<()> {
    let output = std::process::Command::new("security")
        .args(["delete-generic-password", "-s", service, "-a", account])
        .output()
        .context("running security(1)")?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && !stderr.contains("could not be found") {
        bail!("could not remove from the keychain: {}", stderr.trim());
    }
    Ok(())
}

/// The desktop's keyring, through the Secret Service.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod keyring {
    use std::{collections::HashMap, sync::OnceLock};

    use anyhow::{Context, Result};

    use super::{Slot, decode};

    /// Whether there is a keyring to talk to, decided once: one does not appear
    /// partway through a session. Asking never prompts anybody.
    pub fn available() -> bool {
        static AVAILABLE: OnceLock<bool> = OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            let found = match sandboxed() {
                true => open().map(|_| ()),
                false => service().map(|_| ()),
            };
            if let Err(e) = &found {
                log::info!("no keyring ({e:#}); secrets go to a file instead");
            }
            found.is_ok()
        })
    }

    /// In a sandbox the keyring is the portal's, which has no collections to
    /// ask after.
    fn sandboxed() -> bool {
        std::path::Path::new("/.flatpak-info").exists() || std::env::var_os("SNAP").is_some()
    }

    fn service() -> Result<oo7::dbus::Service<'static>> {
        smol::block_on(oo7::dbus::Service::new()).context("connecting to the keyring")
    }

    static OPEN: OnceLock<oo7::Keyring> = OnceLock::new();

    /// The keyring, for writing to. Somebody who has never had one is asked by
    /// the desktop to make it here; saying no is an error, and not a reason to
    /// put the secret in a file.
    fn open() -> Result<&'static oo7::Keyring> {
        if let Some(keyring) = OPEN.get() {
            return Ok(keyring);
        }
        let keyring = smol::block_on(oo7::Keyring::new()).context("could not open the keyring")?;
        Ok(OPEN.get_or_init(|| keyring))
    }

    /// The keyring, for reading from: `None` when nobody has made one yet.
    ///
    /// `oo7::Keyring::new` makes it, with a prompt, so it is only called once
    /// there is one. PeakMail looks for sign-ins at launch, and looking is no
    /// reason to ask anybody to choose a password.
    fn existing() -> Result<Option<&'static oo7::Keyring>> {
        if OPEN.get().is_none() && !sandboxed() {
            let service = service()?;
            let found = smol::block_on(service.with_alias("default")).context("looking for the keyring")?;
            if found.is_none() {
                return Ok(None);
            }
        }
        open().map(Some)
    }

    /// The names `secret-tool` looks things up by, so what PeakMail writes can
    /// be read back the documented way, as on the Mac.
    fn attributes(slot: Slot, account: &str) -> HashMap<&'static str, String> {
        HashMap::from([("service", slot.service().to_string()), ("account", account.to_string())])
    }

    /// What the keyring's own window lists it as.
    fn label(slot: Slot, account: &str) -> String {
        match slot {
            Slot::Password => format!("PeakMail: password for {account}"),
            Slot::RefreshToken => format!("PeakMail: sign-in for {account}"),
            Slot::MicrosoftToken => format!("PeakMail: Microsoft sign-in for {account}"),
            Slot::MicrosoftClient => format!("PeakMail: Microsoft app for {account}"),
            Slot::GoogleClient => format!("PeakMail: Google Cloud client for {account}"),
            Slot::ChatGpt => "PeakMail: ChatGPT sign-in".to_string(),
            Slot::Claude => "PeakMail: Anthropic API key".to_string(),
            Slot::ClientSource => format!("PeakMail: token for {account}"),
        }
    }

    pub fn store(slot: Slot, account: &str, secret: &str) -> Result<()> {
        let keyring = open()?;
        smol::block_on(async {
            // A locked keyring asks to be unlocked here, in the desktop's own
            // prompt, rather than refusing.
            keyring.unlock().await?;
            // Stored as it is: the keyring takes any bytes, so the encoding
            // the keychain needs would only be something `secret-tool` hands
            // back that is not the password.
            keyring
                .create_item(&label(slot, account), &attributes(slot, account), secret, true)
                .await
        })
        .context("could not save to the keyring")
    }

    pub fn load(slot: Slot, account: &str) -> Result<Option<String>> {
        let Some(keyring) = existing()? else { return Ok(None) };
        let secret = smol::block_on(async {
            let items = keyring.search_items(&attributes(slot, account)).await?;
            let Some(item) = items.first() else { return Ok(None) };
            if item.is_locked().await? {
                item.unlock().await?;
            }
            item.secret().await.map(Some)
        })
        .context("could not read from the keyring")?;

        secret
            .map(|secret| {
                let text = String::from_utf8(secret.to_vec()).context("the keyring returned a secret that is not text")?;
                // A value someone put there by hand is returned as it is.
                decode(&text)
            })
            .transpose()
    }

    pub fn delete(slot: Slot, account: &str) -> Result<()> {
        let Some(keyring) = existing()? else { return Ok(()) };
        smol::block_on(async {
            keyring.unlock().await?;
            keyring.delete(&attributes(slot, account)).await
        })
        .context("could not remove from the keyring")
    }
}

/// What goes in the file for a secret.
#[cfg(not(windows))]
fn seal(secret: &str) -> Result<String> {
    Ok(encode(secret))
}

#[cfg(windows)]
fn seal(secret: &str) -> Result<String> {
    let sealed = dpapi::protect(secret.as_bytes()).context("could not encrypt the secret")?;
    Ok(format!("{PROTECTED_PREFIX}{}", base64(&sealed)))
}

/// Undoes [`seal`]. A value that was not sealed, because somebody wrote it in
/// by hand, is read the way [`decode`] reads it.
fn unseal(stored: &str) -> Result<String> {
    #[cfg(windows)]
    if let Some(sealed) = stored.strip_prefix(PROTECTED_PREFIX) {
        let sealed = base64_decode(sealed)
            .context("the stored secret is marked as encrypted but is not valid base64")?;
        let bytes = dpapi::unprotect(&sealed).context(
            "could not decrypt the stored secret; it can only be read by the Windows account that saved it",
        )?;
        return String::from_utf8(bytes).context("the stored secret did not decrypt to text");
    }
    decode(stored)
}

/// Encryption with a key Windows keeps for the signed-in user.
#[cfg(windows)]
mod dpapi {
    use anyhow::{Context, Result};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };

    pub fn protect(plain: &[u8]) -> Result<Vec<u8>> {
        run(plain, |input, output| {
            // SAFETY: both blobs are valid for the call; the rest is optional.
            unsafe {
                CryptProtectData(
                    input,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    output,
                )
            }
        })
    }

    pub fn unprotect(sealed: &[u8]) -> Result<Vec<u8>> {
        run(sealed, |input, output| {
            // SAFETY: as in `protect`.
            unsafe {
                CryptUnprotectData(
                    input,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    output,
                )
            }
        })
    }

    fn run(
        bytes: &[u8],
        call: impl FnOnce(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> i32,
    ) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(bytes.len()).context("the secret is too long")?,
            pbData: bytes.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        if call(&input, &mut output) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: on success Windows hands back `cbData` bytes that are ours
        // to copy and then free.
        unsafe {
            let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            Ok(result)
        }
    }
}

fn encode(secret: &str) -> String {
    format!("{ENCODED_PREFIX}{}", base64(secret.as_bytes()))
}

/// Undoes [`encode`], passing through anything it did not write.
fn decode(stored: &str) -> Result<String> {
    let Some(encoded) = stored
        .strip_prefix(ENCODED_PREFIX)
        .or_else(|| stored.strip_prefix(LEGACY_ENCODED_PREFIX))
    else {
        return Ok(stored.to_string());
    };

    let bytes = base64_decode(encoded)
        .context("the keychain entry is marked as encoded but is not valid base64")?;
    String::from_utf8(bytes).context("the keychain entry did not decode to text")
}

fn fallback_path() -> PathBuf {
    peakmail_core::paths::data_dir().join("secrets.toml")
}

type SecretFile = BTreeMap<String, BTreeMap<String, String>>;

fn file_load() -> Result<SecretFile> {
    let path = fallback_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SecretFile::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// `None` deletes. One function for both so the read-modify-write of the whole
/// file exists in one place rather than two.
fn file_store(slot: Slot, account: &str, secret: Option<&str>) -> Result<()> {
    // One writer at a time: the whole file is read, changed and replaced, so
    // a token refreshed while an account is being saved would lose one of
    // the two.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writing = WRITING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    let mut all = file_load()?;
    match secret {
        Some(secret) => {
            // Encoded here too, so both back ends store the same bytes and
            // `decode` is the only thing that has to know the difference.
            all.entry(slot.service().to_string())
                .or_default()
                .insert(account.to_string(), seal(secret)?);
        }
        None => {
            let Some(entries) = all.get_mut(slot.service()) else { return Ok(()) };
            // Nothing to take out is nothing to write: no rewriting the file,
            // and no making one where there was none.
            if entries.remove(account).is_none() {
                return Ok(());
            }
            if entries.is_empty() {
                all.remove(slot.service());
            }
        }
    }

    let path = fallback_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }

    let note = if cfg!(windows) {
        "# Secrets, encrypted to your Windows account. Do not commit it."
    } else {
        "# Secrets, because this platform has no keychain PeakMail knows how to\n\
         # use. Readable only by you. Do not commit it."
    };
    let text = format!(
        "{note}\n{}",
        toml::to_string_pretty(&all).context("serializing secrets")?
    );

    // Created with the right mode from the start; writing then chmod-ing
    // leaves a window in which the file is world-readable.
    let temporary = path.with_extension("toml.tmp");
    write_private(&temporary, &text)?;
    std::fs::rename(&temporary, &path)
        .with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.write_all(text.as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, text: &str) -> Result<()> {
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_stored_under_the_old_name_still_decodes() {
        // What the app wrote when it was called Mailbox.
        let stored = format!("{LEGACY_ENCODED_PREFIX}{}", base64(b"hunter2"));
        assert_eq!(
            decode(&stored).unwrap(),
            "hunter2",
            "the rename must not turn a stored password into a literal marker"
        );
    }

    #[test]
    fn no_slot_reuses_another_slots_name_across_the_rename() {
        let mut names: Vec<_> = [Slot::Password, Slot::RefreshToken, Slot::GoogleClient, Slot::ChatGpt]
            .iter()
            .flat_map(|s| std::iter::once(s.service()).chain(s.legacy_service()))
            .collect();
        names.sort_unstable();
        let total = names.len();
        names.dedup();
        assert_eq!(names.len(), total, "a fallback would read another slot's secret");
    }

    #[test]
    fn the_slots_do_not_share_a_service_name() {
        let others = [Slot::ChatGpt, Slot::Claude, Slot::ClientSource];
        let mut names: Vec<_> =
            Slot::ALL.iter().chain(&others).map(|s| s.service()).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total, "one slot would overwrite another");
    }

    // With no keyring it names the file instead, which holds every account.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_read_command_names_the_account() {
        let command = read_command(Slot::Password, "me@example.com");
        assert!(command.contains("me@example.com"), "{command}");
    }

    #[test]
    fn encoding_round_trips_and_leaves_hand_written_entries_alone() {
        for secret in ["hunter2", "", "with spaces", "e\u{301}\u{4e2d}\u{1f512}", "line\nbreak"] {
            assert_eq!(decode(&encode(secret)).unwrap(), secret, "{secret:?}");
        }

        // What the encoder produces is printable ASCII, which is the whole
        // reason it exists — `security -w` mangles anything else.
        assert!(encode("\u{4e2d}").is_ascii());

        // A password put there by hand, per the documented command, is stored
        // raw and must come back untouched.
        assert_eq!(decode("plain-password").unwrap(), "plain-password");
        // Including one that happens to look like base64.
        assert_eq!(decode("aGVsbG8=").unwrap(), "aGVsbG8=");
    }

    #[cfg(windows)]
    #[test]
    fn a_sealed_secret_is_unreadable_until_it_is_unsealed() {
        // Longer than the Credential Manager would take, which is why it is
        // not what this uses.
        for secret in ["hunter2", "", "e\u{301}\u{4e2d}", &"x".repeat(6_000)] {
            let sealed = seal(secret).unwrap();
            assert!(sealed.starts_with(PROTECTED_PREFIX), "{sealed}");
            assert_ne!(sealed, format!("{PROTECTED_PREFIX}{}", base64(secret.as_bytes())));
            assert_eq!(unseal(&sealed).unwrap(), secret);
        }
        assert!(unseal(&format!("{PROTECTED_PREFIX}{}", base64(b"nonsense"))).is_err());
        // Written in by hand, it is taken as it is.
        assert_eq!(unseal("plain-password").unwrap(), "plain-password");
    }

    #[test]
    fn a_corrupt_encoded_entry_is_an_error_rather_than_garbage() {
        // Better to say the entry is unreadable than to hand a mangled
        // password to a server and report an authentication failure.
        assert!(decode(&format!("{ENCODED_PREFIX}not base64!")).is_err());
    }

    // On Linux, only with a keyring running: `PEAKMAIL_TEST_KEYRING=1`, so that
    // a test run never writes into somebody's real keyring by surprise.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_secret_round_trips_through_the_keychain() {
        if cfg!(target_os = "linux") {
            if std::env::var_os("PEAKMAIL_TEST_KEYRING").is_none() {
                return;
            }
            assert_eq!(backend(), Backend::Keyring, "PEAKMAIL_TEST_KEYRING is set but there is no keyring");
        }
        // A unique account name, so a failed run leaves nothing that a later
        // run or a real account could collide with.
        let account = format!("peakmail-test-{}@example.invalid", std::process::id());

        assert_eq!(load(Slot::Password, &account).unwrap(), None, "starts empty");

        store(Slot::Password, &account, "hunter2\u{a0}\u{4e2d}").unwrap();
        assert_eq!(
            load(Slot::Password, &account).unwrap().as_deref(),
            Some("hunter2\u{a0}\u{4e2d}"),
            "non-ASCII survives the round trip"
        );

        // Storing twice updates rather than failing on a duplicate.
        store(Slot::Password, &account, "second").unwrap();
        assert_eq!(load(Slot::Password, &account).unwrap().as_deref(), Some("second"));

        // The command the config file is told to use reads back the password
        // itself. Not on the Mac, where what `security` prints is encoded.
        if backend() == Backend::Keyring {
            let read = std::process::Command::new("sh")
                .arg("-c")
                .arg(read_command(Slot::Password, &account))
                .output()
                .expect("running secret-tool");
            assert!(read.status.success(), "{}", String::from_utf8_lossy(&read.stderr));
            assert_eq!(String::from_utf8_lossy(&read.stdout).trim_end(), "second");
        }

        // The slots are independent.
        assert_eq!(load(Slot::RefreshToken, &account).unwrap(), None);

        delete(Slot::Password, &account).unwrap();
        assert_eq!(load(Slot::Password, &account).unwrap(), None);

        // Deleting what is not there is not an error; account removal runs it
        // over every slot without knowing which were ever used.
        delete(Slot::Password, &account).unwrap();
    }
}
