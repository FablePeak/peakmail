//! Installing PeakMail on Windows, and removing it.
//!
//! The installer is PeakMail itself: started under the name
//! `PeakMail-Setup.exe`, it puts a copy where a user's own programs go, makes
//! shortcuts to it, lists it under Settings › Apps, and starts it. Everything
//! is the user's own, so no administrator is asked. What it installs is an
//! ordinary `peakmail.exe`, which updates itself like any other
//! (`update_windows.rs`).
//!
//! Removing it takes away what installing it brought and leaves the mail, the
//! accounts and the settings, which were not part of the program.

use std::ffi::OsString;
use std::io;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    IPersistFile,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    ShellLink,
};
use windows::core::{GUID, HSTRING, Interface as _};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDRETRY, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_RETRYCANCEL,
    MB_SETFOREGROUND, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW,
};

use crate::i18n::{tr, trf};
use crate::registry::{self, wide};
use crate::update::{LICENSE, LICENSE_FILE, Version, current, remove_leftovers, replace};

const PROGRAM: &str = "peakmail.exe";
const SHORTCUT: &str = "PeakMail.lnk";
/// How the installer's own file name starts, in lower case. What follows is
/// the browser's: `PeakMail-Setup (1).exe`.
const SETUP: &str = "peakmail-setup";
/// PeakMail's line in Settings › Apps.
const LISTED: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\PeakMail";

/// What this process was started to do instead of opening the mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Install,
    Uninstall {
        /// Without a question or a word, for a script.
        quiet: bool,
    },
}

/// The job asked for, by an argument or by the name the program goes under.
pub fn job(program: &Path, args: &[OsString]) -> Option<Job> {
    match args.first().and_then(|arg| arg.to_str()) {
        Some("--install") => Some(Job::Install),
        Some("--uninstall") => Some(Job::Uninstall { quiet: args[1..].iter().any(|a| a == "--quiet") }),
        Some(_) => None,
        None => program
            .file_name()
            .is_some_and(|name| name.to_string_lossy().to_lowercase().starts_with(SETUP))
            .then_some(Job::Install),
    }
}

/// Does it, and says how it went. There is no window of PeakMail's to say it
/// in, so what has to be said goes in a message box.
pub fn run(job: Job) -> Result<()> {
    crate::i18n::set_language(crate::settings::Settings::load().language);
    let (done, failed) = match job {
        Job::Install => (install(), tr("PeakMail could not be installed.")),
        Job::Uninstall { quiet } => (uninstall(quiet), tr("PeakMail could not be removed.")),
    };
    if let Err(e) = &done
        && job != (Job::Uninstall { quiet: true })
    {
        say(&format!("{failed}\n\n{e:#}"), MB_OK | MB_ICONERROR);
    }
    done
}

/// A message box, and which button closed it.
fn say(text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    let (text, title) = (wide(text), wide("PeakMail"));
    // SAFETY: both strings end in a zero and outlive the call.
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), style | MB_SETFOREGROUND)
    }
}

// ---------------------------------------------------------------- installing

/// Where PeakMail is installed. Beside its mail and not in the same folder,
/// so that removing one cannot touch the other.
fn folder() -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty());
    Ok(PathBuf::from(local.context("Windows did not say where programs go")?).join("Programs").join("PeakMail"))
}

