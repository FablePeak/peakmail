//! One PeakMail per mailbox, on Windows.
//!
//! The same arrangement as `instance.rs`, over a named pipe instead of a
//! socket: the first copy on a store listens, and a later one hands it what it
//! was started with — links, or nothing, which means "come forward" — and
//! exits before it has opened the store. Two copies on one store would each
//! sync it and push the same changes.
//!
//! A pipe is gone the moment its process is, so there is never one left behind
//! by a crash to clean up.

use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND},
    System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    },
    UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow},
};

/// What starting up found.
pub enum Start {
    /// This is the only copy. Whatever later copies hand over arrives on the
    /// channel: a list of links, empty for "come forward".
    First(smol::channel::Receiver<Vec<String>>),
    /// Another copy had it, and now has these links too.
    HandedOver,
}

/// Becomes the copy for this store, or hands `links` to the one that is.
pub fn claim(store: &Path, links: &[String]) -> Start {
    claim_at(&pipe_name(store), links)
}

fn claim_at(name: &str, links: &[String]) -> Start {
    // Asked for as the first of its name, so of two copies starting together
    // exactly one gets it.
    let pipe = match listen(name) {
        Ok(pipe) => pipe,
        Err(taken) => {
            match hand_over(name, links) {
                Ok(()) => return Start::HandedOver,
                // There but not answering is a copy on its way out. Better
                // two copies for a moment than a click that does nothing.
                Err(e) => log::warn!("another PeakMail did not take the links: {e} ({taken})"),
            }
            let (_, nothing) = smol::channel::unbounded();
            return Start::First(nothing);
        }
    };

    let (sender, receiver) = smol::channel::unbounded();
    std::thread::Builder::new()
        .name("peakmail-instance".into())
        .spawn(move || {
            let pipe = File::from(pipe);
            loop {
                // Zero also when the other copy was quicker, and is connected
                // or has even left again. What it wrote is there to read.
                unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) };
                let links: Vec<String> = BufReader::new(&pipe)
                    .lines()
                    .map_while(Result::ok)
                    .filter(|line| !line.is_empty())
                    .collect();
                unsafe { DisconnectNamedPipe(pipe.as_raw_handle()) };
                if sender.send_blocking(links).is_err() {
                    break;
                }
            }
        })
        .expect("starting the thread that listens for other copies");
    Start::First(receiver)
}

/// The pipe of this name, if no other copy has it.
fn listen(name: &str) -> std::io::Result<OwnedHandle> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            4096,
            0,
            std::ptr::null(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn hand_over(name: &str, links: &[String]) -> std::io::Result<()> {
    // The user started this copy, so it is the one allowed to put a window in
    // front. That is passed on, or the other would only flash in the taskbar.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };

    // Busy for as long as it takes to read another copy's links.
    let mut tries = 0;
    let mut pipe = loop {
        match File::options().write(true).open(name) {
            Ok(pipe) => break pipe,
            Err(_) if tries < 40 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e),
        }
    };
    // A link is one line, so a line break inside one is not passed on.
    let mut text: String = links.iter().map(|link| link.replace(['\r', '\n'], "") + "\n").collect();
    text.push('\n');
    pipe.write_all(text.as_bytes())
}

/// The pipe the copy using `store` listens on, named by a hash of its path.
fn pipe_name(store: &Path) -> String {
    // The folder is resolved rather than the file, which is not there yet the
    // first time and has to come out the same the second.
    let folder = store.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let _ = std::fs::create_dir_all(folder);
    let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| PathBuf::from(folder));
    let path = folder.join(store.file_name().unwrap_or_default());
    // Upper and lower case are the same file here.
    let path = path.to_string_lossy().to_lowercase();
    format!(r"\\.\pipe\peakmail-{:016x}", fnv1a(path.as_bytes()))
}

/// FNV-1a: stable across Rust versions, unlike the standard library's hasher,
/// so two different builds of PeakMail agree on where to find each other.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(of: &str) -> String {
        format!(r"\\.\pipe\peakmail-test-{of}-{}", std::process::id())
    }

    #[test]
    fn a_second_copy_hands_its_links_to_the_first() {
        let pipe = name("handover");
        let Start::First(arrived) = claim_at(&pipe, &[]) else { panic!("the first copy was told to hand over") };

        let links = vec!["mailto:ana@example.com?subject=Hi".to_string(), "mailto:bo@example.com".to_string()];
        assert!(matches!(claim_at(&pipe, &links), Start::HandedOver));
        assert_eq!(smol::block_on(arrived.recv()).unwrap(), links);

        // Started again with nothing: an empty list, which means come forward.
        assert!(matches!(claim_at(&pipe, &[]), Start::HandedOver));
        assert_eq!(smol::block_on(arrived.recv()).unwrap(), Vec::<String>::new());

        // A different store is a different copy.
        assert!(matches!(claim_at(&name("other"), &[]), Start::First(_)));
    }

    #[test]
    fn several_copies_started_at_once_are_all_heard() {
        let pipe = name("crowd");
        let Start::First(arrived) = claim_at(&pipe, &[]) else { panic!("the first copy was told to hand over") };
        let copies: Vec<_> = (0..5)
            .map(|n| {
                let pipe = pipe.clone();
                std::thread::spawn(move || matches!(claim_at(&pipe, &[format!("mailto:{n}@example.com")]), Start::HandedOver))
            })
            .collect();
        for copy in copies {
            assert!(copy.join().unwrap());
        }
        let mut heard: Vec<String> = (0..5).flat_map(|_| smol::block_on(arrived.recv()).unwrap()).collect();
        heard.sort();
        assert_eq!(heard, (0..5).map(|n| format!("mailto:{n}@example.com")).collect::<Vec<_>>());
    }

    #[test]
    fn a_store_has_one_name_before_and_after_it_exists() {
        let dir = std::env::temp_dir().join(format!("peakmail-pipe-{}", std::process::id()));
        let store = dir.join("Mail.db");
        let before = pipe_name(&store);
        std::fs::write(&store, "").unwrap();
        assert_eq!(pipe_name(&store), before);
        assert_eq!(pipe_name(&dir.join("mail.DB")), before);
        assert_ne!(pipe_name(&dir.join("other.db")), before);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
