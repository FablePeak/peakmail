//! The interface's two languages, English and Vietnamese.
//!
//! The English wording is the key: a call site reads as what it says, and
//! [`vi`] holds what each of those says in Vietnamese. A test reads every
//! source file for [`tr`], [`trf`] and [`trn`] calls and fails on a key with
//! no translation, or one whose placeholders do not match.
//!
//! Only the interface is translated. Mail, addresses, folder names a server
//! or its owner chose, extension text, log lines and what is quoted into sent
//! mail stay as they are.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

mod vi;

/// What the Language setting can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    /// Whatever the system's display language is, English when it is neither.
    #[default]
    System,
    En,
    Vi,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::System, Language::En, Language::Vi];

    pub fn is_system(&self) -> bool {
        *self == Language::System
    }

    /// Its name in the picker. A language names itself.
    pub fn name(self) -> &'static str {
        match self {
            Language::System => tr("System default"),
            Language::En => "English",
            Language::Vi => "Ti\u{1ebf}ng Vi\u{1ec7}t",
        }
    }
}

static VIETNAMESE: AtomicU8 = AtomicU8::new(0);

/// Puts a setting into effect. Views drawn after this say it in the new
/// language.
pub fn set_language(language: Language) {
    let vietnamese = match language {
        Language::System => system_is_vietnamese(),
        Language::En => false,
        Language::Vi => true,
    };
    VIETNAMESE.store(vietnamese.into(), Ordering::Relaxed);
}

/// A lower-case Vietnamese letter without its marks, for matching what is
/// typed without them.
pub fn unaccented(c: char) -> char {
    const MARKED: [(&str, char); 7] = [
        ("\u{e0}\u{e1}\u{1ea1}\u{1ea3}\u{e3}\u{e2}\u{1ea7}\u{1ea5}\u{1ead}\u{1ea9}\u{1eab}\u{103}\u{1eb1}\u{1eaf}\u{1eb7}\u{1eb3}\u{1eb5}", 'a'),
        ("\u{e8}\u{e9}\u{1eb9}\u{1ebb}\u{1ebd}\u{ea}\u{1ec1}\u{1ebf}\u{1ec7}\u{1ec3}\u{1ec5}", 'e'),
        ("\u{ec}\u{ed}\u{1ecb}\u{1ec9}\u{129}", 'i'),
        ("\u{f2}\u{f3}\u{1ecd}\u{1ecf}\u{f5}\u{f4}\u{1ed3}\u{1ed1}\u{1ed9}\u{1ed5}\u{1ed7}\u{1a1}\u{1edd}\u{1edb}\u{1ee3}\u{1edf}\u{1ee1}", 'o'),
        ("\u{f9}\u{fa}\u{1ee5}\u{1ee7}\u{169}\u{1b0}\u{1eeb}\u{1ee9}\u{1ef1}\u{1eed}\u{1eef}", 'u'),
        ("\u{1ef3}\u{fd}\u{1ef5}\u{1ef7}\u{1ef9}", 'y'),
        ("\u{111}", 'd'),
    ];
    MARKED.iter().find(|(set, _)| set.contains(c)).map_or(c, |(_, plain)| *plain)
}

pub fn is_vietnamese() -> bool {
    VIETNAMESE.load(Ordering::Relaxed) != 0
}

#[cfg(windows)]
fn system_is_vietnamese() -> bool {
    // The low ten bits of a language identifier are the language; 0x2A is
    // Vietnamese.
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    id & 0x3ff == 0x2a
}

#[cfg(not(windows))]
fn system_is_vietnamese() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
        .is_some_and(|locale| locale.starts_with("vi"))
}

fn table() -> &'static HashMap<&'static str, &'static str> {
    static TABLE: OnceLock<HashMap<&str, &str>> = OnceLock::new();
    TABLE.get_or_init(|| vi::VIETNAMESE.iter().copied().collect())
}