fn install() -> Result<()> {
    let source = std::env::current_exe()?;
    let folder = folder()?;
    let program = folder.join(PROGRAM);

    // An installer found again in Downloads after months must not take the
    // program back to what it was then.
    let newer = registry::get(LISTED, "DisplayVersion")
        .and_then(|version| Version::parse(&version))
        .is_some_and(|installed| installed > current());
    if newer && program.is_file() {
        say(tr("A newer PeakMail is already installed. It opens now."), MB_OK | MB_ICONINFORMATION);
        return start(&program);
    }

    let again = program.is_file();
    if !same_file(&source, &program) {
        if !closed(&program) {
            return Ok(());
        }
        std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
        replace(&program, &source)?;
        remove_leftovers(&folder);
    }
    std::fs::write(folder.join(LICENSE_FILE), LICENSE)?;

    list(LISTED, &program)?;
    // What is above is PeakMail installed. The rest is how to get to it, and
    // no reason to say that it is not.
    let mut shortcuts = vec![FOLDERID_Programs];
    if !again {
        // Only the first time: one that was deleted was not wanted.
        shortcuts.push(FOLDERID_Desktop);
    }
    for place in shortcuts {
        let made = known_folder(&place)
            .context("no such folder")
            .and_then(|place| shortcut(&place.join(SHORTCUT), &program));
        if let Err(e) = made {
            log::warn!("a shortcut could not be made: {e:#}");
        }
    }
    if let Err(e) = crate::default_mail::register(&program) {
        log::warn!("PeakMail could not be put on the list of mail apps: {e}");
    }
    start(&program)
}

fn start(program: &Path) -> Result<()> {
    Command::new(program).spawn().context("starting PeakMail")?;
    Ok(())
}

/// Waits for the installed copy to be closed, asking for it. `false` when the
/// person would rather not.
fn closed(program: &Path) -> bool {
    while running(program) {
        let ask = tr("PeakMail is open. Close it, then press Retry.");
        if say(ask, MB_RETRYCANCEL | MB_ICONINFORMATION) != IDRETRY {
            return false;
        }
    }
    true
}

/// Whether a process other than this one runs `program`.
fn running(program: &Path) -> bool {
    let me = std::process::id();
    let name = program.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    // SAFETY: the snapshot is checked before use and closed after; the entry
    // says its own size, as the calls want.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more && !found {
            let length = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            found = entry.th32ProcessID != me
                && String::from_utf16_lossy(&entry.szExeFile[..length]).to_lowercase() == name
                && program_of(entry.th32ProcessID).is_some_and(|theirs| same_file(&theirs, program));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

/// The file a process runs.
fn program_of(process: u32) -> Option<PathBuf> {
    let mut path = [0u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: a null handle is not used and any other is closed; `length` is
    // the room there is, and comes back as what was used.
    let ok = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if handle.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut length);
        CloseHandle(handle);
        ok
    };
    (ok != 0).then(|| String::from_utf16_lossy(&path[..length as usize]).into())
}

fn same_file(a: &Path, b: &Path) -> bool {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    real(a).to_string_lossy().eq_ignore_ascii_case(&real(b).to_string_lossy())
}

/// Writes PeakMail's line in Settings › Apps.
fn list(key: &str, program: &Path) -> io::Result<()> {
    let path = program.to_string_lossy();
    let folder = program.parent().unwrap_or(program).to_string_lossy();
    for (name, value) in [
        ("DisplayName", "PeakMail"),
        ("DisplayVersion", &current().to_string()),
        ("DisplayIcon", &path),
        ("Publisher", "FablePeak"),
        ("InstallLocation", &folder),
        ("URLInfoAbout", "https://github.com/FablePeak/peakmail"),
        ("UninstallString", &format!("\"{path}\" --uninstall")),
        ("QuietUninstallString", &format!("\"{path}\" --uninstall --quiet")),
    ] {
        registry::set(key, name, value)?;
    }
    let kilobytes = std::fs::metadata(program).map_or(0, |file| file.len() / 1024);
    for (name, value) in [("NoModify", 1), ("NoRepair", 1), ("EstimatedSize", kilobytes as u32)] {
        registry::set_number(key, name, value)?;
    }
    Ok(())
}

/// Has Settings › Apps say the version that is there now, after the installed
/// copy has updated itself.
pub fn keep_listed() {
    let Ok(program) = std::env::current_exe() else { return };
    let listed = registry::get(LISTED, "DisplayVersion");
    if listed.is_some_and(|version| version != current().to_string())
        && folder().is_ok_and(|folder| same_file(&folder.join(PROGRAM), &program))
        && let Err(e) = list(LISTED, &program)
    {
        log::warn!("the version under Settings > Apps could not be changed: {e}");
    }
}

