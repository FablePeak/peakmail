//! The search box, parsed.
//!
//! People type prose, and occasionally they type an operator. The rule that
//! governs everything here is that **nothing typed into the box is an error**:
//! an unbalanced quote, a stray colon, a date that is not a date — all of it
//! has to come back as a search that runs, because a mail client that refuses
//! to search while you are still typing is a mail client you stop typing into.
//!
//! So an operator this file does not recognise is not rejected; it falls
//! through and becomes ordinary search text. `chore:` searches for "chore".

use std::ops::Range;
use std::sync::OnceLock;

use peakmail_core::{Flags, MailboxRole, civil_from_unix, unix_from_civil};
use rusqlite::{Connection, functions::FunctionFlags, types::Value};

/// A parsed search box: the free text, and everything used to narrow it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Search {
    /// Everything that was not an operator, for the full-text index.
    pub text: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub subject: Vec<String>,
    /// `in:` — matched against a mailbox's name, its server path and what it
    /// is for.
    pub folder: Vec<String>,
    pub has_attachment: bool,
    /// `is:read` / `is:unread`.
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
    /// Unix seconds. `after:` is inclusive of the day named, `before:` is not.
    /// `on:` is both, around the day, month or year it names.
    pub after: Option<i64>,
    pub before: Option<i64>,
}

/// The operators, and what they are called in the search box.
///
/// Listed here rather than only in the parser so the UI can show them without
/// a second copy of the truth.
pub const OPERATORS: &[(&str, &str)] = &[
    ("from:", "sender name or address"),
    ("to:", "recipient, including Cc"),
    ("subject:", "words in the subject"),
    ("in:", "folder name"),
    ("has:attachment", "carries a file"),
    ("is:unread", "also is:read"),
    ("is:flagged", "also is:unflagged"),
    ("on:", "31/01/2026, or today"),
    ("after:", "31/01/2026, or 7d"),
    ("before:", "31/01/2026, or 7d"),
];

/// What the folders with a purpose go by, folded: a server names them in the
/// account's language, so that Gmail's Sent is "Thư đã gửi", and the sidebar
/// in the reader's.
fn called(role: MailboxRole) -> &'static [&'static str] {
    match role {
        MailboxRole::Inbox => &["inbox", "hop thu den"],
        MailboxRole::Sent => &["sent", "da gui", "thu da gui", "cac muc da gui"],
        MailboxRole::Drafts => &["drafts", "nhap", "thu nhap"],
        MailboxRole::Archive => &["archive", "all mail", "luu tru", "tat ca thu"],
        MailboxRole::Trash => &["trash", "deleted", "bin", "thung rac", "da xoa", "cac muc da xoa"],
        MailboxRole::Junk => &["junk", "spam", "thu rac"],
        MailboxRole::Other => &[],
    }
}

/// How far the reader's clock is from UTC at a moment, in seconds east.
static LOCAL: OnceLock<fn(i64) -> i64> = OnceLock::new();

/// Has the days of a search begin at the reader's midnight. Until it is called
/// they begin at UTC's, which in Vietnam is seven in the morning.
pub fn use_local_time(offset: fn(i64) -> i64) {
    LOCAL.set(offset).ok();
}

fn local_offset(ts: i64) -> i64 {
    LOCAL.get().map_or(0, |offset| offset(ts))
}

/// A search box without the dates in it, the rest as it was typed.
pub fn without_dates(input: &str, now: i64) -> String {
    let dated = |token: &&str| {
        let token = token.replace('"', "");
        split_operator(&token)
            .is_some_and(|(key, value)| DATE_KEYS.contains(&key.to_ascii_lowercase().as_str()) && parse_date(value, now).is_some())
    };
    raw_tokens(input).into_iter().filter(|token| !dated(token)).collect::<Vec<_>>().join(" ")
}

const DATE_KEYS: [&str; 5] = ["on", "after", "since", "before", "until"];

