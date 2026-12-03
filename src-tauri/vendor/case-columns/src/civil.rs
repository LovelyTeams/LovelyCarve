//! Time bucket keys exactly as SQLite's
//! `strftime(format, seconds, 'unixepoch', '+N hours')` spells them.
//!
//! The calendar arithmetic is SQLite's own (`computeYMD` and `computeHMS` in
//! its `date.c`, working on Julian day milliseconds), so keys agree with
//! SQLite for every value it accepts, including the far past. A time SQLite
//! cannot represent (outside -4713-11-24 12:00 to 9999-12-31 23:59:59 after
//! the offset) has no key, as `strftime` returns NULL for it.

/// The width of a time bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BucketUnit {
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

/// Julian day milliseconds of the Unix epoch.
const UNIX_EPOCH_JD_MS: i64 = 210_866_760_000_000;
/// The largest Julian day millisecond SQLite accepts.
const MAX_JD_MS: i64 = 464_269_060_799_999;
/// SQLite rejects an hours modifier of this size or more.
const HOURS_LIMIT: i32 = 120_460_000;

/// A civil time, as SQLite computes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i32,
    pub month: i32,
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
}

impl Civil {
    /// The fields that make up the key of `unit`, others zeroed: equal keys
    /// have equal truncations.
    fn truncated(self, unit: BucketUnit) -> Self {
        let keep = |field: i32, level: u8| if unit_level(unit) >= level { field } else { 0 };
        Self {
            year: self.year,
            month: keep(self.month, 1),
            day: keep(self.day, 2),
            hour: keep(self.hour, 3),
            minute: keep(self.minute, 4),
            second: keep(self.second, 5),
        }
    }
}

fn unit_level(unit: BucketUnit) -> u8 {
    match unit {
        BucketUnit::Year => 0,
        BucketUnit::Month => 1,
        BucketUnit::Day => 2,
        BucketUnit::Hour => 3,
        BucketUnit::Minute => 4,
        BucketUnit::Second => 5,
    }
}

/// The civil time of `seconds` shifted by `offset_hours`, or `None` where
/// SQLite returns NULL.
// The single-letter names are SQLite's, kept so the port reads against it.
#[allow(clippy::many_single_char_names)]
pub fn civil(seconds: i64, offset_hours: i32) -> Option<Civil> {
    // The 'unixepoch' modifier accepts seconds whose Julian day falls in
    // SQLite's range; the hours are added after it.
    let unix_ms = seconds.checked_mul(1000)?;
    let jd = unix_ms.checked_add(UNIX_EPOCH_JD_MS)?;
    if !(0..=MAX_JD_MS).contains(&jd) || offset_hours.unsigned_abs() >= HOURS_LIMIT.unsigned_abs() {
        return None;
    }
    let jd = jd.checked_add(i64::from(offset_hours).checked_mul(3_600_000)?)?;
    if !(0..=MAX_JD_MS).contains(&jd) {
        return None;
    }
    // computeYMD: the integer and floating point steps of SQLite, with C's
    // truncating conversions.
    let z = ((jd + 43_200_000) / 86_400_000) as i32;
    let a = ((f64::from(z) - 1_867_216.25) / 36_524.25) as i32;
    let a = z + 1 + a - (a / 4);
    let b = a + 1524;
    let c = ((f64::from(b) - 122.1) / 365.25) as i32;
    let d = (36525 * (c & 32767)) / 100;
    let e = (f64::from(b - d) / 30.6001) as i32;
    let x1 = (30.6001 * f64::from(e)) as i32;
    let day = b - d - x1;
    let month = if e < 14 { e - 1 } else { e - 13 };
    let year = if month > 2 { c - 4716 } else { c - 4715 };
    // computeHMS.
    let day_ms = ((jd + 43_200_000) % 86_400_000) as i32;
    let second = (day_ms % 60_000) / 1000;
    let day_minute = day_ms / 60_000;
    Some(Civil {
        year,
        month,
        day,
        hour: day_minute / 60,
        minute: day_minute % 60,
        second,
    })
}

/// Appends `value` the way C's `%0<width>d` prints it: zero-padded to
/// `width` characters, the sign counting as one.
fn push_padded(out: &mut String, value: i32, width: usize) {
    let digits = value.unsigned_abs().to_string();
    let room = if value < 0 {
        out.push('-');
        width.saturating_sub(1)
    } else {
        width
    };
    for _ in digits.len()..room {
        out.push('0');
    }
    out.push_str(&digits);
}

/// Writes the key of `civil` for `unit`: `%Y`, `%Y-%m`, `%Y-%m-%d`,
/// `%Y-%m-%d %H`, `%Y-%m-%d %H:%M` or `%Y-%m-%d %H:%M:%S`, with SQLite's
/// `%04d` / `%02d` fields.
pub fn write_key(civil: Civil, unit: BucketUnit, out: &mut String) {
    let level = unit_level(unit);
    push_padded(out, civil.year, 4);
    let fields = [
        ('-', civil.month),
        ('-', civil.day),
        (' ', civil.hour),
        (':', civil.minute),
        (':', civil.second),
    ];
    for (separator, value) in fields.into_iter().take(usize::from(level)) {
        out.push(separator);
        push_padded(out, value, 2);
    }
}