fn known_folder(which: &GUID) -> Option<PathBuf> {
    // SAFETY: the text is Windows' own and freed once it has been copied.
    unsafe {
        let path = SHGetKnownFolderPath(which, KF_FLAG_DEFAULT, None).ok()?;
        let copy = path.to_string().ok();
        CoTaskMemFree(Some(path.0.cast()));
        copy.map(PathBuf::from)
    }
}

/// Makes a shortcut to `program`, known to the taskbar as the same app as the
/// window it opens.
fn shortcut(at: &Path, program: &Path) -> Result<()> {
    // SAFETY: plain COM calls on this thread, with strings that outlive them.
    unsafe {
        // Already done on this thread is fine, and the only other way for it
        // to go wrong shows in the next line.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(program))?;
        link.SetIconLocation(&HSTRING::from(program), 0)?;
        link.SetDescription(&HSTRING::from(tr("Mail, from the keyboard.")))?;
        if let Some(folder) = program.parent() {
            link.SetWorkingDirectory(&HSTRING::from(folder))?;
        }
        let about: IPropertyStore = link.cast()?;
        about.SetValue(&PKEY_AppUserModel_ID, &PROPVARIANT::from(crate::frame::APP_ID))?;
        about.Commit()?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)?;
    }
    Ok(())
}

// ----------------------------------------------------------------- removing

fn uninstall(quiet: bool) -> Result<()> {
    let folder = folder()?;
    let program = folder.join(PROGRAM);
    let mail = peakmail_core::paths::data_dir();
    if !quiet {
        let ask = trf(
            "Remove PeakMail from this computer?\n\nYour mail, accounts and settings stay in {folder}.",
            &[("folder", &mail.display())],
        );
        if say(&ask, MB_YESNO | MB_ICONQUESTION) != IDYES || !closed(&program) {
            return Ok(());
        }
    } else if running(&program) {
        anyhow::bail!("PeakMail is open");
    }

    // The program first: if it cannot go, everything still works.
    if program.is_file() {
        take_away(&program)?;
    }
    let license = folder.join(LICENSE_FILE);
    if std::fs::read_to_string(&license).is_ok_and(|text| text.lines().eq(LICENSE.lines())) {
        std::fs::remove_file(&license).ok();
    }
    remove_leftovers(&folder);
    // Only if it is empty. Anything else in it is not PeakMail's.
    std::fs::remove_dir(&folder).ok();

    for place in [FOLDERID_Programs, FOLDERID_Desktop] {
        if let Some(place) = known_folder(&place) {
            std::fs::remove_file(place.join(SHORTCUT)).ok();
        }
    }
    crate::default_mail::unregister(&program);
    forget_notifications(&program);
    registry::remove(LISTED)?;

    if !quiet {
        say(tr("PeakMail was removed."), MB_OK | MB_ICONINFORMATION);
    }
    Ok(())
}

/// What the notifications wrote down about this copy: see
/// `nsh_core::notifications::windows_registry`.
fn forget_notifications(program: &Path) {
    use nsh_core::notifications::windows_registry::{app_key, class_registry_key};
    let class = class_registry_key(crate::frame::APP_ID);
    let theirs = registry::get(&format!("{class}\\LocalServer32"), registry::DEFAULT);
    let path = program.to_string_lossy().to_lowercase();
    if theirs.is_some_and(|command| command.to_lowercase().contains(&path)) {
        registry::remove(&class).ok();
        registry::remove(&app_key(crate::frame::APP_ID)).ok();
    }
}