impl Search {
    /// Parses a search box. `now` is unix seconds, for the relative dates.
    pub fn parse(input: &str, now: i64) -> Self {
        let mut search = Search::default();
        let mut text: Vec<String> = Vec::new();

        for token in tokens(input) {
            match split_operator(&token) {
                Some((key, value)) => {
                    if !search.apply(&key.to_ascii_lowercase(), value, now) {
                        // Not an operator after all. The whole token goes back
                        // into the text so that typing a URL, or a time like
                        // `10:30`, searches for what was typed.
                        text.push(token.clone());
                    }
                }
                None => text.push(token.clone()),
            }
        }

        search.text = text.join(" ");
        search
    }

    /// Applies one operator. Returns whether it was one.
    fn apply(&mut self, key: &str, value: &str, now: i64) -> bool {
        if value.is_empty() {
            return false;
        }

        match key {
            "from" => self.from.push(value.to_string()),
            "to" => self.to.push(value.to_string()),
            "subject" => self.subject.push(value.to_string()),
            "in" | "folder" => self.folder.push(value.to_string()),
            "has" => match value.to_ascii_lowercase().as_str() {
                "attachment" | "attachments" | "file" | "files" => self.has_attachment = true,
                _ => return false,
            },
            "is" => match value.to_ascii_lowercase().as_str() {
                "unread" | "new" => self.seen = Some(false),
                "read" => self.seen = Some(true),
                "flagged" | "starred" => self.flagged = Some(true),
                "unflagged" | "unstarred" => self.flagged = Some(false),
                _ => return false,
            },
            "after" | "since" => match parse_date(value, now) {
                Some(days) => self.after = Some(days.start),
                None => return false,
            },
            "before" | "until" => match parse_date(value, now) {
                Some(days) => self.before = Some(days.start),
                None => return false,
            },
            "on" => match parse_date(value, now) {
                Some(days) => (self.after, self.before) = (Some(days.start), Some(days.end)),
                None => return false,
            },
            _ => return false,
        }
        true
    }

    /// Whether this narrows anything at all.
    pub fn is_empty(&self) -> bool {
        *self == Search::default()
    }

    /// The FTS5 query for the words, wherever they were asked for, if there
    /// are any.
    ///
    /// `from:` and `subject:` go to the index too, narrowed to its column:
    /// answered from the table, they read every message there is. A sender is
    /// indexed by name and address together, so `from:ana` finds Ana Ruiz
    /// whether you remember her name or her address.
    pub fn fts(&self) -> Option<String> {
        let mut parts = Vec::new();
        for (column, values) in [("sender", &self.from), ("subject", &self.subject)] {
            let words = values.iter().map(|value| to_fts_query(value)).filter(|words| !words.is_empty());
            parts.extend(words.map(|words| format!("{{{column}}} : ({words})")));
        }
        parts.extend(Some(to_fts_query(&self.text)).filter(|words| !words.is_empty()));
        (!parts.is_empty()).then(|| parts.join(" AND "))
    }

    /// The words to mark in the messages this finds. None where there are none.
    pub fn marks(&self) -> Option<Marks> {
        let phrases = |values: &[String]| -> Vec<Phrase> {
            values.iter().flat_map(|value| value.split_whitespace()).map(phrase).filter(|p| !p.is_empty()).collect()
        };
        let marks = Marks {
            anywhere: phrases(std::slice::from_ref(&self.text)),
            sender: phrases(&self.from),
            subject: phrases(&self.subject),
        };
        (marks != Marks::default()).then_some(marks)
    }

    /// Whether a folder, by its name, server path and what it is for, is one
    /// `in:` asked for. Compared as shown, which is what gets typed.
    pub fn covers_folder(&self, name: &str, path: &str, role: MailboxRole) -> bool {
        use peakmail_core::folder_name::decode;
        let (name, path) = (fold(&decode(name)), fold(&decode(path)));
        self.folder.iter().map(|asked| fold(asked)).all(|asked| {
            name.contains(&asked) || path.contains(&asked) || called(role).iter().any(|name| name.starts_with(&asked))
        })
    }

