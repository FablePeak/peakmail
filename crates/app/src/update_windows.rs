//! Putting a newer PeakMail in place of this one, on Windows.
//!
//! `nsh-updater` does the parts that are the same for every program: reading
//! what a release offers (`latest.json`, beside the download), checking the
//! download against it, and swapping the files. What is decided here is when
//! that may be done at all.
//!
//! A download is one folder with the program in it, and an update replaces
//! **everything** in that folder. Somebody who took `peakmail.exe` out of it
//! and put it on the desktop has a folder holding a good deal more than
//! PeakMail, so a folder with anything else in it is never touched: that copy
//! is sent to the download page instead (see [`only_ours`]).
//!
//! The program is not signed, so nothing proves who built a download beyond
//! where it came from: both files are asked for over TLS from this project's
//! own releases, which is what somebody downloading it by hand relies on too.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use nsh_updater::install::{Installation, Staged};
use nsh_updater::{Config, Download};

use super::{MAX_DMG_BYTES, MAX_JSON_BYTES, Release, Version, current};

const REPOSITORY: &str = "FablePeak/peakmail";
const PROGRAM: &str = "peakmail.exe";

/// What a download holds beside the program, in lower case.
const COMPANIONS: &[&str] = &["license.txt"];

/// How the updater names what it has yet to clear away.
const LEFTOVER: &str = ".nsh-updater-";

/// Set for the copy an update starts: the process it takes over from.
const REPLACES: &str = "PEAKMAIL_REPLACES";

/// The new version, unpacked beside this one and ready to be swapped in.
/// Dropping it removes what was unpacked.
pub struct Mounted(Staged);

/// A folder to take `latest.json` and the download from instead of GitHub, for
/// trying an update out before it is published. Not in a released program,
/// where a variable must not decide what gets installed.
fn rehearsal() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os("PEAKMAIL_UPDATE_FROM").map(PathBuf::from)
}

fn config() -> Config {
    let mut config = Config::default();
    config.id = "com.fablepeak.peakmail".into();
    config.version = current().to_string();
    config.github = Some(REPOSITORY.into());
    config
}

/// Asks what the latest release is, and returns it only if it is newer.
pub async fn check() -> Result<Option<Release>> {
    let config = config();
    if let Some(folder) = rehearsal() {
        return offered(&config, &std::fs::read(folder.join(nsh_updater::MANIFEST))?);
    }
    let (status, manifest) =
        peakmail_net::http::fetch_status(&config.manifest_url(), "application/json", MAX_JSON_BYTES)
            .await
            .context("asking for the latest release")?;
    // No release yet, or one from before releases said this.
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        bail!("the release server returned HTTP {status}");
    }
    offered(&config, &manifest)
}

/// The half of [`check`] that does not need the network.
fn offered(config: &Config, manifest: &[u8]) -> Result<Option<Release>> {
    let Some(found) = config.check(manifest, None, &nsh_updater::platform())? else {
        return Ok(None);
    };
    let version = Version::parse(&found.version)
        .with_context(|| format!("unreadable version: {:?}", found.version))?;
    Ok(Some(Release {
        version,
        notes: found.notes.unwrap_or_default().trim().to_string(),
        dmg_url: found.url,
        page_url: format!("https://github.com/{REPOSITORY}/releases/tag/v{version}"),
        sha256: Some(found.sha256.context("the release does not say what its download should be")?),
    }))
}

