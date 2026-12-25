//! Where a sender's logo may be had.
//!
//! A company says where its logo is in the domain name system (BIMI), and that
//! is asked first. Most have not, and their website has an icon.
//!
//! Asked for the organisation's domain and never for a longer one. A sender
//! could write from a domain made up for one reader, and a question about it
//! would say that their mail arrived.
//!
//! Only for a domain that has forged mail in its name turned away (DMARC, with
//! a policy that is enforced): anyone else's logo beside a name would vouch for
//! what nobody checked.

use anyhow::{Result, bail};

use crate::stream::{CONNECT_TIMEOUT, within};

/// Second-level names that are part of the suffix in `example.co.uk`.
const SECOND_LEVEL: [&str; 8] = ["com", "co", "net", "org", "edu", "gov", "ac", "or"];

/// The domain an organisation registered, out of one that it sends from.
///
/// `None` for what is not a domain name, which also keeps the answer fit to be
/// the name of a file.
pub fn organisation(domain: &str) -> Option<String> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = domain.split('.').collect();
    let fits = |label: &&str| {
        !label.is_empty()
            && label.len() < 64
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let last = labels.last()?;
    // Not an address in numbers.
    if labels.len() < 2 || !labels.iter().all(fits) || last.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let second = labels[labels.len() - 2];
    let keep = if last.len() == 2 && SECOND_LEVEL.contains(&second) { 3 } else { 2 };
    // `co.uk` alone is nobody.
    (labels.len() >= keep).then(|| labels[labels.len() - keep..].join("."))
}

/// Where to look for a logo.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Places {
    /// Where the organisation says that it is.
    pub published: Option<String>,
    /// Where a website may have an icon, best first. Many of these are nothing.
    pub site: Vec<String>,
}

/// Where to look for the logo of `organisation`: nowhere for one whose mail
/// anybody can forge.
///
/// An error means that the question was not answered, and may be asked again.
pub async fn places(organisation: &str) -> Result<Places> {
    if !is_enforced(&txt(&format!("_dmarc.{organisation}")).await?) {
        return Ok(Places::default());
    }
    let published = published(&txt(&format!("default._bimi.{organisation}")).await?);
    let site = ["apple-touch-icon.png", "favicon.ico"].into_iter().flat_map(|file| {
        [format!("https://{organisation}/{file}"), format!("https://www.{organisation}/{file}")]
    });
    Ok(Places { published, site: site.collect() })
}

/// The value of `name` in a record of the form `v=X; name=value`.
fn field<'a>(record: &'a str, name: &str) -> Option<&'a str> {
    record.split(';').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn is_enforced(records: &[String]) -> bool {
    records
        .iter()
        .find(|record| field(record, "v").is_some_and(|v| v.eq_ignore_ascii_case("DMARC1")))
        .and_then(|record| field(record, "p"))
        .is_some_and(|p| p.eq_ignore_ascii_case("reject") || p.eq_ignore_ascii_case("quarantine"))
}

fn published(records: &[String]) -> Option<String> {
    let record = records
        .iter()
        .find(|record| field(record, "v").is_some_and(|v| v.eq_ignore_ascii_case("BIMI1")))?;
    let address = field(record, "l")?;
    let url = crate::http::Url::parse(address).ok()?;
    // A name on the internet, and not a machine on this network.
    (url.secure && organisation(&url.host).is_some()).then(|| address.to_string())
}

/// The text records of a name. None is an answer; no answer is an error.
async fn txt(name: &str) -> Result<Vec<String>> {
    let asked = name.to_string();
    within(CONNECT_TIMEOUT, name, smol::unblock(move || system::txt(&asked))).await
}

#[cfg(windows)]
mod system {
    use super::*;
    use windows_sys::Win32::Foundation::{DNS_ERROR_RCODE_NAME_ERROR, DNS_INFO_NO_RECORDS};
    use windows_sys::Win32::NetworkManagement::Dns::{
        DNS_QUERY_STANDARD, DNS_RECORDA, DNS_RECORDW, DNS_TYPE_TEXT, DnsFree, DnsFreeRecordList,
        DnsQuery_W,
    };

