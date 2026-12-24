//! One PeakMail per mailbox, on the desktops that do not see to it themselves.
//!
//! The Mac starts an app once: opening it again, or clicking an email link
//! while it runs, is a message to the copy already running. Linux starts a
//! new process every time. Two copies on one mail store would each sync it,
//! and a link clicked in a browser would open a second mailbox to write one
//! message from.
//!
//! So the first copy listens on a socket, and any later one hands what it was
//! started with — links, or nothing, which means "come forward" — to the
//! first and exits before it has opened the store.
//!
//! One socket per store, so the demo and the real mailbox can be open side by
//! side, as they can on the Mac.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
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
    claim_at(&socket_path(store), links)
}

fn claim_at(path: &Path, links: &[String]) -> Start {
    let path = path.to_path_buf();

    // Somebody is listening: theirs, then.
    if let Ok(stream) = UnixStream::connect(&path) {
        match hand_over(stream, links) {
            Ok(()) => return Start::HandedOver,
            // Listening but not answering is a copy on its way out. Better
            // two copies for a moment than a click that does nothing.
            Err(e) => log::warn!("another PeakMail did not take the links: {e}"),
        }
    }

    // Nobody: whatever is at the path was left by a copy that has gone.
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => {
            // Not a reason to refuse to start: it only means the next copy
            // will not find this one.
            log::warn!("cannot listen at {}: {e}", path.display());
            let (_, nothing) = smol::channel::unbounded();
            return Start::First(nothing);
        }
    };

    let (sender, receiver) = smol::channel::unbounded();
    std::thread::Builder::new()
        .name("peakmail-instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let links: Vec<String> = BufReader::new(stream)
                    .lines()
                    .map_while(Result::ok)
                    .filter(|line| !line.is_empty())
                    .collect();
                if sender.send_blocking(links).is_err() {
                    break;
                }
            }
        })
        .expect("starting the thread that listens for other copies");
    Start::First(receiver)
}

fn hand_over(mut stream: UnixStream, links: &[String]) -> std::io::Result<()> {
    for link in links {
        // A link is one line, so a line break inside one is not passed on.
        writeln!(stream, "{}", link.replace(['\r', '\n'], ""))?;
    }
    stream.flush()
}

/// Where the copy using `store` listens.
///
/// In the runtime directory, which is private to this user and emptied at
/// log out, and named for the store by a hash of its path, which every
/// version of PeakMail works out the same way.
fn socket_path(store: &Path) -> PathBuf {
    // `--db mail.db` and `--db ~/.local/share/peakmail/mail.db` are one store.
    // A store that is not there yet has only the one name anyway.
    let store = std::fs::canonicalize(store).unwrap_or_else(|_| store.to_path_buf());
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| peakmail_core::paths::data_dir());
    dir.join(format!("peakmail-{:016x}.sock", fnv1a(store.as_os_str().as_encoded_bytes())))
}

/// FNV-1a: stable across Rust versions, unlike the standard library's hasher,
/// so two different builds of PeakMail agree on where to find each other.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of its own for each test, so they can run side by side.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peakmail-instance-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_second_copy_hands_its_links_to_the_first() {
        let dir = scratch("handover");
        let socket = dir.join("peakmail.sock");

        let Start::First(arrived) = claim_at(&socket, &[]) else { panic!("the first copy was told to hand over") };

        let links = vec!["mailto:ana@example.com?subject=Hi".to_string(), "mailto:bo@example.com".to_string()];
        assert!(matches!(claim_at(&socket, &links), Start::HandedOver));
        assert_eq!(smol::block_on(arrived.recv()).unwrap(), links);

        // Started again with nothing: an empty list, which means come forward.
        assert!(matches!(claim_at(&socket, &[]), Start::HandedOver));
        assert_eq!(smol::block_on(arrived.recv()).unwrap(), Vec::<String>::new());

        // A different store is a different copy.
        assert!(matches!(claim_at(&dir.join("other.sock"), &[]), Start::First(_)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_socket_left_behind_by_a_copy_that_has_gone_is_taken_over() {
        let dir = scratch("stale");
        let socket = dir.join("peakmail.sock");
        // What a copy that crashed leaves: the file, and nobody listening.
        drop(UnixListener::bind(&socket).unwrap());
        assert!(socket.exists());

        let Start::First(arrived) = claim_at(&socket, &[]) else { panic!("handed over to nobody") };
        assert!(matches!(claim_at(&socket, &["mailto:x@example.com".into()]), Start::HandedOver));
        assert_eq!(smol::block_on(arrived.recv()).unwrap(), ["mailto:x@example.com"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_store_has_its_own_socket() {
        assert_ne!(socket_path(Path::new("/a/mail.db")), socket_path(Path::new("/b/mail.db")));
        assert_eq!(socket_path(Path::new("/a/mail.db")), socket_path(Path::new("/a/mail.db")));
    }

    #[test]
    fn the_name_is_the_same_in_every_build() {
        // FNV-1a's published test vector, so a change of hash is caught here
        // rather than by two copies that cannot find each other.
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