/// The key of `seconds` for `unit` at `offset_hours`.
pub fn bucket_key(seconds: i64, offset_hours: i32, unit: BucketUnit) -> Option<String> {
    let civil = civil(seconds, offset_hours)?;
    let mut key = String::with_capacity(19);
    write_key(civil, unit, &mut key);
    Some(key)
}

/// Counts times into buckets, formatting a key only when the bucket
/// changes: times arrive mostly in order, so most rows only compare.
pub(crate) struct BucketCounter {
    unit: BucketUnit,
    offset_hours: i32,
    current: Option<(Civil, u64)>,
    /// Finished runs of one bucket, in arrival order.
    runs: Vec<(Civil, u64)>,
}

impl BucketCounter {
    pub(crate) fn new(unit: BucketUnit, offset_hours: i32) -> Self {
        Self {
            unit,
            offset_hours,
            current: None,
            runs: Vec::new(),
        }
    }

    pub(crate) fn add(&mut self, seconds: i64) {
        let Some(civil) = civil(seconds, self.offset_hours) else {
            return;
        };
        let bucket = civil.truncated(self.unit);
        match &mut self.current {
            Some((current, count)) if *current == bucket => *count += 1,
            _ => {
                if let Some(run) = self.current.replace((bucket, 1)) {
                    self.runs.push(run);
                }
            }
        }
    }

    /// Adds the runs counted here to `totals`, keyed by bucket text.
    pub(crate) fn finish_into(mut self, totals: &mut std::collections::BTreeMap<String, u64>) {
        self.runs.extend(self.current.take());
        let mut key = String::with_capacity(19);
        for (civil, count) in self.runs {
            key.clear();
            write_key(civil, self.unit, &mut key);
            match totals.get_mut(key.as_str()) {
                Some(total) => *total += count,
                None => {
                    totals.insert(key.clone(), count);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_known_sqlite_output() {
        // SELECT strftime('%Y-%m-%d %H:%M:%S', 1718454600, 'unixepoch', '+8 hours')
        assert_eq!(
            bucket_key(1_718_454_600, 8, BucketUnit::Second).as_deref(),
            Some("2024-06-15 20:30:00")
        );
        assert_eq!(
            bucket_key(0, 0, BucketUnit::Day).as_deref(),
            Some("1970-01-01")
        );
        assert_eq!(
            bucket_key(-1, 0, BucketUnit::Second).as_deref(),
            Some("1969-12-31 23:59:59")
        );
        assert_eq!(
            bucket_key(951_782_400, 0, BucketUnit::Day).as_deref(),
            Some("2000-02-29")
        );
        assert_eq!(
            bucket_key(253_402_300_799, 0, BucketUnit::Year).as_deref(),
            Some("9999")
        );
        // Past SQLite's range, or pushed out of it by the offset.
        assert_eq!(bucket_key(253_402_300_800, 0, BucketUnit::Year), None);
        assert_eq!(bucket_key(253_402_300_799, 1, BucketUnit::Year), None);
        assert_eq!(bucket_key(-210_866_760_001, 0, BucketUnit::Year), None);
        assert!(bucket_key(-210_866_760_000, 0, BucketUnit::Year).is_some());
        assert_eq!(bucket_key(i64::MAX, 0, BucketUnit::Year), None);
    }

    #[test]
    fn modern_dates_agree_with_the_proleptic_gregorian_calendar() {
        // Howard Hinnant's days_from_civil inverse, for 1601 to 2400.
        fn civil_from_days(days: i64) -> (i64, i64, i64) {
            let z = days + 719_468;
            let era = z.div_euclid(146_097);
            let doe = z - era * 146_097;
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let y = yoe + era * 400;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            (if m <= 2 { y + 1 } else { y }, m, d)
        }
        let first = -134_774i64; // 1601-01-01
        let last = 157_054i64; // 2400-01-01
        for days in first..last {
            let civil = civil(days * 86_400 + 3_723, 0).unwrap();
            let (year, month, day) = civil_from_days(days);
            assert_eq!(
                (
                    i64::from(civil.year),
                    i64::from(civil.month),
                    i64::from(civil.day)
                ),
                (year, month, day),
                "day {days}"
            );
            assert_eq!((civil.hour, civil.minute, civil.second), (1, 2, 3));
        }
    }

    #[test]
    fn the_counter_merges_runs_of_one_bucket() {
        let mut counter = BucketCounter::new(BucketUnit::Day, 0);
        for seconds in [0, 10, 86_400, 20, 86_401] {
            counter.add(seconds);
        }
        counter.add(i64::MAX);
        let mut totals = std::collections::BTreeMap::new();
        counter.finish_into(&mut totals);
        assert_eq!(
            totals.into_iter().collect::<Vec<_>>(),
            [("1970-01-01".to_owned(), 3), ("1970-01-02".to_owned(), 2)]
        );
    }
}