    pub fn txt(name: &str) -> Result<Vec<String>> {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut first: *mut DNS_RECORDA = std::ptr::null_mut();
        // SAFETY: `wide` ends in a zero and outlives the call, `first` is where
        // the answer is put, and the two others may be null.
        let status = unsafe {
            DnsQuery_W(
                wide.as_ptr(),
                DNS_TYPE_TEXT,
                DNS_QUERY_STANDARD,
                std::ptr::null_mut(),
                &mut first,
                std::ptr::null_mut(),
            )
        };
        match status {
            0 => {}
            DNS_ERROR_RCODE_NAME_ERROR => return Ok(Vec::new()),
            none if none == DNS_INFO_NO_RECORDS as u32 => return Ok(Vec::new()),
            other => bail!("looking up {name} failed with {other}"),
        }

        let mut found = Vec::new();
        // The `W` call answers with the wide form of the record.
        let mut record = first.cast::<DNS_RECORDW>();
        // SAFETY: a list the system made, whose last record points to nothing;
        // a text record holds as many strings as it says, each ending in zero.
        unsafe {
            while let Some(this) = record.as_ref() {
                if this.wType == DNS_TYPE_TEXT {
                    let text = &raw const this.Data.TXT;
                    let strings = (&raw const (*text).pStringArray).cast::<*const u16>();
                    let mut whole = String::new();
                    for at in 0..(*text).dwStringCount as usize {
                        let start = strings.add(at).read();
                        if start.is_null() {
                            continue;
                        }
                        let length = (0..).take_while(|&n| *start.add(n) != 0).count();
                        whole.push_str(&String::from_utf16_lossy(std::slice::from_raw_parts(start, length)));
                    }
                    found.push(whole);
                }
                record = this.pNext;
            }
            DnsFree(first.cast(), DnsFreeRecordList);
        }
        Ok(found)
    }
}

#[cfg(not(windows))]
mod system {
    use std::net::{IpAddr, Ipv4Addr, UdpSocket};
    use std::time::{Duration, SystemTime};

    use anyhow::Context;

    use super::*;

    /// Asks the first name server the system uses.
    pub fn txt(name: &str) -> Result<Vec<String>> {
        let server = std::fs::read_to_string("/etc/resolv.conf")
            .ok()
            .and_then(|text| {
                text.lines().find_map(|line| {
                    line.trim().strip_prefix("nameserver")?.trim().parse::<IpAddr>().ok()
                })
            })
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let from: IpAddr = if server.is_ipv4() { [0, 0, 0, 0].into() } else { [0u16; 8].into() };
        let socket = UdpSocket::bind((from, 0))?;
        socket.connect((server, 53))?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;

        let id = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| (since.subsec_nanos() >> 4) as u16);
        socket.send(&message::question(id, name))?;
        let mut answer = [0u8; 4096];
        loop {
            let length = socket.recv(&mut answer)?;
            if answer[..length].starts_with(&id.to_be_bytes()) {
                return message::texts(&answer[..length]).context("unreadable answer about a name")?;
            }
        }
    }
}

/// Questions to a name server, and what it answers. Windows does this itself.
#[cfg(any(test, not(windows)))]
mod message {
    use super::*;

    const TEXT: u16 = 16;

