//! UTC times as text.
//!
//! A listing spells several times for every entry, so they are written without
//! a formatter.

use chrono::{TimeZone, Utc};

const SECONDS_PER_DAY: i64 = 86_400;
/// Days from 0000-03-01, where the calendar arithmetic starts, to 1970-01-01.
const DAYS_BEFORE_1970: i64 = 719_468;

/// The time `seconds` and `nanoseconds` after 1970-01-01 as chrono's
/// `to_rfc3339` writes it: with the shortest of 0, 3, 6 and 9 fraction digits
/// that loses nothing. `None` when there is no such time.
pub fn rfc3339(seconds: i64, nanoseconds: u32) -> Option<String> {
    let mut text = String::new();
    push_rfc3339(seconds, nanoseconds, &mut text).then_some(text)
}

/// Appends [`rfc3339`] to `text`, for callers that reuse their strings.
/// `false`, with nothing appended, when there is no such time.
pub fn push_rfc3339(seconds: i64, nanoseconds: u32, text: &mut String) -> bool {
    let (year, month, day) = civil_date(seconds.div_euclid(SECONDS_PER_DAY));
    if !(0..=9999).contains(&year) || nanoseconds >= 1_000_000_000 {
        // Signed years and leap seconds.
        let Some(time) = Utc.timestamp_opt(seconds, nanoseconds).single() else {
            return false;
        };
        text.push_str(&time.to_rfc3339());
        return true;
    }
    let second_of_day = seconds.rem_euclid(SECONDS_PER_DAY) as u32;
    let mut bytes = *b"0000-00-00T00:00:00.000000000+00:00";
    put(&mut bytes[0..4], year as u32);
    put(&mut bytes[5..7], month);
    put(&mut bytes[8..10], day);
    put(&mut bytes[11..13], second_of_day / 3_600);
    put(&mut bytes[14..16], second_of_day / 60 % 60);
    put(&mut bytes[17..19], second_of_day % 60);
    put(&mut bytes[20..29], nanoseconds);
    let seconds_end = match nanoseconds {
        0 => 19,
        fraction if fraction % 1_000_000 == 0 => 23,
        fraction if fraction % 1_000 == 0 => 26,
        _ => 29,
    };
    bytes.copy_within(29.., seconds_end);
    // ASCII by construction.
    text.push_str(std::str::from_utf8(&bytes[..seconds_end + 6]).unwrap_or_default());
    true
}

/// Writes `value` in decimal, right-aligned in `digits`.
fn put(digits: &mut [u8], value: u32) {
    let mut rest = value;
    for digit in digits.iter_mut().rev() {
        *digit = b'0' + (rest % 10) as u8;
        rest /= 10;
    }
}

/// The date `days` days after 1970-01-01.
fn civil_date(days: i64) -> (i64, u32, u32) {
    let days = days + DAYS_BEFORE_1970;
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // Months counted from March.
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = days.div_euclid(146_097) * 400 + year_of_era + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same time through chrono.
    fn reference(seconds: i64, nanoseconds: u32) -> Option<String> {
        Utc.timestamp_opt(seconds, nanoseconds)
            .single()
            .map(|time| time.to_rfc3339())
    }

    #[test]
    fn times_read_as_chrono_writes_them() {
        assert_eq!(
            rfc3339(1_748_739_723, 876_543_210).as_deref(),
            Some("2025-06-01T01:02:03.876543210+00:00")
        );
        assert_eq!(rfc3339(0, 0).as_deref(), Some("1970-01-01T00:00:00+00:00"));
        let mut times: Vec<(i64, u32)> = Vec::new();
        // Both sides of every midnight from before 1901 to after 2446, the
        // range of an ext4 timestamp, leap years included.
        for day in -26_000..175_000i64 {
            times.push((day * SECONDS_PER_DAY, 0));
            times.push((day * SECONDS_PER_DAY - 1, 999_999_999));
        }
        // The first and the last year with four digits.
        for day in (-719_900..-719_100).chain(2_932_500..2_933_300) {
            times.push((day * SECONDS_PER_DAY + 1, 1));
        }
        // Fractions of every length, leap seconds and what is no time at all.
        let mut value = 0x9E37_79B9_7F4A_7C15u64;
        for shift in 0..30_000u64 {
            value = value.wrapping_mul(0xBF58_476D_1CE4_E5B9).rotate_left(31) ^ shift;
            let seconds = (value >> 28) as i64 - (1 << 34);
            let nanoseconds = (value % 1_000_000_000) as u32;
            for step in [1, 1_000, 1_000_000, 1_000_000_000] {
                times.push((seconds, nanoseconds / step * step));
            }
            times.push((seconds, (value >> 34) as u32));
        }
        times.extend([(59, 1_000_000_000), (60, 1_000_000_000), (59, u32::MAX)]);
        times.extend([(i64::MIN, 0), (i64::MAX, 0)].map(|(seconds, nanos)| (seconds / 2, nanos)));
        for (seconds, nanoseconds) in times {
            assert_eq!(
                rfc3339(seconds, nanoseconds),
                reference(seconds, nanoseconds),
                "{seconds} {nanoseconds}"
            );
        }
    }
}
