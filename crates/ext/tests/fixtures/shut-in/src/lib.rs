//! An extension that tries to get out.
//!
//! Files and sockets are in the standard library, so an author, or a crate
//! they use, may well reach for them. The host has none to give. What it owes
//! is an error the extension can handle and carry on from, and that is what
//! this one reports.

use std::{
    collections::HashMap,
    io::Write as _,
    net::{TcpStream, ToSocketAddrs as _, UdpSocket},
    time::{Instant, SystemTime},
};

use peakmail_extension::{CommandContext, Effect, Extension, export_extension};

struct ShutIn;

impl Extension for ShutIn {
    fn run_command(_id: String, _context: CommandContext) -> Vec<Effect> {
        let said = |what: &str, came: String| Effect::Status(format!("{what}: {came}"));
        let kind = |error: std::io::Error| format!("{:?}", error.kind());

        // What does work: the clocks, the random seed of a map, and writing
        // to an output nobody reads.
        let started = Instant::now();
        let map: HashMap<&str, i32> = [("a", 1), ("b", 2)].into();
        let wrote = writeln!(std::io::stdout(), "hello").is_ok();
        let works = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).is_ok_and(|t| t.as_secs() > 0)
            && started.elapsed().as_secs() < 60
            && map["b"] == 2
            && wrote
            && std::env::vars().next().is_none();

        vec![
            said("the rest", works.to_string()),
            said("read", std::fs::read("/etc/passwd").map_or_else(kind, |_| "read it".into())),
            said("write", std::fs::write("out.txt", "x").map_or_else(kind, |_| "wrote it".into())),
            said("list", std::fs::read_dir("/").map_or_else(kind, |_| "listed it".into())),
            said("tcp", TcpStream::connect("127.0.0.1:80").map_or_else(kind, |_| "connected".into())),
            said("udp", UdpSocket::bind("127.0.0.1:0").map_or_else(kind, |_| "bound".into())),
            said("name", "example.com:80".to_socket_addrs().map_or_else(|_| "refused".into(), |_| "found".into())),
        ]
    }
}

export_extension!(ShutIn);