    /// The `AND …` clauses the other operators add, pushing their values onto
    /// `params` in the order the placeholders appear.
    pub fn clauses(&self, params: &mut Vec<Value>) -> String {
        let mut sql = String::new();

        for name in &self.to {
            sql.push_str(
                " AND (folded(m.to_addrs) LIKE ? ESCAPE '\\' OR folded(m.cc_addrs) LIKE ? ESCAPE '\\')",
            );
            params.push(like(name).into());
            params.push(like(name).into());
        }

        if self.has_attachment {
            sql.push_str(
                " AND +m.id IN (SELECT id FROM messages INDEXED BY idx_messages_attachments
                     WHERE has_attachments != 0)",
            );
        }
        match self.seen {
            Some(true) => sql.push_str(&format!(" AND m.flags & {} != 0", Flags::SEEN)),
            Some(false) => sql.push_str(&format!(" AND m.flags & {} = 0", Flags::SEEN)),
            None => {}
        }
        match self.flagged {
            // Few messages are, so they are listed from the index over flags
            // rather than looked for in every row.
            Some(true) => sql.push_str(&format!(
                " AND +m.id IN (SELECT id FROM messages INDEXED BY idx_messages_mailbox_flags
                     WHERE flags & {} != 0)",
                Flags::FLAGGED
            )),
            Some(false) => sql.push_str(&format!(" AND m.flags & {} = 0", Flags::FLAGGED)),
            None => {}
        }

        if let Some(after) = self.after {
            sql.push_str(" AND m.date_ts >= ?");
            params.push(after.into());
        }
        if let Some(before) = self.before {
            sql.push_str(" AND m.date_ts < ?");
            params.push(before.into());
        }

        sql
    }
}

/// A typed word as the index takes it: the letters and digits between other
/// signs, one after another, without case and accents. `ana@example.com` is
/// three.
type Phrase = Vec<String>;

fn phrase(word: &str) -> Phrase {
    words(word).into_iter().map(|(_, folded)| folded).collect()
}

/// The words in a text, where they are and as [`fold`] has them.
fn words(text: &str) -> Vec<(Range<usize>, String)> {
    let mut words: Vec<(Range<usize>, String)> = Vec::new();
    let mut open = false;
    for (at, c) in text.char_indices() {
        // An accent written as a character of its own belongs to the letter
        // before it.
        let inside = c.is_alphanumeric() || open && is_accent(c);
        if inside && !open {
            words.push((at..at, String::new()));
        }
        if inside && let Some((range, _)) = words.last_mut() {
            range.end = at + c.len_utf8();
        }
        open = inside;
    }
    for (range, folded) in &mut words {
        *folded = fold(&text[range.clone()]);
    }
    words
}

fn is_accent(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}')
}

/// What a search looked for, to show where a message has it. See
/// [`Search::marks`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Marks {
    anywhere: Vec<Phrase>,
    sender: Vec<Phrase>,
    subject: Vec<Phrase>,
}

impl Marks {
    pub fn in_sender(&self, text: &str) -> Vec<Range<usize>> {
        marked(text, self.anywhere.iter().chain(&self.sender))
    }

    pub fn in_subject(&self, text: &str) -> Vec<Range<usize>> {
        marked(text, self.anywhere.iter().chain(&self.subject))
    }

    pub fn in_body(&self, text: &str) -> Vec<Range<usize>> {
        marked(text, self.anywhere.iter())
    }
}

