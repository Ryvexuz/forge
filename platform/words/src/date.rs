//! Days, times of day and stretches of time in the way of a language.

use crate::customs;
use crate::language::Language;

/// Days and times are seconds since the start of 1970, as other programs count them too. This many
/// go up to the year 9999 and back as far.
const FARTHEST: f64 = 253_402_300_799.0;
const DAY: i64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Length {
    Short,
    Medium,
    Long,
    Full,
}

impl Length {
    /// Reads what follows `date` or `time` in a message. Times are never longer than medium.
    pub fn read(text: &str, most: Self) -> Result<Self, String> {
        let all = [
            ("short", Self::Short),
            ("medium", Self::Medium),
            ("long", Self::Long),
            ("full", Self::Full),
        ];
        let known = &all[..=most as usize];
        if text.is_empty() {
            return Ok(Self::Medium);
        }
        let found = known.iter().find(|(word, _)| *word == text);
        found.map(|(_, length)| *length).ok_or_else(|| {
            let words: Vec<_> = known.iter().map(|(word, _)| *word).collect();
            format!("`{text}` is not one of {}", words.join(", "))
        })
    }
}

/// Year, month from 1 and day from 1, for days since the start of 1970. By Howard Hinnant's
/// `civil_from_days`, which he gave to everybody.
fn civil(days: i64) -> (i64, usize, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month as usize, doy - (153 * mp + 2) / 5 + 1)
}

fn seconds(value: f64) -> Option<i64> {
    let fits = value.is_finite() && value.abs() <= FARTHEST;
    fits.then(|| value.floor() as i64)
}

pub fn write_date(value: f64, length: Length, language: &Language) -> String {
    write(
        value,
        customs::of(language.as_str()).dates[length as usize],
        language,
    )
}

pub fn write_time(value: f64, length: Length, language: &Language) -> String {
    let times = customs::of(language.as_str()).times;
    write(value, times[usize::from(length != Length::Short)], language)
}

/// Fills in a pattern such as `EEEE, d. MMMM y`.
fn write(value: f64, pattern: &str, language: &Language) -> String {
    let Some(at) = seconds(value) else {
        return "–".to_owned();
    };
    let of = customs::of(language.as_str());
    let (days, time) = (at.div_euclid(DAY), at.rem_euclid(DAY));
    let (year, month, day) = civil(days);
    // The first of January 1970 was a Thursday.
    let weekday = (days + 4).rem_euclid(7) as usize;
    let (hour, minute, second) = (time / 3600, time / 60 % 60, time % 60);
    let plain = |number: i64, digits: usize| of.digits(&format!("{number:0digits$}"));

    let mut out = String::new();
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        if c == '\'' {
            let inside = &rest[1..];
            let end = inside.find('\'').unwrap_or(inside.len());
            // Two of them stand for one.
            out += if end == 0 { "'" } else { &inside[..end] };
            rest = inside.get(end + 1..).unwrap_or_default();
            continue;
        }
        let count = rest.chars().take_while(|other| *other == c).count();
        rest = &rest[count * c.len_utf8()..];
        match c {
            'y' if count == 2 => out += &plain(year.rem_euclid(100), 2),
            'y' => out += &plain(year, count),
            'M' | 'L' if count < 3 => out += &plain(month as i64, count),
            'M' if count == 3 => out += of.months[1][month - 1],
            'M' => out += of.months[0][month - 1],
            'L' => out += of.months_alone[month - 1],
            'd' => out += &plain(day, count),
            'E' | 'c' if count < 4 => out += of.days[1][weekday],
            'E' | 'c' => out += of.days[0][weekday],
            'H' => out += &plain(hour, count),
            'h' => out += &plain((hour + 11) % 12 + 1, count),
            'm' => out += &plain(minute, count),
            's' => out += &plain(second, count),
            'a' | 'B' => out += of.halves[usize::from(hour >= 12)],
            // The era is clear without a word for it.
            'G' => rest = rest.trim_start(),
            _ => out.extend(std::iter::repeat_n(c, count)),
        }
    }
    out
}

