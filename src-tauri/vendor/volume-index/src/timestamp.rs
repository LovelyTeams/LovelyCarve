//! Timestamp text to numbers and back, byte for byte.
//!
//! Volume adapters hand timestamps over as text in several spellings: RFC 3339
//! with `+00:00`, the same with `Z`, or with no zone at all (FAT keeps local
//! time). A column stores the wall-clock time the text shows, as nanoseconds
//! since 1970-01-01T00:00:00, with no zone conversion, plus one rule for how
//! the column spells its values. A value that does not follow its column's
//! rule, or that this module cannot parse, keeps its text in an exception
//! table instead.

use crate::format::TIME_UNPARSED;

const NANOS_PER_SECOND: i64 = 1_000_000_000;
const SECONDS_PER_DAY: i64 = 86_400;
/// `Fraction::Auto` in an encoded [`ColumnRule`].
const AUTO_FRACTION_CODE: u8 = 10;

/// What follows the seconds (and fraction) of a timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Suffix {
    None = 0,
    Zulu = 1,
    PlusZero = 2,
}

impl Suffix {
    const ALL: [Self; 3] = [Self::None, Self::Zulu, Self::PlusZero];

    fn text(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Zulu => "Z",
            Self::PlusZero => "+00:00",
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|suffix| *suffix as u8 == code)
    }
}

/// How one timestamp is spelled: its fraction digits and its suffix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    /// 0 to 9.
    pub digits: u8,
    pub suffix: Suffix,
}

impl Shape {
    /// 1 to 30; 0 is left for "no parsed value".
    pub(crate) fn code(self) -> u8 {
        1 + self.suffix as u8 * 10 + self.digits
    }