/// Where a text has the phrases, in order and without overlaps. As the index
/// matches them: from the start of a word, and as far as was typed.
fn marked<'a>(text: &str, phrases: impl Iterator<Item = &'a Phrase>) -> Vec<Range<usize>> {
    let mut phrases = phrases.peekable();
    if phrases.peek().is_none() {
        return Vec::new();
    }
    let words = words(text);
    let mut spans: Vec<Range<usize>> = Vec::new();
    for phrase in phrases {
        let Some((last, before)) = phrase.split_last() else { continue };
        for run in words.windows(phrase.len()) {
            let (range, word) = &run[before.len()];
            if word.starts_with(last.as_str()) && run.iter().zip(before).all(|((_, word), wanted)| word == wanted) {
                spans.push(run[0].0.start..range.start + typed_len(&text[range.clone()], last));
            }
        }
    }
    spans.sort_by_key(|span| (span.start, span.end));
    let mut merged: Vec<Range<usize>> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start < last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    merged
}

/// How many bytes of a word its first letters take up that fold to `typed`.
fn typed_len(word: &str, typed: &str) -> usize {
    let mut left = typed.chars().count();
    for (at, c) in word.char_indices() {
        if left == 0 && !is_accent(c) {
            return at;
        }
        left = left.saturating_sub(fold(c.encode_utf8(&mut [0; 4])).chars().count());
    }
    word.len()
}

/// Splits the box into tokens, keeping a quoted phrase together.
///
/// Quotes are consumed rather than required to balance: `subject:"the roof`
/// is a token, not a syntax error, because the closing quote is simply one the
/// user has not typed yet.
fn tokens(input: &str) -> Vec<String> {
    raw_tokens(input).into_iter().map(|token| token.replace('"', "")).filter(|token| !token.is_empty()).collect()
}

/// The same with the quotes still in them.
fn raw_tokens(input: &str) -> Vec<&str> {
    let mut quoted = false;
    input
        .split(|c: char| {
            quoted ^= c == '"';
            c.is_whitespace() && !quoted
        })
        .filter(|token| !token.is_empty())
        .collect()
}

/// Splits `key:value`. `None` when there is no colon, or
/// nothing before it.
fn split_operator(token: &str) -> Option<(&str, &str)> {
    let (key, value) = token.split_once(':')?;
    // Alphabetic only, so `10:30` and `https://…` are never mistaken for one.
    let is_key = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphabetic());
    is_key.then(|| (key, value.trim()))
}

/// A date operator's value: the time it covers, in unix seconds, from the
/// reader's midnight to the one after it.
///
/// A day (`2026-01-31`, or `31/01/2026` and `31/01` with the day first), a
/// month (`2026-01`, `01/2026`), a year, or counted back from today (`7d`,
/// `2w`, `today`, `yesterday`). Anything else is `None`, which sends the whole
/// token back to the search text — searching for what was typed beats silently
/// ignoring it.
fn parse_date(value: &str, now: i64) -> Option<Range<i64>> {
    let value = value.trim().to_ascii_lowercase();
    let today = (now + local_offset(now)).div_euclid(86_400);
    let midnight = |day: i64| day * 86_400 - local_offset(day * 86_400);
    let days = |from: i64, to: i64| Some(midnight(from)..midnight(to));

    match value.as_str() {
        "today" => return days(today, today + 1),
        "yesterday" => return days(today - 1, today),
        _ => {}
    }

    // Relative: a count and a unit, counted back from today.
    if let Some(unit) = value.chars().last().filter(|c| "dwmy".contains(*c))
        && let Ok(count) = value[..value.len() - 1].parse::<i64>()
        && (0..=100_000).contains(&count)
    {
        let day = today
            - match unit {
                'd' => count,
                'w' => count * 7,
                'm' => count * 30,
                _ => count * 365,
            };
        return days(day, day + 1);
    }

    let mut parts = Vec::new();
    for part in value.split(['-', '/', '.']) {
        parts.push(part.parse::<i64>().ok().filter(|_| part.len() <= 4 && !part.starts_with('+'))?);
    }
    let is_year = |n: i64| (1970..=9999).contains(&n);
    let (year, month, day) = match parts[..] {
        [year] if is_year(year) => (year, None, None),
        [year, month] if is_year(year) => (year, Some(month), None),
        [year, month, day] if is_year(year) => (year, Some(month), Some(day)),
        [month, year] if is_year(year) => (year, Some(month), None),
        [day, month, year] if is_year(year) => (year, Some(month), Some(day)),
        [day, month, year @ 0..=99] if value.len() >= 6 => (2000 + year, Some(month), Some(day)),
        // The last one there was.
        [day, month] => {
            let this_year = civil_from_unix(today * 86_400).0;
            let to_come = unix_from_civil(this_year, month.clamp(1, 12), day) > today * 86_400;
            (this_year - i64::from(to_come), Some(month), Some(day))
        }
        _ => return None,
    };

    let first = unix_from_civil(year, month.unwrap_or(1).clamp(1, 12), day.unwrap_or(1));
    // Written back it has to be the same date, which the 31st of February and
    // the 13th month are not.
    let (y, m, d, ..) = civil_from_unix(first);
    if (y, m, d) != (year, month.unwrap_or(1), day.unwrap_or(1)) {
        return None;
    }
    let end = match (month, day) {
        (_, Some(_)) => first + 86_400,
        (Some(12), None) | (None, None) => unix_from_civil(year + 1, 1, 1),
        (Some(month), None) => unix_from_civil(year, month + 1, 1),
    };
    days(first / 86_400, end / 86_400)
}

