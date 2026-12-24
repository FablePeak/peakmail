//! Opening an address in the user's browser or mail program.
//!
//! Never through a shell: a URL from a message could carry anything, and
//! `cmd` reads `&` as the start of another command. Only web and mail
//! addresses are opened at all.

/// Whether an address is one this app hands to the system.
pub fn is_openable(url: &str) -> bool {
    if url.chars().any(|c| c.is_control()) {
        return false;
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    !rest.is_empty()
        && ["http", "https", "mailto"].iter().any(|ok| scheme.eq_ignore_ascii_case(ok))
}

/// Opens `url` with whatever the system uses for it. Safe from any thread.
pub fn open(url: &str) {
    if !is_openable(url) {
        log::warn!("not opening an address that is not a web or mail address");
        return;
    }
    launch(url);
}

#[cfg(windows)]
pub(crate) fn launch(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, url) = (wide("open"), wide(url));
    // Above 32 is success; anything else is an error code.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as usize <= 32 {
        log::warn!("the system could not open the address ({})", result as usize);
    }
}

#[cfg(not(windows))]
fn launch(url: &str) {
    let opener = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "xdg-open" };
    match std::process::Command::new(opener).arg(url).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => log::warn!("could not open the address: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::is_openable;

    #[test]
    fn web_and_mail_addresses_open_whole() {
        assert!(is_openable("https://example.com/authorize?client_id=a&state=b&scope=c"));
        assert!(is_openable("HTTP://example.com"));
        assert!(is_openable("mailto:someone@example.com?subject=a&body=b"));
    }

    #[test]
    fn nothing_else_opens() {
        for url in [
            "file:///C:/Windows/System32/calc.exe",
            "C:\\Windows\\System32\\calc.exe",
            "javascript:alert(1)",
            "ms-settings:",
            "https:",
            "calc & https://example.com",
            "https://example.com/\nfile:///x",
            "",
        ] {
            assert!(!is_openable(url), "{url:?}");
        }
    }
}
