//! FILETIME values as text. A walk of a volume spells five of them for every
//! entry, so they are written into reused strings.
use super::*;
use crate::core::common::utc_time;

const TICKS_PER_SECOND: u64 = 10_000_000;
/// Seconds from 1601-01-01, where FILETIME counts from, to 1970-01-01.
const SECONDS_BEFORE_1970: i64 = 11_644_473_600;

/// The times of a `$FILE_NAME` as it stores them: 100 ns steps since
/// 1601-01-01 UTC, zero where there is none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NtfsNameTimes {
    pub created: u64,
    pub modified: u64,
    pub mft_changed: u64,
    pub accessed: u64,
}

impl NtfsNameTimes {
    pub(super) fn of(name: &NtfsFileName) -> Self {
        Self {
            created: name.creation_time().nt_timestamp(),
            modified: name.modification_time().nt_timestamp(),
            mft_changed: name.mft_record_modification_time().nt_timestamp(),
            accessed: name.access_time().nt_timestamp(),
        }
    }

    pub fn mactb(&self) -> Mactb {
        let mut times = Mactb::default();
        self.write_to(&mut times);
        times
    }

    /// Replaces `times`, reusing the strings it holds.
    pub(crate) fn write_to(&self, times: &mut Mactb) {
        write_time(self.modified, &mut times.modified);
        write_time(self.accessed, &mut times.accessed);
        write_time(self.mft_changed, &mut times.mft_changed);
        write_time(self.created, &mut times.created);
        times.birth.clone_from(&times.created);
    }
}

/// The time `ticks` as [`utc_time::rfc3339`] writes it, `None` for zero.
pub(super) fn rfc3339(ticks: u64) -> Option<String> {
    let mut text = None;
    write_time(ticks, &mut text);
    text
}

/// Replaces `text` with the time `ticks`, reusing the string it holds.
fn write_time(ticks: u64, text: &mut Option<String>) {
    let mut spelled = text.take().unwrap_or_default();
    spelled.clear();
    // The whole seconds of any u64 fit in an i64.
    let seconds = (ticks / TICKS_PER_SECOND) as i64 - SECONDS_BEFORE_1970;
    let nanoseconds = (ticks % TICKS_PER_SECOND * 100) as u32;
    if ticks != 0 && utc_time::push_rfc3339(seconds, nanoseconds, &mut spelled) {
        *text = Some(spelled);
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;

    /// The same time through chrono.
    fn reference(ticks: u64) -> Option<String> {
        Utc.timestamp_opt(
            (ticks / 10_000_000) as i64 - 11_644_473_600,
            ((ticks % 10_000_000) * 100) as u32,
        )
        .single()
        .map(|time| time.to_rfc3339())
    }

    #[test]
    fn times_read_as_chrono_writes_them() {
        assert_eq!(
            rfc3339(133_932_133_238_765_432).as_deref(),
            Some("2025-06-01T01:02:03.876543200+00:00")
        );
        assert_eq!(
            rfc3339(1).as_deref(),
            Some("1601-01-01T00:00:00.000000100+00:00")
        );
        assert_eq!(rfc3339(0), None);
        let day = 864_000_000_000u64;
        let mut ticks: Vec<u64> = vec![1, 10, 10_000, 10_000_000, u64::MAX, u64::MAX / 2];
        // Both sides of every midnight of a few centuries, leap years included.
        ticks.extend((0..160_000).flat_map(|number| [number * day, (number + 1) * day - 1]));
        // Around the last year with four digits.
        ticks.extend((3_067_670..3_067_680).map(|number| number * day + 7));
        let mut value = 0x9E37_79B9_7F4A_7C15u64;
        for shift in 0..30_000u64 {
            value = value.wrapping_mul(0xBF58_476D_1CE4_E5B9).rotate_left(31) ^ shift;
            ticks.push(value);
            // Fractions of 3 and 6 digits, and whole seconds.
            ticks.extend([10, 10_000, 10_000_000].map(|step| value / step * step));
        }
        for ticks in ticks.into_iter().filter(|&ticks| ticks != 0) {
            assert_eq!(rfc3339(ticks), reference(ticks), "{ticks}");
        }
    }

    #[test]
    fn rewritten_times_drop_what_they_held() {
        let times = NtfsNameTimes {
            created: 133_932_133_230_000_000,
            modified: 133_932_133_238_765_432,
            mft_changed: 0,
            accessed: 133_932_133_230_000_000,
        };
        let mut written = times.mactb();
        assert_eq!(
            written.created.as_deref(),
            Some("2025-06-01T01:02:03+00:00")
        );
        assert_eq!(written.birth, written.created);
        assert_eq!(written.mft_changed, None);
        NtfsNameTimes {
            mft_changed: 1,
            ..NtfsNameTimes::default()
        }
        .write_to(&mut written);
        assert_eq!(written.created, None);
        assert_eq!(written.birth, None);
        assert_eq!(written.modified, None);
        assert_eq!(written.accessed, None);
        assert_eq!(
            written.mft_changed.as_deref(),
            Some("1601-01-01T00:00:00.000000100+00:00")
        );
    }
}
