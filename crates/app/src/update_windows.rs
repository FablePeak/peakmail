//! Putting a newer PeakMail in place of this one, on Windows.
//!
//! `nsh-updater` does the parts that are the same for every program: reading
//! what a release offers (`latest.json`, beside the download), checking the
//! download against it, and unpacking it.
//!
//! What is replaced is the program and nothing else, so it does not matter
//! where the file is or what it is called: on the desktop, in Downloads as
//! `peakmail (1).exe`, among photos. The download is unpacked in the
//! temporary folder, and only the program is brought over from there.
//!
//! The program is not signed, so nothing proves who built a download beyond
//! where it came from: both files are asked for over TLS from this project's
//! own releases, which is what somebody downloading it by hand relies on too.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, bail};
use nsh_updater::install::Installation;
use nsh_updater::{Config, Download};

use super::{MAX_DMG_BYTES, MAX_JSON_BYTES, Release, Version, current};

const REPOSITORY: &str = "FablePeak/peakmail";
const PROGRAM: &str = "peakmail.exe";

/// The licence as it is shipped beside the program.
pub const LICENSE: &str = include_str!("../../../LICENSE");
pub const LICENSE_FILE: &str = "LICENSE.txt";

/// The program an update took the place of, which can only be deleted once it
/// has ended; and the new one while it is being copied.
const OLD: &str = ".peakmail-old-";
const NEW: &str = ".peakmail-new-";
/// What an update by version 0.2.1 leaves behind.
const OLDER: &str = ".nsh-updater-old-";

/// Set for the copy an update starts: the process it takes over from.
const REPLACES: &str = "PEAKMAIL_REPLACES";

/// The new version, unpacked in the temporary folder. Dropping it removes
/// what was unpacked.
pub struct Mounted {
    scratch: PathBuf,
    program: PathBuf,
}

impl Drop for Mounted {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.scratch).ok();
    }
}

