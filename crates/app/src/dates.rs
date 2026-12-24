//! Dates as the list, the reader and the headings between rows say them, in
//! the interface's language.
//!
//! English is the wording `peakmail_core` has always used; Vietnamese is built
//! here from the same calendar. What is quoted into sent mail does not come
//! through here: it stays as `peakmail_core` writes it.

use peakmail_core::{civil_from_unix, format_date_long, format_date_parts};

use crate::i18n::{is_vietnamese, tr};

fn day_number(ts: i64, offset: i64) -> i64 {
    (ts + offset).div_euclid(86_400)
}

/// The list's two halves: the day, and the time.
pub fn parts(ts: i64, now: i64, offset: i64) -> (String, String) {
    let (year, month, day, hour, minute) = civil_from_unix(ts + offset);
    if !is_vietnamese() {
        return (format_date_parts(ts, now, offset).0, time(hour, minute));
    }
    let (this_year, ..) = civil_from_unix(now + offset);
    let days_ago = day_number(now, offset) - day_number(ts, offset);

    let date = if days_ago == 0 {
        "H\u{f4}m nay".to_string()
    } else if (1..7).contains(&days_ago) {
        // 1970-01-01 was a Thursday, hence the table's rotation.
        const DAYS: [&str; 7] = ["Th 5", "Th 6", "Th 7", "CN", "Th 2", "Th 3", "Th 4"];
        DAYS[day_number(ts, offset).rem_euclid(7) as usize].to_string()
    } else if year == this_year {
        format!("{day} thg {month}")
    } else {
        format!("{day}/{month}/{:02}", year.rem_euclid(100))
    };
    (date, time(hour, minute))
}

/// A time as every part of the window writes it, on a twelve hour clock:
/// `2:00 PM`, or `2:00 CH` in Vietnamese. It is how [`format_date_long`]
/// writes the English one.
fn time(hour: i64, minute: i64) -> String {
    let (am, pm) = if is_vietnamese() { ("SA", "CH") } else { ("AM", "PM") };
    let half = if hour < 12 { am } else { pm };
    let hour = match hour % 12 {
        0 => 12,
        other => other,
    };
    format!("{hour}:{minute:02} {half}")
}

/// The single date a three line row has room for: the time for today, the
/// weekday and the time within the week, the weekday and the date before that.
pub fn row(ts: i64, now: i64, offset: i64) -> String {
    let (year, month, day, hour, minute) = civil_from_unix(ts + offset);
    let (this_year, ..) = civil_from_unix(now + offset);
    let days_ago = day_number(now, offset) - day_number(ts, offset);
    // 1970-01-01 was a Thursday, hence the tables' rotation.
    let weekday = day_number(ts, offset).rem_euclid(7) as usize;

    if is_vietnamese() {
        const DAYS: [&str; 7] = ["T5", "T6", "T7", "CN", "T2", "T3", "T4"];
        return match days_ago {
            0 => time(hour, minute),
            1..7 => format!("{} {}", DAYS[weekday], time(hour, minute)),
            _ if year == this_year => format!("{} {day}/{month}", DAYS[weekday]),
            _ => format!("{day}/{month}/{:02}", year.rem_euclid(100)),
        };
    }

    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let (date, time) = parts(ts, now, offset);
    match days_ago {
        0 => time,
        1..7 => format!("{} {time}", DAYS[weekday]),
        _ if year == this_year => format!("{} {date}", DAYS[weekday]),
        _ => date,
    }
}

/// The two halves as one, where there is one line for both.
pub fn short(ts: i64, now: i64, offset: i64) -> String {
    let (day, time) = parts(ts, now, offset);
    format!("{day} {time}")
}

/// The long form over an open message.
pub fn long(ts: i64, offset: i64) -> String {
    if !is_vietnamese() {
        return format_date_long(ts, offset);
    }
    let (year, month, day, hour, minute) = civil_from_unix(ts + offset);
    format!("{day} th\u{e1}ng {month}, {year} l\u{fa}c {}", time(hour, minute))
}

/// The heading a message falls under in a list sorted by date. Worked out from
/// the one message, so a row can compare itself with its neighbour.
pub fn group(ts: i64, now: i64, offset: i64) -> &'static str {
    let today = day_number(now, offset);
    let days_ago = today - day_number(ts, offset);
    // Days since Monday: 1970-01-01 was a Thursday.
    let weekday = (today + 3).rem_euclid(7);
    if days_ago <= 0 {
        tr("Today")
    } else if days_ago == 1 {
        tr("Yesterday")
    } else if days_ago <= weekday {
        tr("This week")
    } else if days_ago <= weekday + 7 {
        tr("Last week")
    } else {
        let (year, month, ..) = civil_from_unix(ts + offset);
        let (this_year, this_month, ..) = civil_from_unix(now + offset);
        if (year, month) == (this_year, this_month) { tr("This month") } else { tr("Older") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peakmail_core::unix_from_civil;

    #[test]
    fn a_row_is_headed_by_how_long_ago_it_arrived() {
        // A Thursday.
        let now = unix_from_civil(2026, 12, 24) + 12 * 3600;
        let ago = |days: i64| group(now - days * 86_400, now, 0);
        assert_eq!(ago(0), "Today");
        assert_eq!(ago(1), "Yesterday");
        assert_eq!(ago(3), "This week");
        assert_eq!(ago(4), "Last week");
        assert_eq!(ago(10), "Last week");
        assert_eq!(ago(11), "This month");
        assert_eq!(ago(40), "Older");
    }

    #[test]
    fn a_row_says_only_as_much_of_the_date_as_it_needs() {
        let now = unix_from_civil(2026, 12, 24) + 18 * 3600;
        let at = |days: i64| row(unix_from_civil(2026, 12, 24) + 14 * 3600 - days * 86_400, now, 0);
        assert_eq!(at(0), "2:00 PM", "today is the time alone");
        assert_eq!(at(1), "Wed 2:00 PM");
        assert!(long(unix_from_civil(2026, 12, 24) + 14 * 3600, 0).ends_with(&at(0)), "as the reader has it");
        assert_eq!(at(7), "Thu Dec 17");
    }
}
