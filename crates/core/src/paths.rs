//! Where PeakMail keeps its files.
//!
//! Shared by the config loader and the settings store so there is one answer
//! to "where does this live", and one place to fix it per platform.

use std::path::{Path, PathBuf};

/// The user's folder: `HOME`, or what Windows calls it.
///
/// Not `HOME` on Windows even when it is set. Git's shell sets it and nothing
/// else does, and the same mailbox has to be found from either.
const HOME_VAR: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// `~/.config/peakmail`, or the platform equivalent: `%APPDATA%\peakmail` on Windows.
pub fn config_dir() -> PathBuf {
    resolve(
        "XDG_CONFIG_HOME",
        cfg!(windows).then_some("APPDATA"),
        ".config",
        |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from),
    )
    .join("peakmail")
}

/// `~/.local/share/peakmail`, or the platform equivalent: `%LOCALAPPDATA%\peakmail`
/// on Windows, because a mail store is too big to roam with a profile.
pub fn data_dir() -> PathBuf {
    resolve(
        "XDG_DATA_HOME",
        cfg!(windows).then_some("LOCALAPPDATA"),
        ".local/share",
        |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from),
    )
    .join("peakmail")
}

/// Where saved attachments go, or `None` with no home directory at all.
///
/// `~/Downloads`, except on a Linux desktop that calls it something else: the
/// folder is translated there along with everything else, and the desktop
/// writes down what it was translated to.
pub fn downloads_dir() -> Option<PathBuf> {
    let home = std::env::var_os(HOME_VAR).filter(|v| !v.is_empty()).map(PathBuf::from)?;
    let named = cfg!(target_os = "linux")
        .then(|| resolve("XDG_CONFIG_HOME", None, ".config", |name| {
            std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
        }))
        .and_then(|config| std::fs::read_to_string(config.join("user-dirs.dirs")).ok())
        .and_then(|text| user_dir(&text, "XDG_DOWNLOAD_DIR", &home));
    Some(named.unwrap_or_else(|| home.join("Downloads")))
}

/// Reads one folder out of `user-dirs.dirs`, whose lines are
/// `XDG_DOWNLOAD_DIR="$HOME/Downloads"` and nothing more elaborate.
///
/// A folder set to the home directory itself is how that file says there is
/// not one, and it is not where anybody wants a stranger's attachments.
fn user_dir(text: &str, name: &str, home: &Path) -> Option<PathBuf> {
    let value = text.lines().find_map(|line| {
        line.trim().strip_prefix(name)?.trim_start().strip_prefix('=')
    })?;
    let value = value.trim().trim_matches('"');
    let path = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(value),
    };
    (path.is_absolute() && path != home).then_some(path)
}

/// The lookup is a parameter so this is testable without mutating the process
/// environment, which tests share.
///
/// A variable that is set but *empty* counts as unset. Taking it literally
/// yields a relative path, which would quietly put the user's mail and
/// credentials in whatever directory the app happened to start in.
fn resolve(
    xdg_var: &str,
    system_var: Option<&str>,
    home_suffix: &str,
    var: impl Fn(&str) -> Option<PathBuf>,
) -> PathBuf {
    var(xdg_var)
        .or_else(|| system_var.and_then(&var))
        .or_else(|| var(HOME_VAR).map(|home| home.join(home_suffix)))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stands in for the environment. An empty value models "set but empty",
    /// which the real lookup collapses to "unset".
    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<PathBuf> + use<> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();

        move |name| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| PathBuf::from(v))
    }

    // The file is a Linux desktop's, and `/home/me` is no absolute path on
    // Windows, where it is never read.
    #[cfg(not(windows))]
    #[test]
    fn a_translated_downloads_folder_is_found() {
        let home = Path::new("/home/me");
        let file = "# written by xdg-user-dirs-update\n\
                    XDG_DESKTOP_DIR=\"$HOME/Bureau\"\n\
                    XDG_DOWNLOAD_DIR=\"$HOME/T\u{e9}l\u{e9}chargements\"\n";
        let find = |text: &str| user_dir(text, "XDG_DOWNLOAD_DIR", home);

        assert_eq!(find(file), Some(home.join("T\u{e9}l\u{e9}chargements")));
        assert_eq!(find("XDG_DOWNLOAD_DIR=\"/mnt/big\""), Some("/mnt/big".into()));
        // Switched off, missing, or nonsense: the caller falls back.
        assert_eq!(find("XDG_DOWNLOAD_DIR=\"$HOME/\""), None);
        assert_eq!(find("XDG_DESKTOP_DIR=\"$HOME/Bureau\""), None);
        assert_eq!(find("XDG_DOWNLOAD_DIR=\"Downloads\""), None);
    }

    #[test]
    fn the_xdg_variable_wins_when_set() {
        let dir = resolve("XDG_CONFIG_HOME", None, ".config", env(&[
            ("XDG_CONFIG_HOME", "/xdg"),
            (HOME_VAR, "/u/me"),
        ]));
        assert_eq!(dir, PathBuf::from("/xdg"));
    }

    #[test]
    fn an_empty_variable_falls_through_instead_of_going_relative() {
        let dir = resolve("XDG_CONFIG_HOME", None, ".config", env(&[
            ("XDG_CONFIG_HOME", ""),
            (HOME_VAR, "/u/me"),
        ]));
        assert_eq!(
            dir,
            PathBuf::from("/u/me/.config"),
            "an empty XDG_CONFIG_HOME must not yield a relative path"
        );
    }

    #[test]
    fn data_and_config_use_different_home_suffixes() {
        let vars = [(HOME_VAR, "/u/me")];
        assert_eq!(
            resolve("XDG_CONFIG_HOME", None, ".config", env(&vars)),
            PathBuf::from("/u/me/.config")
        );
        assert_eq!(
            resolve("XDG_DATA_HOME", None, ".local/share", env(&vars)),
            PathBuf::from("/u/me/.local/share")
        );
    }

    #[test]
    fn the_systems_own_folder_comes_between_xdg_and_home() {
        let find = |pairs: &[(&str, &str)]| {
            resolve("XDG_CONFIG_HOME", Some("APPDATA"), ".config", env(pairs))
        };
        let (xdg, system, home) =
            (("XDG_CONFIG_HOME", "/xdg"), ("APPDATA", "/roaming"), (HOME_VAR, "/u/me"));
        assert_eq!(find(&[xdg, system, home]), PathBuf::from("/xdg"));
        assert_eq!(find(&[system, home]), PathBuf::from("/roaming"));
        assert_eq!(find(&[("APPDATA", ""), home]), PathBuf::from("/u/me/.config"));
    }

    #[test]
    fn with_no_environment_at_all_the_path_is_still_usable() {
        assert_eq!(resolve("XDG_CONFIG_HOME", None, ".config", env(&[])), PathBuf::from("."));
    }
}
