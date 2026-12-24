//! Folder names as IMAP spells them.
//!
//! IMAP is older than UTF-8, so a server sends a folder name in a form of
//! UTF-7 of its own (RFC 3501, section 5.1.3): printable ASCII stands for
//! itself, `&` is written `&-`, and anything else is UTF-16 in base64 between
//! `&` and `-`. Gmail's spam folder in Vietnamese arrives as
//! `[Gmail]/Th&AbA- r&AOE-c`.
//!
//! That spelling is the folder's identity: it is what is stored and what every
//! command is sent with. These two turn it into something to read, and turn
//! something typed into it.

/// Base64 with `,` for `/`, which is a separator in folder paths.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

/// A server's folder name or path, as a person would write it.
///
/// One that is not in the encoding comes back as it is: some servers send
/// plain UTF-8, or a bare `&`, and a name shown raw beats one shown wrong.
pub fn decode(name: &str) -> String {
    try_decode(name).unwrap_or_else(|| name.to_owned())
}

fn try_decode(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after.find('-')?;
        match &after[..end] {
            "" => out.push('&'),
            encoded => out.push_str(&decode_run(encoded)?),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// What is between one `&` and its `-`.
fn decode_run(encoded: &str) -> Option<String> {
    let mut units = Vec::new();
    let (mut bits, mut held) = (0u32, 0u32);
    for byte in encoded.bytes() {
        let value = ALPHABET.iter().position(|b| *b == byte)? as u32;
        bits = (bits << 6) | value;
        held += 6;
        if held >= 16 {
            held -= 16;
            units.push((bits >> held) as u16);
            bits &= (1 << held) - 1;
        }
    }
    // What is left over is padding, which is less than a character's worth
    // and all zeros.
    if held >= 6 || bits != 0 {
        return None;
    }
    String::from_utf16(&units).ok()
}

/// A folder name or path somebody typed, as a server wants it.
pub fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut run: Vec<u16> = Vec::new();
    for c in name.chars() {
        if matches!(c, ' '..='~') {
            encode_run(&mut run, &mut out);
            out.push(c);
            if c == '&' {
                out.push('-');
            }
        } else {
            run.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        }
    }
    encode_run(&mut run, &mut out);
    out
}

fn encode_run(run: &mut Vec<u16>, out: &mut String) {
    if run.is_empty() {
        return;
    }
    out.push('&');
    let (mut bits, mut held) = (0u32, 0u32);
    for unit in run.drain(..) {
        bits = (bits << 16) | u32::from(unit);
        held += 16;
        while held >= 6 {
            held -= 6;
            out.push(ALPHABET[(bits >> held) as usize & 63] as char);
            bits &= (1 << held) - 1;
        }
    }
    if held > 0 {
        out.push(ALPHABET[(bits << (6 - held)) as usize & 63] as char);
    }
    out.push('-');
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gmail's own folders in Vietnamese, as its server sends them.
    const GMAIL: [(&str, &str); 7] = [
        ("[Gmail]/C&APM- g&Hq8-n d&HqU-u sao", "[Gmail]/Có gắn dấu sao"),
        ("[Gmail]/Quan tr&Hs0-ng", "[Gmail]/Quan trọng"),
        ("[Gmail]/T&HqU-t c&HqM- th&AbA-", "[Gmail]/Tất cả thư"),
        ("[Gmail]/Th&AbA- &AREA4w- g&Hu0-i", "[Gmail]/Thư đã gửi"),
        ("[Gmail]/Th&AbA- nha&AwE-p", "[Gmail]/Thư nha\u{301}p"),
        ("[Gmail]/Th&AbA- r&AOE-c", "[Gmail]/Thư rác"),
        ("[Gmail]/Th&APk-ng r&AOE-c", "[Gmail]/Thùng rác"),
    ];

    #[test]
    fn gmails_vietnamese_folders_read_as_vietnamese() {
        for (wire, read) in GMAIL {
            assert_eq!(decode(wire), read);
            assert_eq!(encode(read), wire, "what is typed must name the same folder");
        }
    }

    #[test]
    fn the_rfcs_own_example_goes_both_ways() {
        let (wire, read) = ("~peter/mail/&U,BTFw-/&ZeVnLIqe-", "~peter/mail/台北/日本語");
        assert_eq!(decode(wire), read);
        assert_eq!(encode(read), wire);
    }

    #[test]
    fn an_ampersand_is_escaped_and_a_plain_name_is_untouched() {
        assert_eq!(encode("R&D"), "R&-D");
        assert_eq!(decode("R&-D"), "R&D");
        assert_eq!(decode("INBOX.Lists"), "INBOX.Lists");
        assert_eq!(encode("INBOX/Lists"), "INBOX/Lists");
    }

    #[test]
    fn a_character_outside_the_first_plane_survives() {
        for name in ["\u{1f4ec}", "a\u{1f4ec}b", "\u{1f4ec}\u{e9}"] {
            assert_eq!(decode(&encode(name)), name);
        }
    }

    #[test]
    fn what_is_not_in_the_encoding_is_shown_as_it_came() {
        // A bare ampersand, base64 that is not, half a character, and UTF-8.
        for name in ["R&D", "R&D - old", "a&!!-b", "a&AB-b", "Thư rác"] {
            assert_eq!(decode(name), name);
        }
    }
}