/// `english` in the language in force.
pub fn tr(english: &'static str) -> &'static str {
    if is_vietnamese() {
        table().get(english).copied().unwrap_or(english)
    } else {
        english
    }
}

/// [`tr`] with its `{name}` placeholders filled in.
pub fn trf(english: &'static str, values: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut out = tr(english).to_owned();
    for (name, value) in values {
        out = out.replace(&format!("{{{name}}}"), &value.to_string());
    }
    out
}

/// [`tr`] for wording that arrives as a `String` from another crate. What is
/// not in the table is returned as it came.
pub fn translated(english: &str) -> String {
    if is_vietnamese()
        && let Some(vietnamese) = table().get(english)
    {
        return (*vietnamese).to_owned();
    }
    english.to_owned()
}

/// A count and its noun: `one` for one, `many` otherwise, `{n}` filled in.
/// Vietnamese has one form, which both keys translate to.
pub fn trn(n: usize, one: &'static str, many: &'static str) -> String {
    let template = if n == 1 { one } else { many };
    tr(template).replace("{n}", &grouped(n))
}

/// A count with its thousands separated as the language writes them.
pub fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let separator = if is_vietnamese() { '.' } else { ',' };
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashSet};

    /// Every key asked for in the app's sources.
    fn keys_in_use() -> BTreeSet<String> {
        fn visit(dir: &std::path::Path, keys: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if !path.ends_with("i18n") {
                        visit(&path, keys);
                    }
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("i18n.rs") {
                    scan(&std::fs::read_to_string(&path).unwrap(), keys);
                }
            }
        }
        let mut keys = BTreeSet::new();
        visit(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")), &mut keys);
        keys
    }

    /// The string literals `tr(`, `trf(` and `trn(` are given.
    fn scan(source: &str, keys: &mut BTreeSet<String>) {
        for (call, literals) in
            [("tr(", 1), ("trf(", 1), ("trn(", 2), ("cmd(", 1), ("action(", 1)] {
            let mut rest = source;
            while let Some(at) = rest.find(call) {
                let before = rest[..at].chars().next_back();
                rest = &rest[at + call.len()..];
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                // `trn`'s first argument is the count.
                let mut body = rest;
                if literals == 2 {
                    let mut depth = 0i32;
                    let Some(comma) = body.char_indices().find_map(|(i, c)| {
                        match c {
                            '(' | '[' => depth += 1,
                            ')' | ']' => depth -= 1,
                            ',' if depth == 0 => return Some(i),
                            _ => {}
                        }
                        None
                    }) else {
                        continue;
                    };
                    body = &body[comma + 1..];
                }
                for _ in 0..literals {
                    body = body.trim_start().trim_start_matches(',').trim_start();
                    let Some((literal, after)) = literal(body) else { break };
                    keys.insert(literal);
                    body = after;
                }
            }
        }
    }

    /// The value of the Rust string literal `source` starts with.
    fn literal(source: &str) -> Option<(String, &str)> {
        let mut chars = source.strip_prefix('"')?.char_indices().peekable();
        let mut out = String::new();
        while let Some((at, c)) = chars.next() {
            match c {
                '"' => return Some((out, &source[at + 2..])),
                '\\' => match chars.next()?.1 {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'u' => {
                        chars.next();
                        let mut hex = String::new();
                        for (_, h) in chars.by_ref() {
                            if h == '}' {
                                break;
                            }
                            hex.push(h);
                        }
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    '\n' | '\r' => {
                        while chars.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                            chars.next();
                        }
                    }
                    other => out.push(other),
                },
                other => out.push(other),
            }
        }
        None
    }

    fn placeholders(text: &str) -> BTreeSet<String> {
        text.split('{')
            .skip(1)
            .filter_map(|part| part.split_once('}').map(|(name, _)| name.to_owned()))
            .collect()
    }

    #[test]
    fn every_key_the_app_uses_has_a_vietnamese_wording() {
        let table: HashSet<&str> = vi::VIETNAMESE.iter().map(|(en, _)| *en).collect();
        let keys = keys_in_use();
        assert!(keys.len() > 300, "the scan found only {} keys", keys.len());
        let missing: Vec<&String> = keys.iter().filter(|k| !table.contains(k.as_str())).collect();
        assert!(missing.is_empty(), "{} keys without Vietnamese: {missing:#?}", missing.len());
    }

    #[test]
    fn both_languages_carry_the_same_placeholders() {
        for (en, vi) in vi::VIETNAMESE {
            assert!(!vi.trim().is_empty(), "{en:?} has an empty translation");
            assert_eq!(placeholders(en), placeholders(vi), "{en:?} / {vi:?}");
        }
    }

    #[test]
    fn no_key_is_translated_twice() {
        let mut seen = HashSet::new();
        for (en, _) in vi::VIETNAMESE {
            assert!(seen.insert(*en), "{en:?} is listed twice");
        }
    }

    #[test]
    fn counts_are_grouped_and_filled_in() {
        set_language(Language::En);
        assert_eq!(trn(1, "{n} message", "{n} messages"), "1 message");
        assert_eq!(trn(12_000, "{n} message", "{n} messages"), "12,000 messages");
    }

    #[test]
    fn a_settings_value_round_trips() {
        #[derive(Serialize, Deserialize)]
        struct Wrapper {
            #[serde(default)]
            language: Language,
        }
        for language in Language::ALL {
            let text = toml::to_string(&Wrapper { language }).unwrap();
            assert_eq!(toml::from_str::<Wrapper>(&text).unwrap().language, language, "{text}");
        }
        assert_eq!(toml::from_str::<Wrapper>("").unwrap().language, Language::System);
    }
}