    pub(crate) fn from_code(code: u8) -> Option<Self> {
        let value = code.checked_sub(1)?;
        Some(Self {
            digits: value % 10,
            suffix: Suffix::from_code(value / 10)?,
        })
    }
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fraction][Z|+00:00]`. Anything else, an
/// impossible date, or a time outside the i64 nanosecond range gives `None`
/// (so does the last partial second before 1677-09-21T00:12:44, whose whole
/// seconds do not fit); for an accepted text, [`format_into`] with the
/// returned shape reproduces it exactly.
pub(crate) fn parse(text: &str) -> Option<(i64, Shape)> {
    // The date and time sit at fixed places; every row of a volume passes
    // through here five times, so they are read without a loop.
    const DIGIT_PLACES: [usize; 14] = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    let (head, mut rest) = text.as_bytes().split_first_chunk::<19>()?;
    if head[4] != b'-'
        || head[7] != b'-'
        || head[10] != b'T'
        || head[13] != b':'
        || head[16] != b':'
        || DIGIT_PLACES
            .iter()
            .any(|&place| !head[place].is_ascii_digit())
    {
        return None;
    }
    let pair =
        |place: usize| i64::from(head[place] - b'0') * 10 + i64::from(head[place + 1] - b'0');
    let year = pair(0) * 100 + pair(2);
    let (month, day) = (pair(5), pair(8));
    let (hour, minute, second) = (pair(11), pair(14), pair(17));
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut digits = 0u8;
    let mut fraction = 0i64;
    if let Some((&b'.', tail)) = rest.split_first() {
        let count = tail.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if count == 0 || count > 9 {
            return None;
        }
        let (fraction_digits, after) = tail.split_at(count);
        for &byte in fraction_digits {
            fraction = fraction * 10 + i64::from(byte - b'0');
        }
        for _ in count..9 {
            fraction *= 10;
        }
        digits = count as u8;
        rest = after;
    }
    let suffix = Suffix::ALL
        .into_iter()
        .find(|suffix| suffix.text().as_bytes() == rest)?;
    let seconds = days_from_civil(year, month, day)
        .checked_mul(SECONDS_PER_DAY)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    let nanos = seconds
        .checked_mul(NANOS_PER_SECOND)?
        .checked_add(fraction)?;
    // The two lowest values are the column's "none" and "unparsed" markers.
    (nanos > TIME_UNPARSED).then_some((nanos, Shape { digits, suffix }))
}

/// Appends the text of `nanos` spelled as `shape`.
pub(crate) fn format_into(nanos: i64, shape: Shape, out: &mut String) {
    let seconds = nanos.div_euclid(NANOS_PER_SECOND);
    let fraction = nanos.rem_euclid(NANOS_PER_SECOND);
    let (year, month, day) = civil_from_days(seconds.div_euclid(SECONDS_PER_DAY));
    let second_of_day = seconds.rem_euclid(SECONDS_PER_DAY);
    push_number(out, year, 4);
    out.push('-');
    push_number(out, month, 2);
    out.push('-');
    push_number(out, day, 2);
    out.push('T');
    push_number(out, second_of_day / 3_600, 2);
    out.push(':');
    push_number(out, second_of_day % 3_600 / 60, 2);
    out.push(':');
    push_number(out, second_of_day % 60, 2);
    if shape.digits > 0 {
        out.push('.');
        let mut scaled = fraction;
        for _ in shape.digits..9 {
            scaled /= 10;
        }
        push_number(out, scaled, usize::from(shape.digits));
    }
    out.push_str(shape.suffix.text());
}

/// Appends `value` in decimal, zero-padded to `width` digits (at most 9).
fn push_number(out: &mut String, value: i64, width: usize) {
    let mut digits = [b'0'; 9];
    let mut rest = value;
    for slot in digits.iter_mut().take(width).rev() {
        *slot = b'0' + (rest % 10) as u8;
        rest /= 10;
    }
    out.extend(digits.iter().take(width).map(|&digit| char::from(digit)));
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

/// Days from 1970-01-01 to a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_from_march = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The proleptic Gregorian date of a day count from 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Length of a display timestamp, `YYYY-MM-DD HH:MM:SS`.
pub(crate) const DISPLAY_LEN: usize = 19;

/// Where the digits of a display timestamp sit.
const DISPLAY_DIGITS: [usize; 14] = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];

/// The display form of a timestamp text: its date and time to the second,
/// with a space between them. `None` when the text does not start with a
/// date, a `T` or a space, and a time. Only the layout is checked, so
/// `2024-13-40T25:00:00+08:00` has a display form too.
pub(crate) fn display_of_text(text: &str) -> Option<[u8; DISPLAY_LEN]> {
    let head = text.as_bytes().first_chunk::<DISPLAY_LEN>()?;
    let shaped = head[4] == b'-'
        && head[7] == b'-'
        && matches!(head[10], b'T' | b' ')
        && head[13] == b':'
        && head[16] == b':'
        && DISPLAY_DIGITS
            .iter()
            .all(|&place| head[place].is_ascii_digit());
    shaped.then(|| {
        let mut display = *head;
        display[10] = b' ';
        display
    })
}

/// The display form of a column value: what [`display_of_text`] gives for
/// its text.
pub(crate) fn display_of_nanos(nanos: i64) -> [u8; DISPLAY_LEN] {
    let seconds = nanos.div_euclid(NANOS_PER_SECOND);
    let (year, month, day) = civil_from_days(seconds.div_euclid(SECONDS_PER_DAY));
    let second_of_day = seconds.rem_euclid(SECONDS_PER_DAY);
    let mut display = *b"0000-00-00 00:00:00";
    let mut put = |at: usize, width: usize, value: i64| {
        let mut rest = value;
        for slot in display[at..at + width].iter_mut().rev() {
            *slot = b'0' + (rest.rem_euclid(10)) as u8;
            rest /= 10;
        }
    };
    put(0, 4, year);
    put(5, 2, month);
    put(8, 2, day);
    put(11, 2, second_of_day / 3_600);
    put(14, 2, second_of_day % 3_600 / 60);
    put(17, 2, second_of_day % 60);
    display
}

/// The wall-clock second a display timestamp names, counted from 1970.
/// `None` unless `text` is exactly a display timestamp of a real date and
/// time: such texts order as their seconds do, so a bound that converts can
/// be compared with column values as a number.
pub(crate) fn seconds_of_display(text: &str) -> Option<i64> {
    let head: &[u8; DISPLAY_LEN] = text.as_bytes().try_into().ok()?;
    if head[10] != b' ' || display_of_text(text).is_none() {
        return None;
    }
    let pair =
        |place: usize| i64::from(head[place] - b'0') * 10 + i64::from(head[place + 1] - b'0');
    let year = pair(0) * 100 + pair(2);
    let (month, day) = (pair(5), pair(8));
    let (hour, minute, second) = (pair(11), pair(14), pair(17));
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(days_from_civil(year, month, day) * SECONDS_PER_DAY + hour * 3_600 + minute * 60 + second)
}

/// The wall-clock second of a column value.
pub(crate) fn seconds_of_nanos(nanos: i64) -> i64 {
    nanos.div_euclid(NANOS_PER_SECOND)
}

/// How many fraction digits a column writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fraction {
    /// Always this many (0 to 9).
    Fixed(u8),
    /// The shortest of 0, 3, 6 and 9 digits that loses nothing.
    Auto,
}

/// How a whole column spells its values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColumnRule {
    pub fraction: Fraction,
    pub suffix: Suffix,
}

impl ColumnRule {
    /// The spelling this rule gives `nanos`.
    pub(crate) fn shape_for(self, nanos: i64) -> Shape {
        let digits = match self.fraction {
            Fraction::Fixed(digits) => digits,
            Fraction::Auto => auto_digits(nanos.rem_euclid(NANOS_PER_SECOND)),
        };
        Shape {
            digits,
            suffix: self.suffix,
        }
    }

    pub(crate) fn encode(self) -> [u8; 2] {
        let fraction = match self.fraction {
            Fraction::Fixed(digits) => digits,
            Fraction::Auto => AUTO_FRACTION_CODE,
        };
        [fraction, self.suffix as u8]
    }

    pub(crate) fn decode(bytes: [u8; 2]) -> Option<Self> {
        let fraction = match bytes[0] {
            digits @ 0..=9 => Fraction::Fixed(digits),
            AUTO_FRACTION_CODE => Fraction::Auto,
            _ => return None,
        };
        Some(Self {
            fraction,
            suffix: Suffix::from_code(bytes[1])?,
        })
    }
}

fn auto_digits(fraction: i64) -> u8 {
    if fraction == 0 {
        0
    } else if fraction % 1_000_000 == 0 {
        3
    } else if fraction % 1_000 == 0 {
        6
    } else {
        9
    }
}

/// Counts which rule fits the most values of one column.
#[derive(Clone, Default)]
pub(crate) struct RuleTally {
    fixed: [[u32; 10]; 3],
    auto: [u32; 3],
}

impl RuleTally {
    pub(crate) fn record(&mut self, nanos: i64, shape: Shape) {
        let suffix = shape.suffix as usize;
        if let Some(count) = self
            .fixed
            .get_mut(suffix)
            .and_then(|digits| digits.get_mut(usize::from(shape.digits)))
        {
            *count += 1;
        }
        if shape.digits == auto_digits(nanos.rem_euclid(NANOS_PER_SECOND)) {
            if let Some(count) = self.auto.get_mut(suffix) {
                *count += 1;
            }
        }
    }

    /// The rule most values follow, `None` when the column recorded none.
    /// `Auto` wins a tie: a column whose values all happen to end in zeros
    /// still reads as the shortest-exact rule adapters use.
    pub(crate) fn best(&self) -> Option<ColumnRule> {
        let mut best: Option<(u32, ColumnRule)> = None;
        let mut consider = |count: u32, rule: ColumnRule| {
            if count > 0 && best.is_none_or(|(most, _)| count > most) {
                best = Some((count, rule));
            }
        };
        for suffix in Suffix::ALL {
            consider(
                self.auto[suffix as usize],
                ColumnRule {
                    fraction: Fraction::Auto,
                    suffix,
                },
            );
        }
        for suffix in Suffix::ALL {
            for digits in 0..10u8 {
                consider(
                    self.fixed[suffix as usize][usize::from(digits)],
                    ColumnRule {
                        fraction: Fraction::Fixed(digits),
                        suffix,
                    },
                );
            }
        }
        best.map(|(_, rule)| rule)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(text: &str) -> Option<String> {
        let (nanos, shape) = parse(text)?;
        let mut out = String::new();
        format_into(nanos, shape, &mut out);
        Some(out)
    }

    #[test]
    fn adapter_spellings_round_trip() {
        for text in [
            "2024-02-29T23:59:59+00:00",
            "2024-02-29T23:59:59.123+00:00",
            "2024-02-29T23:59:59.123456+00:00",
            "2024-02-29T23:59:59.123456700+00:00",
            "1970-01-01T00:00:00Z",
            "1969-12-31T23:59:59.999999999Z",
            "2001-09-09T01:46:40.000",
            "2262-04-11T23:47:16.854775807+00:00",
            "1677-09-21T00:12:44+00:00",
            "1980-01-01T00:00:00.5",
        ] {
            assert_eq!(round_trip(text).as_deref(), Some(text), "{text}");
        }
    }

    #[test]
    fn known_instants_parse_to_their_nanoseconds() {
        assert_eq!(
            parse("1970-01-01T00:00:00Z").map(|parsed| parsed.0),
            Some(0)
        );
        assert_eq!(
            parse("2001-09-09T01:46:40+00:00").map(|parsed| parsed.0),
            Some(1_000_000_000 * NANOS_PER_SECOND)
        );
        assert_eq!(
            parse("1969-12-31T23:59:59.5").map(|parsed| parsed.0),
            Some(-NANOS_PER_SECOND / 2)
        );
    }

    #[test]
    fn other_spellings_are_left_to_the_exception_table() {
        for text in [
            "",
            "2024-02-30T00:00:00Z",
            "2023-02-29T00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-01-01 00:00:00",
            "2024-01-01t00:00:00Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:00:60Z",
            "2024-01-01T00:00:00.Z",
            "2024-01-01T00:00:00.1234567890Z",
            "2024-01-01T00:00:00+08:00",
            "2024-01-01T00:00:00z",
            "1601-01-01T00:00:00+00:00",
            "9999-12-31T23:59:59+00:00",
            "1677-09-21T00:12:43.145224193+00:00",
            "1677-09-21T00:12:43.999999999+00:00",
            "20240101T000000Z",
            "２０２４-01-01T00:00:00Z",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn rules_pick_the_majority_spelling() {
        let mut tally = RuleTally::default();
        assert_eq!(tally.best(), None);
        for text in [
            "2024-01-01T00:00:00+00:00",
            "2024-01-01T00:00:00.250+00:00",
            "2024-01-01T00:00:00.123456700+00:00",
            "2024-01-01T00:00:00.000Z",
        ] {
            let (nanos, shape) = parse(text).expect("parse");
            tally.record(nanos, shape);
        }
        let rule = tally.best().expect("rule");
        assert_eq!(
            rule,
            ColumnRule {
                fraction: Fraction::Auto,
                suffix: Suffix::PlusZero
            }
        );
        assert_eq!(ColumnRule::decode(rule.encode()), Some(rule));
        let (nanos, shape) = parse("2024-01-01T00:00:00.250+00:00").expect("parse");
        assert_eq!(rule.shape_for(nanos), shape);
        // Written with three digits although the value needs none.
        let (nanos, shape) = parse("2024-01-01T00:00:00.000+00:00").expect("parse");
        assert_ne!(rule.shape_for(nanos), shape);
    }

    #[test]
    fn fixed_width_columns_keep_their_width() {
        let mut tally = RuleTally::default();
        for text in ["2024-01-01T00:00:00.000", "2024-01-01T10:20:30.120"] {
            let (nanos, shape) = parse(text).expect("parse");
            tally.record(nanos, shape);
        }
        let rule = tally.best().expect("rule");
        assert_eq!(
            rule,
            ColumnRule {
                fraction: Fraction::Fixed(3),
                suffix: Suffix::None
            }
        );
        assert_eq!(
            Shape::from_code(rule.shape_for(0).code()),
            Some(rule.shape_for(0))
        );
        assert_eq!(ColumnRule::decode([11, 0]), None);
        assert_eq!(ColumnRule::decode([3, 9]), None);
    }
}