/// Downloads the release to a file of our own, if it is what was promised.
pub async fn download(release: &Release) -> Result<PathBuf> {
    let bytes = match rehearsal() {
        Some(folder) => std::fs::read(folder.join("peakmail-windows-x86_64.zip"))?,
        None => peakmail_net::http::fetch(&release.dmg_url, "application/octet-stream", MAX_DMG_BYTES)
            .await
            .with_context(|| format!("downloading PeakMail {}", release.version))?,
    };
    let expected = release.sha256.as_deref().context("nothing to check the download against")?;
    let mut arrived = Download::new(expected, None);
    arrived.update(&bytes)?;
    arrived.finish()?;

    let path = std::env::temp_dir()
        .join(format!("peakmail-update-{}-{}.zip", release.version, std::process::id()));
    std::fs::write(&path, &bytes).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Unpacks the download beside this copy and sees that it holds a program.
pub fn verify(archive: &Path) -> Result<Mounted> {
    let installed = installation().context("PeakMail is not in a folder of its own")?;
    Ok(Mounted(installed.stage(archive)?))
}

/// Puts the new version in place of this one and starts it. The caller quits
/// at once: the new copy waits for that before it opens the mailbox.
pub fn install(new: Mounted) -> Result<()> {
    // Looked at again, because a file may have been put there since.
    if installation().is_none() {
        bail!("PeakMail is not in a folder of its own");
    }
    let program = new.0.finish()?;
    Command::new(&program)
        .env(REPLACES, std::process::id().to_string())
        .spawn()
        .context("starting the new version")?;
    Ok(())
}

/// Waits for the copy this one replaces to be gone, and clears away its files.
///
/// Before anything else. While the old copy runs it still has the mailbox, and
/// a new one that found it there would hand over to it and quit, which would
/// leave no PeakMail open at all.
pub fn take_over() {
    if let Some(old) = std::env::var(REPLACES).ok().and_then(|id| id.parse().ok()) {
        wait_for(old);
    }
    if can_install()
        && let Some(installed) = installation()
    {
        installed.remove_leftovers();
    }
}

fn wait_for(process: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

    // Saving what is open takes a moment. After this long it is stuck, and
    // starting beside it is better than not starting.
    const PATIENCE_MS: u32 = 15_000;
    // SAFETY: a handle that is null is not used, and one that is not is closed.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, process);
        if !handle.is_null() {
            WaitForSingleObject(handle, PATIENCE_MS);
            CloseHandle(handle);
        }
    }
}

/// Whether this copy could install an update over itself: a published one, in
/// a folder of its own that this user may write to.
pub fn can_install() -> bool {
    super::WINDOWS_TAG.is_some_and(|tag| !tag.is_empty())
        && installation().is_some_and(|installed| installed.can_install())
}

fn installation() -> Option<Installation> {
    installation_at(&std::env::current_exe().ok()?)
}

fn installation_at(program: &Path) -> Option<Installation> {
    let folder = program.parent()?;
    // A drive has no folder around it to unpack beside.
    folder.parent()?;
    let named = program.file_name()?.to_string_lossy().eq_ignore_ascii_case(PROGRAM);
    (named && only_ours(folder)).then(|| Installation::directory(folder, program)).flatten()
}

/// Whether there is nothing in `folder` but what came in the download. All of
/// it goes when an update is put there, so one file more is one too many.
fn only_ours(folder: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else { return false };
    entries.into_iter().all(|entry| {
        entry.is_ok_and(|entry| {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            name == PROGRAM || COMPANIONS.contains(&name.as_str()) || name.starts_with(LEFTOVER)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peakmail-update-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest(version: &str) -> Vec<u8> {
        serde_json::json!({
            "id": "com.fablepeak.peakmail",
            "version": version,
            "notes": "  Fixed a thing.  ",
            "platforms": { nsh_updater::platform(): {
                "url": format!("https://github.com/{REPOSITORY}/releases/download/v{version}/peakmail-windows-x86_64.zip"),
                "sha256": "00",
            }},
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn a_newer_release_is_offered_and_this_one_is_not() {
        let release = offered(&config(), &manifest("99.0.0")).unwrap().expect("newer");
        assert_eq!(release.version, Version(99, 0, 0));
        assert_eq!(release.notes, "Fixed a thing.");
        assert_eq!(release.page_url, "https://github.com/FablePeak/peakmail/releases/tag/v99.0.0");
        assert!(release.dmg_url.ends_with("/v99.0.0/peakmail-windows-x86_64.zip"));

        assert_eq!(offered(&config(), &manifest(&current().to_string())).unwrap(), None);
        assert_eq!(offered(&config(), &manifest("0.0.1")).unwrap(), None);
        assert!(offered(&config(), b"<html>").is_err());
    }

    #[test]
    fn a_folder_with_anything_else_in_it_is_left_alone() {
        let dir = folder("ours");
        let program = dir.join(PROGRAM);
        std::fs::write(&program, "").unwrap();
        std::fs::write(dir.join("LICENSE.txt"), "").unwrap();
        std::fs::write(dir.join(".nsh-updater-old-1-peakmail.exe"), "").unwrap();
        assert!(installation_at(&program).is_some());

        // The desktop, or Downloads: an update would take the photo with it.
        std::fs::write(dir.join("photo.jpg"), "").unwrap();
        assert!(installation_at(&program).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_program_by_another_name_is_left_alone() {
        let dir = folder("renamed");
        let program = dir.join("peakmail (1).exe");
        std::fs::write(&program, "").unwrap();
        assert!(installation_at(&program).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
