//! The viewer's clock.
//!
//! Timestamps are stored and compared as UTC seconds — the only sane thing to
//! do with mail that arrives from every zone there is. Display is the one
//! place that has to know where the reader is sitting, so the conversion lives
//! here and nowhere else, and `peakmail_core`'s formatters stay pure functions
//! that take the offset as an argument.

use std::cell::Cell;

/// Wall-clock seconds. Read once per visible range rather than per row.
pub fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Seconds east of UTC in the viewer's zone *at `ts`*.
///
/// At `ts` rather than now, because the offset is not a constant: a message
/// from July, read in January, was sent on July's clock, and rendering it with
/// today's offset moves it by an hour.
///
/// Memoised by day. `localtime_r` is not expensive, but the message list calls
/// this once per visible row per frame, and a mailbox is mostly runs of
/// messages from the same handful of days.
pub fn local_offset(ts: i64) -> i64 {
    thread_local! {
        /// The last (day, offset) answered. One entry is enough: rows are
        /// drawn in date order, so the hit rate is the run length.
        static CACHED: Cell<Option<(i64, i64)>> = const { Cell::new(None) };
    }

    let day = ts.div_euclid(86_400);
    CACHED.with(|cached| {
        if let Some((cached_day, offset)) = cached.get()
            && cached_day == day
        {
            return offset;
        }
        let offset = gmt_offset(ts);
        cached.set(Some((day, offset)));
        offset
    })
}

/// The zone offset the C library reports for `ts`, which is where the OS keeps
/// the answer: the user's chosen zone and its DST rules, kept current by the
/// system rather than by a table compiled into this binary.
#[cfg(not(windows))]
fn gmt_offset(ts: i64) -> i64 {
    // SAFETY: `localtime_r` writes the `tm` it is handed and reads only the
    // `time_t`; both live for the call. Its result is checked for null before
    // the struct is read.
    unsafe {
        let time = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&time, &mut tm).is_null() {
            // Nothing better to say than UTC — and better than no list at all.
            return 0;
        }
        tm.tm_gmtoff as i64
    }
}

/// The same from Windows, by asking what time it was there at `ts` and seeing
/// how far that is from UTC. It uses the rules of the year `ts` is in.
#[cfg(windows)]
fn gmt_offset(ts: i64) -> i64 {
    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::Time::{
            FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
        },
    };

    /// Windows counts in tenths of a microsecond from 1601.
    const TICKS: i64 = 10_000_000;
    const EPOCH: i64 = 11_644_473_600;

    let Some(ticks) = ts.checked_add(EPOCH).and_then(|s| s.checked_mul(TICKS)).filter(|t| *t >= 0)
    else {
        return 0;
    };
    let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut local = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: every pointer is to a struct that lives for the call, and a null
    // zone means the one the user chose.
    let converted = unsafe {
        let mut there: SYSTEMTIME = std::mem::zeroed();
        let mut here: SYSTEMTIME = std::mem::zeroed();
        FileTimeToSystemTime(&utc, &mut there) != 0
            && SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &there, &mut here) != 0
            && SystemTimeToFileTime(&here, &mut local) != 0
    };
    if !converted {
        // Nothing better to say than UTC, as above.
        return 0;
    }
    let local = (i64::from(local.dwHighDateTime) << 32) | i64::from(local.dwLowDateTime);
    (local - ticks) / TICKS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offset_is_a_whole_number_of_minutes_within_a_days_reach_of_utc() {
        // Every real zone is within UTC-12..=UTC+14 and lands on a minute.
        for ts in [0, 1_700_000_000, now_seconds()] {
            let offset = local_offset(ts);
            assert!((-12 * 3600..=14 * 3600).contains(&offset), "{offset} is not a zone");
            assert_eq!(offset % 60, 0, "{offset} is not a whole minute");
        }
    }

    #[test]
    fn the_memo_answers_what_the_library_does() {
        for ts in [0, 1_700_000_000, 1_709_210_040, now_seconds()] {
            assert_eq!(local_offset(ts), gmt_offset(ts));
        }
    }
}
