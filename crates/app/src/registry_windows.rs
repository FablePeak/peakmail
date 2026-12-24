//! The few things PeakMail reads and writes in the Windows registry: all of
//! them under the user's own `HKEY_CURRENT_USER`, where no permission from an
//! administrator is needed.

use std::io::{Error, Result};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW,
    RegGetValueW, RegSetKeyValueW,
};

/// The name of a key's default value.
pub const DEFAULT: &str = "";

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// What a call came to. Something that was not there to remove is removed.
fn outcome(code: u32) -> Result<()> {
    match code {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        code => Err(Error::from_raw_os_error(code as i32)),
    }
}

/// Writes a line of text, making the key if there is none.
pub fn set(key: &str, name: &str, value: &str) -> Result<()> {
    let (key, name, value) = (wide(key), wide(name), wide(value));
    // SAFETY: every pointer is to a string ended by a zero, alive for the call.
    outcome(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        )
    })
}

pub fn set_number(key: &str, name: &str, value: u32) -> Result<()> {
    let (key, name) = (wide(key), wide(name));
    // SAFETY: as in `set`, and a DWORD is the four bytes said here.
    outcome(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_DWORD,
            (&raw const value).cast(),
            4,
        )
    })
}

/// A line of text, if it is there.
pub fn get(key: &str, name: &str) -> Option<String> {
    let (key, name) = (wide(key), wide(name));
    let mut text = [0u16; 2048];
    let mut bytes = size_of_val(&text) as u32;
    // SAFETY: `bytes` says how much room there is, and comes back as how much
    // was used, with the zero at the end.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let used = (bytes as usize / 2).saturating_sub(1).min(text.len());
    (code == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..used]))
}

/// Removes a key with everything in it.
pub fn remove(key: &str) -> Result<()> {
    let key = wide(key);
    // SAFETY: a string ended by a zero, alive for the call.
    outcome(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) })
}

/// Removes one value and leaves the rest of its key.
pub fn remove_value(key: &str, name: &str) -> Result<()> {
    let (key, name) = (wide(key), wide(name));
    // SAFETY: as in `remove`.
    outcome(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) })
}

/// A key of its own for a test, gone when the test is done.
#[cfg(test)]
pub struct Scratch(pub String);

#[cfg(test)]
impl Scratch {
    pub fn new(name: &str) -> Self {
        Self(format!("Software\\PeakMail-test-{name}-{}", std::process::id()))
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        remove(&self.0).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_back_and_can_be_removed() {
        let scratch = Scratch::new("registry");
        let key = format!("{}\\A\\B", scratch.0);
        assert_eq!(get(&key, "Name"), None);
        set(&key, "Name", "Thư của Đạt").unwrap();
        set(&key, DEFAULT, "").unwrap();
        set_number(&key, "Number", 7).unwrap();
        assert_eq!(get(&key, "Name").as_deref(), Some("Thư của Đạt"));
        assert_eq!(get(&key, DEFAULT).as_deref(), Some(""));
        assert_eq!(get(&key, "Number"), None, "a number is not a line of text");

        remove_value(&key, "Name").unwrap();
        assert_eq!(get(&key, "Name"), None);
        assert_eq!(get(&key, DEFAULT).as_deref(), Some(""), "the rest stays");
        remove(&scratch.0).unwrap();
        assert_eq!(get(&key, DEFAULT), None);
        remove(&scratch.0).expect("already gone is gone");
    }
}