/// Deletes the program, which is this very one when it is removed from
/// Settings › Apps. A program cannot delete itself while it runs but can be
/// moved, so it goes to the temporary folder and is deleted from there a
/// moment after it has ended.
fn take_away(program: &Path) -> Result<()> {
    if std::fs::remove_file(program).is_ok() {
        return Ok(());
    }
    let aside = std::env::temp_dir().join(format!("peakmail-removed-{}.exe", std::process::id()));
    let aside = match std::fs::rename(program, &aside) {
        Ok(()) => aside,
        // The temporary folder is on another drive.
        Err(_) => {
            let here = program.with_file_name("peakmail-removed.exe");
            std::fs::rename(program, &here).context("deleting the program")?;
            here
        }
    };
    let delete = r#"/d /c "for /l %i in (1,1,30) do @if exist "%PEAKMAIL_REMOVED%" (ping -n 2 127.0.0.1 >nul & del /q "%PEAKMAIL_REMOVED%" 2>nul)""#;
    if let Err(e) = Command::new("cmd.exe")
        .raw_arg(delete)
        .env("PEAKMAIL_REMOVED", &aside)
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        // It is out of the way, and Windows clears that folder in time.
        log::warn!("{} is left to be deleted: {e}", aside.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Scratch;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peakmail-install-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_name_or_an_argument_makes_it_an_installer() {
        let asked = |name: &str, args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(Into::into).collect();
            job(&Path::new(r"C:\Downloads").join(name), &args)
        };
        assert_eq!(asked("PeakMail-Setup.exe", &[]), Some(Job::Install));
        assert_eq!(asked("peakmail-setup (1).exe", &[]), Some(Job::Install));
        assert_eq!(asked("peakmail.exe", &[]), None);
        assert_eq!(asked("peakmail (1).exe", &[]), None);
        assert_eq!(asked("PeakMail-Setup.exe", &["--help"]), None, "asked for something else");
        assert_eq!(asked("peakmail.exe", &["--install"]), Some(Job::Install));
        assert_eq!(asked("peakmail.exe", &["--uninstall"]), Some(Job::Uninstall { quiet: false }));
        assert_eq!(asked("peakmail.exe", &["--uninstall", "--quiet"]), Some(Job::Uninstall { quiet: true }));
        assert_eq!(asked("peakmail.exe", &["--mailto", "--uninstall"]), None, "a link cannot ask");
    }

    #[test]
    fn the_line_in_settings_says_how_to_remove_it() {
        let scratch = Scratch::new("listed");
        let dir = folder("listed");
        let program = dir.join(PROGRAM);
        std::fs::write(&program, vec![0; 4096]).unwrap();
        list(&scratch.0, &program).unwrap();
        let read = |name| registry::get(&scratch.0, name).unwrap_or_default();
        assert_eq!(read("DisplayName"), "PeakMail");
        assert_eq!(read("DisplayVersion"), current().to_string());
        assert_eq!(read("InstallLocation"), dir.to_string_lossy());
        assert_eq!(read("UninstallString"), format!("\"{}\" --uninstall", program.display()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_shortcut_is_made_and_made_again() {
        let dir = folder("shortcut");
        let program = dir.join(PROGRAM);
        std::fs::write(&program, "").unwrap();
        let at = dir.join("Thư.lnk");
        shortcut(&at, &program).unwrap();
        shortcut(&at, &program).unwrap();
        let link = std::fs::read(&at).unwrap();
        let holds = |text: &str| {
            let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            link.windows(text.len()).any(|part| part == text)
        };
        assert!(holds(PROGRAM), "it says what to start");
        assert!(holds(crate::frame::APP_ID), "and which app that is");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_running_program_is_seen_and_can_be_taken_away() {
        let dir = folder("taken");
        let program = dir.join(PROGRAM);
        let system = std::env::var("SystemRoot").unwrap();
        std::fs::copy(Path::new(&system).join("System32").join("PING.EXE"), &program).unwrap();
        assert!(!running(&program));
        let mut child = Command::new(&program)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(running(&program));
        assert!(!running(&dir.join("other.exe")));

        take_away(&program).unwrap();
        assert!(!program.exists(), "gone from its folder at once");
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir(&dir).expect("and nothing left there");
    }
}