    pub fn question(id: u16, name: &str) -> Vec<u8> {
        let mut out = id.to_be_bytes().to_vec();
        // Recursion wanted; one question, and one record beside it.
        out.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 1]);
        for label in name.split('.') {
            out.push(label.len() as u8);
            out.extend(label.as_bytes());
        }
        out.push(0);
        out.extend([0, TEXT as u8, 0, 1]);
        // EDNS: answers of up to 4096 bytes, as text records may need.
        out.extend([0, 0, 41, 0x10, 0, 0, 0, 0, 0, 0, 0]);
        out
    }

    /// Where a name that starts at `at` ends.
    fn past_name(bytes: &[u8], mut at: usize) -> Option<usize> {
        loop {
            match *bytes.get(at)? {
                0 => return Some(at + 1),
                n if n & 0xc0 == 0xc0 => return Some(at + 2),
                n => at += 1 + usize::from(n),
            }
        }
    }

    /// `None` if it cannot be read, and an error if the server had no answer.
    pub fn texts(bytes: &[u8]) -> Option<Result<Vec<String>>> {
        let number = |at: usize| Some(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]));
        match *bytes.get(3)? & 0x0f {
            0 => {}
            3 => return Some(Ok(Vec::new())),
            code => return Some(Err(anyhow::anyhow!("the name server answered with error {code}"))),
        }
        let mut at = 12;
        for _ in 0..number(4)? {
            at = past_name(bytes, at)? + 4;
        }
        let mut found = Vec::new();
        for _ in 0..number(6)? {
            at = past_name(bytes, at)?;
            let (kind, length) = (number(at)?, usize::from(number(at + 8)?));
            let mut data = bytes.get(at + 10..at + 10 + length)?;
            at += 10 + length;
            if kind != TEXT {
                continue;
            }
            let mut whole = Vec::new();
            while let Some((&n, rest)) = data.split_first() {
                whole.extend_from_slice(rest.get(..usize::from(n))?);
                data = &rest[usize::from(n)..];
            }
            found.push(String::from_utf8_lossy(&whole).into_owned());
        }
        Some(Ok(found))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_organisation_is_asked_about() {
        let is = |domain: &str| organisation(domain);
        assert_eq!(is("email.openai.com").as_deref(), Some("openai.com"));
        assert_eq!(is("News.Example.com.vn").as_deref(), Some("example.com.vn"));
        assert_eq!(is("reader-4711.track.example.net").as_deref(), Some("example.net"));
        assert_eq!(is("com.vn"), None);
        assert_eq!(is("localhost"), None);
        assert_eq!(is("192.168.1.10"), None);
        assert_eq!(is("..\\..\\evil.com"), None, "it becomes the name of a file");
        assert_eq!(is(""), None);
    }

    #[test]
    fn a_domain_anyone_can_forge_gets_no_logo() {
        let says = |record: &str| is_enforced(&[record.to_string()]);
        assert!(says("v=DMARC1; p=reject; rua=mailto:a@example.com"));
        assert!(says("v=DMARC1;p=Quarantine"));
        assert!(!says("v=DMARC1; p=none; sp=reject"));
        assert!(!says("v=spf1 p=reject"));
        assert!(!is_enforced(&[]));
    }

    #[test]
    fn a_published_logo_is_on_the_internet_and_over_https() {
        let at = |record: &str| published(&[record.to_string()]);
        assert_eq!(
            at("v=BIMI1; l=https://cdn.example.com/a/logo.svg; a=").as_deref(),
            Some("https://cdn.example.com/a/logo.svg")
        );
        assert_eq!(at("v=BIMI1; l=; a="), None, "which is how one declines");
        assert_eq!(at("v=BIMI1; l=http://example.com/logo.svg"), None);
        assert_eq!(at("v=BIMI1; l=https://192.168.0.1/logo.svg"), None);
        assert_eq!(at("v=BIMI1; l=https://router/logo.svg"), None);
    }

    #[test]
    fn a_name_servers_answer_is_read_whole() {
        let asked = message::question(7, "default._bimi.example.com");
        assert_eq!(&asked[..12], &[0, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 1]);

        // The question again, then an alias, then a record in two strings.
        let mut answer = asked[..asked.len() - 11].to_vec();
        answer[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, 2, 0, 0, 0, 0]);
        answer.extend([0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 9, 0, 2, 0xc0, 12]);
        answer.extend([0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 9, 0, 9, 4]);
        answer.extend(b"v=BI");
        answer.push(3);
        answer.extend(b"MI1");
        assert_eq!(message::texts(&answer).unwrap().unwrap(), ["v=BIMI1"]);

        assert!(message::texts(&answer[..answer.len() - 2]).is_none(), "cut short");
        answer[3] = 0x83;
        assert!(message::texts(&answer).unwrap().unwrap().is_empty(), "no such name");
        answer[3] = 0x82;
        assert!(message::texts(&answer).unwrap().is_err(), "and one that could not say");
    }
}
