//! Windows FILETIME values (100 ns ticks since 1601-01-01 UTC) as the ISO 8601
//! text Windows writes in event XML: `2024-04-28T08:30:12.3456789Z`.

const UNIX_OFFSET_SECONDS: i64 = 11_644_473_600;
const TICKS_PER_SECOND: i64 = 10_000_000;

/// The ISO text of `ticks`, with all seven fractional digits; `None` outside
/// the years jiff represents.
pub fn iso(ticks: i64) -> Option<String> {
    let seconds = ticks.div_euclid(TICKS_PER_SECOND) - UNIX_OFFSET_SECONDS;
    let fraction = ticks.rem_euclid(TICKS_PER_SECOND);
    let timestamp = jiff::Timestamp::from_second(seconds).ok()?;
    Some(format!(
        "{}.{fraction:07}Z",
        timestamp.strftime("%Y-%m-%dT%H:%M:%S")
    ))
}

/// [`iso`] of an unsigned FILETIME field.
pub fn iso_u64(ticks: u64) -> Option<String> {
    iso(i64::try_from(ticks).ok()?)
}

pub fn ticks_of(timestamp: &jiff::Timestamp) -> Option<i64> {
    timestamp
        .as_second()
        .checked_add(UNIX_OFFSET_SECONDS)?
        .checked_mul(TICKS_PER_SECOND)?
        .checked_add(i64::from(timestamp.subsec_nanosecond() / 100))
}

/// The ticks of an RFC 3339 time with any fractional precision.
pub fn parse_iso(text: &str) -> Option<i64> {
    ticks_of(&text.parse().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_text_round_trips() {
        let ticks = 133_587_666_123_456_789;
        assert_eq!(iso(ticks).as_deref(), Some("2024-04-28T08:30:12.3456789Z"));
        assert_eq!(parse_iso("2024-04-28T08:30:12.3456789Z"), Some(ticks));
        assert_eq!(
            parse_iso("2024-04-28T08:30:12.345Z"),
            Some(133_587_666_123_450_000)
        );
        assert_eq!(iso(0).as_deref(), Some("1601-01-01T00:00:00.0000000Z"));
        assert_eq!(iso_u64(u64::MAX), None);
        assert_eq!(parse_iso("yesterday"), None);
    }
}