/// The function the operators' SQL calls, added to every connection that may
/// run a search. See [`fold`].
pub(crate) fn add_functions(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("folded", 1, flags, |ctx| Ok(ctx.get::<Option<String>>(0)?.as_deref().map(fold)))
}

/// Text without the case and accents of its letters: `Đặng` is `dang`.
///
/// What the full-text index does to words, and one step more: Unicode has
/// `đ` as a letter of its own rather than a `d` with a mark, so the index
/// keeps it, but nobody typing without accents types it.
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !matches!(c, '\u{300}'..='\u{36f}'))
        .map(|c| match c {
            'à'..='å' | 'ā' | 'ă' | 'ą' | 'ạ'..='ặ' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'đ' | 'ď' => 'd',
            'è'..='ë' | 'ē' | 'ę' | 'ě' | 'ẹ'..='ệ' => 'e',
            'ì'..='ï' | 'ĩ' | 'ī' | 'ỉ' | 'ị' => 'i',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò'..='ö' | 'ø' | 'ō' | 'ő' | 'ơ' | 'ọ'..='ợ' => 'o',
            'ś' | 'š' | 'ş' => 's',
            'ù'..='ü' | 'ũ' | 'ū' | 'ů' | 'ű' | 'ư' | 'ụ'..='ự' => 'u',
            'ý' | 'ÿ' | 'ỳ'..='ỹ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            c => c,
        })
        .collect()
}

/// Wraps a value for a `LIKE` against `folded` text, escaping the wildcards
/// it may contain.
pub(crate) fn like(value: &str) -> String {
    let escaped = fold(value).replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_");
    format!("%{escaped}%")
}

/// The ways a typed word may be written in the index: each `d` may be a `đ`.
///
/// Asked for both ways rather than indexed as one letter, which would mean
/// reading and indexing every stored message again. A word with many of them
/// is only tried with all of them one way or the other.
fn spellings(word: &str) -> Vec<String> {
    let found: Vec<usize> = word.char_indices().filter(|(_, c)| matches!(c, 'd' | 'D')).map(|(i, _)| i).collect();
    let choices: Vec<u32> = match found.len() {
        n @ 0..=3 => (0..1 << n).collect(),
        _ => vec![0, u32::MAX],
    };
    choices
        .into_iter()
        .map(|choice| {
            word.char_indices()
                .map(|(i, c)| match found.iter().position(|at| *at == i) {
                    Some(nth) if choice >> nth.min(31) & 1 == 1 => 'đ',
                    _ => c,
                })
                .collect()
        })
        .collect()
}