/// A stretch of time as on a clock: `1:05` or `1:02:05`, with `digits` behind the second. What is
/// not over yet does not count, as on a stopwatch.
pub fn write_duration(value: f64, digits: u8, language: &Language) -> String {
    if !value.is_finite() || value.abs() > FARTHEST {
        return "–".to_owned();
    }
    let of = customs::of(language.as_str());
    let parts = 10_f64.powi(digits.into());
    // 0.29 * 100 is a little less than 29, but means it.
    let all = (value.abs() * parts + 1.0e-6).floor();
    let (whole, part) = ((all / parts).floor(), all % parts);
    let whole = whole as i64;
    let mut out = match whole / 3600 {
        0 => format!("{}:{:02}", whole / 60, whole % 60),
        hours => format!("{hours}:{:02}:{:02}", whole / 60 % 60, whole % 60),
    };
    if digits > 0 {
        out = format!(
            "{out}{}{part:0width$}",
            of.decimal,
            width = usize::from(digits)
        );
    }
    let sign = if value < 0.0 && all > 0.0 {
        of.minus
    } else {
        ""
    };
    of.digits(&(sign.to_owned() + &out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 22 May 1998, 15:04:05.
    const THEN: f64 = 895_849_445.0;

    fn language(tag: &str) -> Language {
        Language::new(tag).unwrap()
    }

    fn date(length: Length, tag: &str) -> String {
        write_date(THEN, length, &language(tag))
    }

    #[test]
    fn dates_look_as_they_do_there() {
        use Length::{Full, Long, Medium, Short};
        assert_eq!(date(Short, "en"), "5/22/98");
        assert_eq!(date(Medium, "en"), "May 22, 1998");
        assert_eq!(date(Medium, "en-GB"), "22 May 1998");
        assert_eq!(date(Full, "de"), "Freitag, 22. Mai 1998");
        assert_eq!(date(Short, "de"), "22.05.98");
        assert_eq!(date(Long, "fr"), "22 mai 1998");
        assert_eq!(date(Long, "es"), "22 de mayo de 1998");
        assert_eq!(date(Long, "ja"), "1998年5月22日");
        assert_eq!(date(Long, "ru"), "22 мая 1998\u{202f}г.");
        assert_eq!(date(Long, "fa"), "۲۲ مهٔ ۱۹۹۸");
        assert_eq!(date(Long, "th"), "22 พฤษภาคม 1998");
    }

    #[test]
    fn times_look_as_they_do_there() {
        let time =
            |value, length, tag| write_time(value, length, &language(tag)).replace('\u{202f}', " ");
        assert_eq!(time(THEN, Length::Short, "de"), "15:04");
        assert_eq!(time(THEN, Length::Medium, "de"), "15:04:05");
        assert_eq!(time(THEN, Length::Short, "en"), "3:04 PM");
        assert_eq!(time(0.0, Length::Short, "en"), "12:00 AM");
        assert_eq!(time(43_200.0, Length::Short, "en"), "12:00 PM");
        assert_eq!(time(f64::NAN, Length::Short, "en"), "–");
    }

    #[test]
    fn days_are_right_in_every_year() {
        for (days, is) in [
            (0, (1970, 1, 1)),
            (-1, (1969, 12, 31)),
            (11_016, (2000, 2, 29)),
            (11_017, (2000, 3, 1)),
            (-719_468, (0, 3, 1)),
            (47_540, (2100, 2, 28)),
            (47_541, (2100, 3, 1)),
        ] {
            assert_eq!(civil(days), is, "{days}");
        }
        // One day after the other for eight hundred years, by counting.
        let leap = |y: i64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let (mut year, mut month, mut day) = (1600_i64, 1_usize, 1_i64);
        for days in -135_140..157_000 {
            assert_eq!(civil(days), (year, month, day));
            let long = [
                31,
                28 + i64::from(leap(year)),
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ];
            day += 1;
            if day > long[month - 1] {
                (day, month) = (1, month + 1);
            }
            if month > 12 {
                (month, year) = (1, year + 1);
            }
        }
    }

    #[test]
    fn stretches_of_time() {
        let en = language("en");
        assert_eq!(write_duration(0.0, 0, &en), "0:00");
        assert_eq!(write_duration(65.9, 0, &en), "1:05");
        assert_eq!(write_duration(3725.0, 0, &en), "1:02:05");
        assert_eq!(write_duration(59.999, 2, &en), "0:59.99");
        assert_eq!(write_duration(0.29, 2, &en), "0:00.29");
        assert_eq!(write_duration(61.5, 3, &language("de")), "1:01,500");
        assert_eq!(write_duration(-5.0, 0, &en), "-0:05");
        assert_eq!(write_duration(65.0, 0, &language("fa")), "۱:۰۵");
        assert_eq!(write_duration(f64::INFINITY, 0, &en), "–");
    }
}
