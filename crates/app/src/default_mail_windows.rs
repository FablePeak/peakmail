//! Being the default mail app, on Windows.
//!
//! PeakMail says under `HKEY_CURRENT_USER` that it opens `mailto:` links and
//! how it is started to, which puts it on the list in Settings › Default apps.
//! Choosing it there is up to the person: Windows undoes a choice made by a
//! program. So asking for it writes that down, opens that page, and what is
//! chosen is seen when PeakMail's window comes forward again.

use std::path::{Path, PathBuf};

use windows_sys::Win32::UI::Shell::{
    ASSOCF_NONE, ASSOCSTR, ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME, ASSOCSTR_PROGID, AssocQueryStringW,
    SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify,
};

use super::Handler;
use crate::i18n::tr;
use crate::registry::{DEFAULT, get, remove, remove_value, set, wide};

/// PeakMail as the opener of `mailto:` links.
const PROGID: &str = "PeakMail.Url.mailto";
/// PeakMail on the list of apps.
const NAME: &str = "PeakMail";
/// Where a list of apps that can be a default is kept.
const REGISTERED: &str = "RegisteredApplications";

/// Everything is under here. A test has a key of its own.
const ROOT: &str = "Software";

/// Settings › Default apps, on PeakMail's own page where Windows has one.
const SETTINGS: &str = "ms-settings:defaultapps?registeredAppUser=PeakMail";

pub fn current() -> Handler {
    match ask(ASSOCSTR_PROGID).as_deref() {
        Some(PROGID) => Handler::PeakMail,
        // Nothing chosen yet: the "app" is Windows' own question of which.
        Some(_) if ask(ASSOCSTR_EXECUTABLE).is_some_and(|exe| asks_which(&exe)) => {
            Handler::Other(None)
        }
        Some(_) => Handler::Other(ask(ASSOCSTR_FRIENDLYAPPNAME)),
        None => Handler::Other(None),
    }
}

/// Whether the program is the one that asks which app to use.
fn asks_which(program: &str) -> bool {
    Path::new(program).file_name().is_some_and(|name| name.eq_ignore_ascii_case("OpenWith.exe"))
}

/// Puts PeakMail on the list and opens the page to choose it on.
pub fn claim() -> smol::channel::Receiver<Result<(), String>> {
    let (done, answer) = smol::channel::bounded(1);
    let result = std::env::current_exe().and_then(|exe| register(&exe)).map_err(|e| e.to_string());
    if result.is_ok() {
        crate::links::launch(SETTINGS);
    }
    let _ = done.try_send(result);
    answer
}

/// Says that `program` opens email links.
pub fn register(program: &Path) -> std::io::Result<()> {
    register_under(ROOT, program)?;
    announce();
    Ok(())
}

/// Takes all of it back, if it is `program` that it names.
pub fn unregister(program: &Path) {
    if registered_under(ROOT).is_some_and(|theirs| same_file(&theirs, program)) {
        unregister_under(ROOT);
        announce();
    }
}

/// Points what was said at this copy when the one it names is gone: moved, or
/// a folder that was thrown away.
pub fn repair() {
    if registered_under(ROOT).is_some_and(|theirs| !theirs.exists())
        && let Ok(exe) = std::env::current_exe()
        && let Err(e) = register(&exe)
    {
        log::warn!("could not say again that PeakMail opens email links: {e}");
    }
}

fn register_under(root: &str, program: &Path) -> std::io::Result<()> {
    let program = program.to_string_lossy();
    let icon = format!("{program},0");
    let link = format!("{root}\\Classes\\{PROGID}");
    set(&link, DEFAULT, "PeakMail")?;
    set(&link, "URL Protocol", "")?;
    set(&format!("{link}\\DefaultIcon"), DEFAULT, &icon)?;
    set(&format!("{link}\\Application"), "ApplicationName", NAME)?;
    set(&format!("{link}\\Application"), "ApplicationIcon", &icon)?;
    set(&format!("{link}\\shell\\open\\command"), DEFAULT, &format!("\"{program}\" --mailto \"%1\""))?;

    let abilities = format!("{root}\\Clients\\Mail\\{NAME}\\Capabilities");
    set(&format!("{root}\\Clients\\Mail\\{NAME}"), DEFAULT, NAME)?;
    set(&abilities, "ApplicationName", NAME)?;
    set(&abilities, "ApplicationDescription", tr("Mail, from the keyboard."))?;
    set(&abilities, "ApplicationIcon", &icon)?;
    set(&format!("{abilities}\\URLAssociations"), "mailto", PROGID)?;
    // Last, because it is what makes Windows read the rest.
    set(&format!("{root}\\{REGISTERED}"), NAME, &abilities)
}

fn unregister_under(root: &str) {
    for removed in [
        remove_value(&format!("{root}\\{REGISTERED}"), NAME),
        remove(&format!("{root}\\Clients\\Mail\\{NAME}")),
        remove(&format!("{root}\\Classes\\{PROGID}")),
    ] {
        if let Err(e) = removed {
            log::warn!("could not take PeakMail off the list of mail apps: {e}");
        }
    }
}

/// The program that is said to open the links.
fn registered_under(root: &str) -> Option<PathBuf> {
    let command = get(&format!("{root}\\Classes\\{PROGID}\\shell\\open\\command"), DEFAULT)?;
    Some(command.strip_prefix('"')?.split('"').next()?.into())
}

fn same_file(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// Has Windows look again at who opens what.
fn announce() {
    // SAFETY: this event takes no items.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null());
    }
}

/// Something about whoever opens `mailto:` links now.
fn ask(what: ASSOCSTR) -> Option<String> {
    let scheme = wide("mailto");
    let mut text = [0u16; 512];
    let mut length = text.len() as u32;
    // SAFETY: `length` says how much room there is, and comes back as how much
    // was used, with the zero at the end.
    let result = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            what,
            scheme.as_ptr(),
            std::ptr::null(),
            text.as_mut_ptr(),
            &mut length,
        )
    };
    let used = (length as usize).saturating_sub(1).min(text.len());
    (result == 0 && used > 0).then(|| String::from_utf16_lossy(&text[..used]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Scratch;

    #[test]
    fn the_program_is_put_on_the_list_and_taken_off_it() {
        let scratch = Scratch::new("default-mail");
        let root = &scratch.0;
        let program = Path::new(r"C:\Program files\Peak\peakmail (1).exe");
        assert_eq!(registered_under(root), None);

        register_under(root, program).unwrap();
        assert_eq!(registered_under(root).as_deref(), Some(program));
        let abilities = get(&format!("{root}\\RegisteredApplications"), "PeakMail").expect("listed");
        assert_eq!(get(&format!("{abilities}\\URLAssociations"), "mailto").as_deref(), Some(PROGID));
        assert_eq!(
            get(&format!("{root}\\Classes\\{PROGID}\\shell\\open\\command"), DEFAULT).as_deref(),
            Some(r#""C:\Program files\Peak\peakmail (1).exe" --mailto "%1""#),
        );

        unregister_under(root);
        assert_eq!(registered_under(root), None);
        assert_eq!(get(&format!("{root}\\RegisteredApplications"), "PeakMail"), None);
        assert_eq!(get(&abilities, "ApplicationName"), None);
    }
}