/// Rewrites free text into an FTS5 query.
///
/// Each word is quoted and given a prefix wildcard, so results narrow as you
/// type and an unbalanced quote or a bare `-` cannot become a syntax error.
pub fn to_fts_query(input: &str) -> String {
    let terms: Vec<String> = input
        .split_whitespace()
        .filter_map(|word| {
            let cleaned: String = word
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '@' | '.' | '-' | '_'))
                .collect();
            if cleaned.is_empty() {
                return None;
            }
            let ways: Vec<String> = spellings(&cleaned).iter().map(|way| format!("\"{way}\"*")).collect();
            Some(match ways.len() {
                1 => ways.concat(),
                _ => format!("({})", ways.join(" OR ")),
            })
        })
        .collect();

    terms.join(" AND ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-09-05, the day these were written.
    const NOW: i64 = 1_757_030_400;

    fn parse(input: &str) -> Search {
        Search::parse(input, NOW)
    }

    #[test]
    fn plain_words_are_still_just_words() {
        let search = parse("quarterly report");
        assert_eq!(search.text, "quarterly report");
        assert!(search.from.is_empty());
        assert_eq!(search.fts().unwrap(), "\"quarterly\"* AND \"report\"*");
    }

    #[test]
    fn operators_are_pulled_out_and_the_rest_is_text() {
        let search = parse("from:ana subject:roof leak");
        assert_eq!(search.from, ["ana"]);
        assert_eq!(search.subject, ["roof"]);
        assert_eq!(search.text, "leak");
    }

    #[test]
    fn a_quoted_phrase_stays_one_value() {
        let search = parse("subject:\"quarterly report\" from:\"Ruiz, Ana\"");
        assert_eq!(search.subject, ["quarterly report"]);
        assert_eq!(search.from, ["Ruiz, Ana"]);
        assert_eq!(search.text, "");
    }

    #[test]
    fn an_unbalanced_quote_is_a_search_not_an_error() {
        // The closing quote is one the user has not typed yet.
        let search = parse("subject:\"the roof");
        assert_eq!(search.subject, ["the roof"]);
    }

    #[test]
    fn state_operators_read_the_flags() {
        assert_eq!(parse("is:unread").seen, Some(false));
        assert_eq!(parse("is:read").seen, Some(true));
        assert_eq!(parse("is:flagged").flagged, Some(true));
        assert_eq!(parse("is:unflagged").flagged, Some(false));
        assert!(parse("has:attachment").has_attachment);
        assert!(parse("has:files").has_attachment);
    }

    #[test]
    fn an_unknown_operator_becomes_ordinary_text() {
        // Colons turn up in prose, in URLs and in times. None of them should
        // narrow a search to nothing, and none of them should be an error.
        for input in ["chore:", "https://example.com/x", "10:30", "is:sideways", "has:legs"] {
            let search = parse(input);
            assert_eq!(search.text, input, "{input:?} should have stayed text");
            assert!(search.is_empty() || !search.text.is_empty());
        }
    }

    #[test]
    fn a_key_with_no_value_is_text() {
        assert_eq!(parse("from:").text, "from:");
    }

    #[test]
    fn absolute_dates_land_on_midnight_utc() {
        assert_eq!(parse("after:2026-01-31").after, Some(unix_from_civil(2026, 1, 31)));
        assert_eq!(parse("before:2026/01/31").before, Some(unix_from_civil(2026, 1, 31)));
        // A month or a year alone means its first day.
        assert_eq!(parse("after:2026-02").after, Some(unix_from_civil(2026, 2, 1)));
        assert_eq!(parse("after:2026").after, Some(unix_from_civil(2026, 1, 1)));
    }

    #[test]
    fn a_date_is_read_with_the_day_first_as_well() {
        let day = Some(unix_from_civil(2024, 10, 23));
        for typed in ["23/10/2024", "23-10-2024", "23.10.2024", "23/10/24", "2024-10-23"] {
            assert_eq!(parse(&format!("after:{typed}")).after, day, "{typed}");
        }
        assert_eq!(parse("after:10/2024").after, Some(unix_from_civil(2024, 10, 1)));
        // Without a year it is the last one there was, today being the 5th of
        // September 2025.
        assert_eq!(parse("after:23/10").after, day);
        assert_eq!(parse("after:5/9").after, Some(unix_from_civil(2025, 9, 5)));
        for typed in ["31/02/2024", "2024-02-31", "0/10", "10/13", "1.2.3.4", "99", "+1/+2"] {
            assert_eq!(parse(&format!("after:{typed}")).after, None, "{typed}");
        }
    }

    #[test]
    fn on_covers_the_day_month_or_year_it_names() {
        let span = |typed: &str| {
            let search = parse(typed);
            (search.after.unwrap(), search.before.unwrap())
        };
        assert_eq!(span("on:23/10/2024"), (unix_from_civil(2024, 10, 23), unix_from_civil(2024, 10, 24)));
        assert_eq!(span("on:2024-12"), (unix_from_civil(2024, 12, 1), unix_from_civil(2025, 1, 1)));
        assert_eq!(span("on:2024"), (unix_from_civil(2024, 1, 1), unix_from_civil(2025, 1, 1)));
        assert_eq!(span("on:yesterday"), (NOW - 86_400, NOW));
        assert_eq!(parse("on:fire").text, "on:fire");
    }

    #[test]
    fn dates_are_taken_out_and_the_rest_stays_as_typed() {
        let without = |typed: &str| without_dates(typed, NOW);
        assert_eq!(without("invoice after:7d is:unread before:2025"), "invoice is:unread");
        assert_eq!(without("subject:\"the  roof\" on:today"), "subject:\"the  roof\"");
        assert_eq!(without("after:lunch since:"), "after:lunch since:", "no dates");
        assert_eq!(without("on:\"today\""), "");
    }

    fn marked_in(typed: &str, text: &str) -> Vec<String> {
        let marks = parse(typed).marks().unwrap_or_default();
        marks.in_subject(text).into_iter().map(|span| text[span].to_string()).collect()
    }

    #[test]
    fn what_is_marked_is_what_the_index_matches() {
        assert_eq!(marked_in("loi nhac", "Lời nhắc cuối: nhạc"), ["Lời", "nhắc", "nhạc"]);
        assert_eq!(marked_in("dang", "Đang đăng ký"), ["Đang", "đăng"]);
        assert_eq!(marked_in("LỜI", "lời"), ["lời"]);
        // From the start of a word, and as far as was typed.
        assert_eq!(marked_in("plu", "Plus surplus"), ["Plu"]);
        assert_eq!(marked_in("10:30", "At 10:30, not 10 or 30"), ["10:30"]);
        assert_eq!(marked_in("ana@example.com", "ana at ana@example.com"), ["ana@example.com"]);
        assert_eq!(marked_in("ca", "ca\u{301} va\u{300}"), ["ca\u{301}"], "accents of their own");
    }

    #[test]
    fn an_operator_marks_the_part_it_is_about() {
        assert_eq!(marked_in("subject:\"the roof\" from:ana", "Ana, the roof"), ["the", "roof"]);
        let marks = parse("from:\"Ana Ruiz\" leak").marks().unwrap();
        assert_eq!(marks.in_sender("Ana Ruiz").len(), 2);
        assert_eq!(marks.in_body("Ana: a leak").len(), 1);
        assert_eq!(parse("is:unread after:7d").marks(), None);
    }

    #[test]
    fn relative_dates_count_back_from_today() {
        assert_eq!(parse("after:today").after, Some(NOW));
        assert_eq!(parse("after:yesterday").after, Some(NOW - 86_400));
        assert_eq!(parse("after:7d").after, Some(NOW - 7 * 86_400));
        assert_eq!(parse("after:2w").after, Some(NOW - 14 * 86_400));
    }

    #[test]
    fn a_date_that_is_not_a_date_searches_for_what_was_typed() {
        // Silently dropping the operator would show results that ignore half
        // of what was asked for, with nothing on screen saying so.
        let search = parse("after:soon");
        assert_eq!(search.after, None);
        assert_eq!(search.text, "after:soon");

        assert_eq!(parse("after:2026-13-01").text, "after:2026-13-01");
        assert_eq!(parse("before:1066").text, "before:1066");
    }

    #[test]
    fn the_same_operator_twice_narrows_twice() {
        let search = parse("subject:roof subject:leak");
        assert_eq!(search.subject, ["roof", "leak"]);
    }

    #[test]
    fn wildcards_in_a_value_are_escaped_rather_than_matching_everything() {
        // Without the escape, `to:%` matches every message ever received.
        let mut params = Vec::new();
        parse("to:100%").clauses(&mut params);
        assert_eq!(params[0], Value::Text(r"%100\%%".into()));
    }

    #[test]
    fn a_d_is_looked_for_both_ways() {
        assert_eq!(to_fts_query("dang"), "(\"dang\"* OR \"đang\"*)");
        assert_eq!(to_fts_query("đang"), "\"đang\"*", "typed on purpose");
        assert_eq!(spellings("dad").len(), 4);
        assert_eq!(spellings("ddddd"), ["ddddd", "đđđđđ"]);
    }

    #[test]
    fn from_and_subject_are_asked_of_the_index() {
        assert_eq!(
            parse("from:\"Ana Ruiz\" subject:roof leak").fts().unwrap(),
            "{sender} : (\"Ana\"* AND \"Ruiz\"*) AND {subject} : (\"roof\"*) AND \"leak\"*"
        );
    }

    #[test]
    fn folding_takes_the_accents_off_vietnamese() {
        assert_eq!(fold("Đặng Thị Ánh, thư ĐÃ GỬI"), "dang thi anh, thu da gui");
        assert_eq!(fold("ấ ằ ẵ ễ ỉ ộ ỡ ữ ỵ"), "a a a e i o o u y");
        assert_eq!(fold("a\u{301}"), "a", "written as two characters");
    }

    #[test]
    fn clauses_bind_one_parameter_per_placeholder() {
        // A mismatch here is the bug that makes a search return the wrong mail
        // rather than an error, so it is worth counting.
        let mut params = Vec::new();
        let sql = parse("from:ana to:bo subject:roof in:work after:2026-01-01 before:2026-02-01")
            .clauses(&mut params);
        assert_eq!(sql.matches('?').count(), params.len());
    }

    #[test]
    fn a_folder_is_found_by_what_it_is_for_in_any_language() {
        let covers = |typed: &str, path: &str, role| parse(typed).covers_folder(path, path, role);
        let sent = "[Gmail]/Th&AbA- &AREA4w- g&Hu0-i";
        for typed in ["in:sent", "in:SENT", "in:\"đã gửi\"", "in:\"thu da gui\"", "in:\"các mục đã gửi\""] {
            assert!(covers(typed, sent, MailboxRole::Sent), "{typed}");
            assert!(!covers(typed, "[Gmail]/Th&APk-ng r&AOE-c", MailboxRole::Trash), "{typed}");
        }
        assert!(covers("in:trash", "[Gmail]/Th&APk-ng r&AOE-c", MailboxRole::Trash));
        assert!(covers("in:spam", "Junk Email", MailboxRole::Junk));
        assert!(covers("in:\"thư rác\"", "Junk Email", MailboxRole::Junk));
        assert!(covers("in:drafts", "[Gmail]/Th&AbA- nh&AOE-p", MailboxRole::Drafts));
        assert!(covers("in:work", "Clients/Work", MailboxRole::Other));
        assert!(!covers("in:sent", "Clients/Work", MailboxRole::Other));
        assert!(!covers("in:mail", "INBOX", MailboxRole::Archive), "a part of a name, only of its own");
    }

    #[test]
    fn an_empty_box_narrows_nothing() {
        assert!(parse("").is_empty());
        assert!(parse("   ").is_empty());
        assert!(!parse("is:unread").is_empty());
    }
}