/// A folder to take `latest.json` and the download from instead of GitHub, for
/// trying an update out before it is published. Not in a released program,
/// where a variable must not decide what gets installed.
pub(super) fn rehearsal() -> Option<PathBuf> {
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

/// Unpacks the download and sees that it holds a program.
pub fn verify(archive: &Path) -> Result<Mounted> {
    static UNPACKED: AtomicU32 = AtomicU32::new(0);
    let scratch = std::env::temp_dir().join(format!(
        "peakmail-new-{}-{}",
        std::process::id(),
        UNPACKED.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::remove_dir_all(&scratch).ok();
    let folder = scratch.join("PeakMail");
    let program = folder.join(PROGRAM);
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let mut new = Mounted { scratch, program };
    new.program = Installation::directory(&folder, &new.program)
        .context("unpacking the new version")?
        .install(archive)?;
    Ok(new)
}

/// Puts the new version in place of this one and starts it. The caller quits
/// at once: the new copy waits for that before it opens the mailbox.
pub fn install(new: Mounted) -> Result<()> {
    let program = std::env::current_exe()?;
    replace(&program, &new.program)?;
    // Only one that is ours: the same name is a common one.
    let license = program.with_file_name(LICENSE_FILE);
    let same = |text: &str| text.lines().eq(LICENSE.lines());
    if std::fs::read_to_string(&license).is_ok_and(|text| same(&text)) {
        std::fs::copy(new.program.with_file_name(LICENSE_FILE), &license).ok();
    }
    Command::new(&program)
        .env(REPLACES, std::process::id().to_string())
        .spawn()
        .context("starting the new version")?;
    Ok(())
}

/// Puts `new` where `program` is, which may be running: Windows lets a running
/// program be renamed, though not written to or deleted. On any failure the
/// old one is where it was.
pub fn replace(program: &Path, new: &Path) -> Result<()> {
    let id = std::process::id();
    let arriving = program.with_file_name(format!("{NEW}{id}.exe"));
    let leaving = program.with_file_name(format!("{OLD}{id}.exe"));

    let put = || -> std::io::Result<()> {
        // Written out rather than copied, so that nothing noted about the
        // download goes with it.
        std::fs::write(&arriving, std::fs::read(new)?)?;
        if !program.exists() {
            return std::fs::rename(&arriving, program);
        }
        std::fs::rename(program, &leaving)?;
        std::fs::rename(&arriving, program).inspect_err(|_| {
            if let Err(e) = std::fs::rename(&leaving, program) {
                log::error!("the old version could not be put back: {e}");
            }
        })
    };
    let done = put();
    std::fs::remove_file(&arriving).ok();
    // Gone at once when it was not running, and at the next start when it was.
    std::fs::remove_file(&leaving).ok();
    done.with_context(|| format!("replacing {}", program.display()))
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
    if published()
        && let Ok(program) = std::env::current_exe()
        && let Some(folder) = program.parent()
    {
        remove_leftovers(folder);
        // Nothing waits for these, and they are large.
        std::thread::spawn(|| remove_unpacked(&std::env::temp_dir(), is_running));
    }
}

/// Deletes the versions that copies of PeakMail which are gone downloaded and
/// did not install: one quit before that never clears its own away.
fn remove_unpacked(temp: &Path, running: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(temp) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // As `verify` and `download` name them.
        let unpacked = name.strip_prefix("peakmail-new-").and_then(|rest| rest.split_once('-')).map(|(id, _)| id);
        let archive = || {
            let rest = name.strip_prefix("peakmail-update-")?.strip_suffix(".zip")?;
            rest.rsplit_once('-').map(|(_, id)| id)
        };
        let Some(id) = unpacked.or_else(archive).and_then(|id| id.parse().ok()) else { continue };
        if running(id) {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(entry.path()).ok(),
            Ok(kind) if kind.is_file() => std::fs::remove_file(entry.path()).ok(),
            _ => None,
        };
    }
}

fn is_running(process: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

    // SAFETY: a handle that is null is not used, and one that is not is closed.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, process);
        if handle.is_null() {
            return false;
        }
        // One that has ended is there for as long as somebody has it open.
        let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        running
    }
}

/// Deletes what updates left in `folder`. What is still running stays until
/// the next time.
pub fn remove_leftovers(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = (name.starts_with(OLD) || name.starts_with(NEW)) && name.ends_with(".exe")
            || name.starts_with(OLDER);
        if ours && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            std::fs::remove_file(entry.path()).ok();
        }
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

/// Whether this is a build that was published, rather than somebody's own.
fn published() -> bool {
    super::WINDOWS_TAG.is_some_and(|tag| !tag.is_empty())
}

/// Whether this copy could install an update over itself: a published one, in
/// a folder this user may write to.
pub fn can_install() -> bool {
    published()
        && std::env::current_exe().is_ok_and(|program| program.parent().is_some_and(can_write))
}

fn can_write(folder: &Path) -> bool {
    let probe = folder.join(format!("{NEW}{}-probe.exe", std::process::id()));
    let written = std::fs::write(&probe, "").is_ok();
    written && std::fs::remove_file(&probe).is_ok()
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
    fn only_the_program_is_replaced_whatever_else_is_there() {
        let dir = folder("among-others");
        let program = dir.join("peakmail (1).exe");
        std::fs::write(&program, "old").unwrap();
        std::fs::write(dir.join("photo.jpg"), "a photo").unwrap();
        let new = folder("the-new-one").join(PROGRAM);
        std::fs::write(&new, "new").unwrap();

        replace(&program, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&program).unwrap(), "new", "under the name it had");
        assert_eq!(std::fs::read_to_string(dir.join("photo.jpg")).unwrap(), "a photo");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "and nothing is left over");

        std::fs::remove_file(&new).unwrap();
        replace(&program, &new).unwrap_err();
        assert_eq!(std::fs::read_to_string(&program).unwrap(), "new", "a failure changes nothing");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(new.parent().unwrap()).ok();
    }

    #[test]
    fn a_running_program_is_replaced() {
        let dir = folder("running");
        let program = dir.join("sleeps.exe");
        let system = std::env::var("SystemRoot").unwrap();
        std::fs::copy(Path::new(&system).join("System32").join("PING.EXE"), &program).unwrap();
        let mut running = Command::new(&program)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let new = dir.join("new");
        std::fs::write(&new, "new").unwrap();

        replace(&program, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&program).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "the old one waits to be deleted");

        running.kill().unwrap();
        running.wait().unwrap();
        // Windows lets go of the file a moment after the program has ended.
        for _ in 0..50 {
            remove_leftovers(&dir);
            if std::fs::read_dir(&dir).unwrap().count() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn what_a_copy_that_is_gone_unpacked_goes_too() {
        let dir = folder("unpacked");
        for name in ["peakmail-new-11-0", "peakmail-new-12-0", "peakmail-newer", "peakmail-new-mail-1"] {
            std::fs::create_dir_all(dir.join(name).join("PeakMail")).unwrap();
            std::fs::write(dir.join(name).join("PeakMail").join("peakmail.exe"), "").unwrap();
        }
        for name in ["peakmail-update-0.4.0-11.zip", "peakmail-update-0.4.0-12.zip", "peakmail-update-notes.zip"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        remove_unpacked(&dir, |id| id == 12);
        let mut left: Vec<_> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(
            left,
            [
                "peakmail-new-12-0",
                "peakmail-new-mail-1",
                "peakmail-newer",
                "peakmail-update-0.4.0-12.zip",
                "peakmail-update-notes.zip"
            ]
        );
        std::fs::remove_dir_all(&dir).ok();

        assert!(is_running(std::process::id()));
        assert!(!is_running(u32::MAX - 3));
    }

    #[test]
    fn leftovers_are_cleared_and_other_files_are_not() {
        let dir = folder("leftovers");
        for name in [
            ".peakmail-old-1.exe",
            ".peakmail-new-2.exe",
            ".nsh-updater-old-3-LICENSE.txt",
            "peakmail.exe",
            "notes.txt",
            "my.peakmail-old-1.exe",
        ] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        remove_leftovers(&dir);
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["my.peakmail-old-1.exe", "notes.txt", "peakmail.exe"]);
        assert!(can_write(&dir));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        std::fs::remove_dir_all(&dir).ok();
    }
}
