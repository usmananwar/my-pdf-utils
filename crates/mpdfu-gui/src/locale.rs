//! Locale-aware number, file-size, date, and time formatting.
//!
//! The UI language is English, but formatting follows the operating-system
//! locale (read through `sys-locale` in [`Locale::from_os`]): decimal and
//! grouping separators, date order, and 12/24-hour clocks change per locale
//! while the interface text stays English. [`Locale::from_tag`] is the pure
//! core used by tests, so formatting is deterministic and never depends on
//! the machine running the suite.
//!
//! Unit symbols (`kB`, `MB`, …) and 12-hour meridiem markers are formatting
//! data, not translatable UI sentences; every human sentence still comes from
//! the string bundle in [`crate::i18n`].

use std::time::SystemTime;

/// Language family that selects formatting conventions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    /// English.
    English,
    /// German.
    German,
    /// French.
    French,
    /// Spanish.
    Spanish,
    /// Italian.
    Italian,
    /// Any language without explicit conventions (falls back to English).
    Other,
}

/// Region that refines the language conventions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    /// United States.
    UnitedStates,
    /// United Kingdom.
    UnitedKingdom,
    /// Germany.
    Germany,
    /// Austria.
    Austria,
    /// France.
    France,
    /// Any other region.
    Other,
}

/// How the date components are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateStyle {
    MonthDayYear,
    DayMonthYear,
    YearMonthDay,
}

/// Resolved formatting conventions for one locale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locale {
    tag: String,
    language: Language,
    region: Region,
    decimal_separator: char,
    group_separator: char,
    date_style: DateStyle,
    date_separator: char,
    uses_twelve_hour_clock: bool,
}

impl Default for Locale {
    fn default() -> Self {
        Self::from_tag("en-US")
    }
}

impl Locale {
    /// Parse a BCP-47/POSIX-style tag such as `de-DE`, `fr_FR.UTF-8`, or `en`.
    ///
    /// Unknown languages fall back to English conventions; unknown regions
    /// keep the language defaults. Never fails.
    #[must_use]
    pub fn from_tag(tag: &str) -> Self {
        let normalized = tag.trim();
        let mut parts = normalized.split(['-', '_', '.', '@']);
        let language_part = parts.next().unwrap_or_default().to_ascii_lowercase();
        let region_part = parts.next().map(str::to_ascii_uppercase);

        let language = match language_part.as_str() {
            "de" => Language::German,
            "fr" => Language::French,
            "es" => Language::Spanish,
            "it" => Language::Italian,
            "en" => Language::English,
            _ => Language::Other,
        };
        let region = match region_part.as_deref() {
            Some("US") => Region::UnitedStates,
            Some("GB") => Region::UnitedKingdom,
            Some("DE") => Region::Germany,
            Some("AT") => Region::Austria,
            Some("FR") => Region::France,
            _ => Region::Other,
        };

        let (decimal_separator, group_separator) = match language {
            Language::German | Language::Spanish | Language::Italian => (',', '.'),
            Language::French => (',', '\u{202f}'),
            Language::English | Language::Other => ('.', ','),
        };
        let date_style = match language {
            Language::English => match region {
                Region::UnitedStates => DateStyle::MonthDayYear,
                _ => DateStyle::DayMonthYear,
            },
            Language::German | Language::French | Language::Spanish | Language::Italian => {
                DateStyle::DayMonthYear
            }
            Language::Other => DateStyle::YearMonthDay,
        };
        let date_separator = match language {
            Language::German => '.',
            Language::English if region == Region::UnitedStates => '/',
            _ => '/',
        };
        let uses_twelve_hour_clock =
            language == Language::English && region == Region::UnitedStates;

        Self {
            tag: if normalized.is_empty() {
                "en-US".to_owned()
            } else {
                normalized.to_owned()
            },
            language,
            region,
            decimal_separator,
            group_separator,
            date_style,
            date_separator,
            uses_twelve_hour_clock,
        }
    }

    /// Resolve the operating-system locale, falling back to `en-US`.
    #[must_use]
    pub fn from_os() -> Self {
        sys_locale::get_locale().map_or_else(Self::default, |tag| Self::from_tag(&tag))
    }

    /// The original tag this locale was parsed from.
    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// Language family.
    #[must_use]
    pub fn language(&self) -> Language {
        self.language
    }

    /// Region.
    #[must_use]
    pub fn region(&self) -> Region {
        self.region
    }

    /// Character used as the decimal separator.
    #[must_use]
    pub fn decimal_separator(&self) -> char {
        self.decimal_separator
    }

    /// Character used to group thousands.
    #[must_use]
    pub fn group_separator(&self) -> char {
        self.group_separator
    }

    /// Whether times render with a 12-hour clock and AM/PM marker.
    #[must_use]
    pub fn uses_twelve_hour_clock(&self) -> bool {
        self.uses_twelve_hour_clock
    }

    /// Format a non-negative integer with locale grouping.
    #[must_use]
    pub fn format_integer(&self, value: u64) -> String {
        group_digits(&value.to_string(), self.group_separator)
    }

    /// Format a number with at most `max_fraction_digits` decimals.
    ///
    /// Trailing zeros (and a trailing decimal separator) are removed.
    /// Non-finite values render as an em dash.
    #[must_use]
    pub fn format_number(&self, value: f64, max_fraction_digits: usize) -> String {
        if !value.is_finite() {
            return "–".to_owned();
        }
        let negative = value.is_sign_negative() && value != 0.0;
        let rendered = format!("{:.max_fraction_digits$}", value.abs());
        let (integer, fraction) = rendered
            .split_once('.')
            .map_or((rendered.as_str(), ""), |(a, b)| (a, b));
        let fraction = fraction.trim_end_matches('0');
        let mut out = String::new();
        if negative {
            out.push('-');
        }
        out.push_str(&group_digits(integer, self.group_separator));
        if !fraction.is_empty() {
            out.push(self.decimal_separator);
            out.push_str(fraction);
        }
        out
    }

    /// Format a byte count with binary magnitude and SI unit names
    /// (`B`, `kB`, `MB`, `GB`, `TB`), one decimal at most.
    #[must_use]
    pub fn format_file_size(&self, bytes: u64) -> String {
        const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
        let mut unit = 0_usize;
        let mut divisor: u128 = 1;
        while unit + 1 < UNITS.len() && u128::from(bytes) >= divisor * 1000 {
            divisor *= 1000;
            unit += 1;
        }
        if unit == 0 {
            return format!("{} {}", self.format_integer(bytes), UNITS[0]);
        }
        // One decimal digit, rounded half up, computed in integers.
        let mut tenths = (u128::from(bytes) * 10 + divisor / 2) / divisor;
        if tenths >= 10_000 && unit + 1 < UNITS.len() {
            unit += 1;
            divisor *= 1000;
            tenths = (u128::from(bytes) * 10 + divisor / 2) / divisor;
        }
        let whole = tenths / 10;
        let fraction = tenths % 10;
        let unit_name = UNITS.get(unit).copied().unwrap_or(UNITS[0]);
        if fraction == 0 {
            format!(
                "{} {unit_name}",
                self.format_integer(u64::try_from(whole).unwrap_or(0))
            )
        } else {
            format!(
                "{}{}{} {unit_name}",
                self.format_integer(u64::try_from(whole).unwrap_or(0)),
                self.decimal_separator,
                u8::try_from(fraction).unwrap_or(0)
            )
        }
    }

    /// Format a percentage value (already multiplied by 100).
    #[must_use]
    pub fn format_percent(&self, value: f64) -> String {
        format!("{}%", self.format_number(value, 1))
    }

    /// Format a date as `MM/DD/YYYY`, `DD.MM.YYYY`, `DD/MM/YYYY`, or
    /// `YYYY-MM-DD` depending on the locale.
    #[must_use]
    pub fn format_date(&self, parts: DateTimeParts) -> String {
        match self.date_style {
            DateStyle::MonthDayYear => format!(
                "{:02}{sep}{:02}{sep}{:04}",
                parts.month,
                parts.day,
                parts.year,
                sep = self.date_separator
            ),
            DateStyle::DayMonthYear => format!(
                "{:02}{sep}{:02}{sep}{:04}",
                parts.day,
                parts.month,
                parts.year,
                sep = self.date_separator
            ),
            DateStyle::YearMonthDay => {
                format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day)
            }
        }
    }

    /// Format a time as `h:mm AM/PM` (US English) or `HH:mm` (elsewhere).
    #[must_use]
    pub fn format_time(&self, parts: DateTimeParts) -> String {
        if self.uses_twelve_hour_clock {
            let meridiem = if parts.hour < 12 { "AM" } else { "PM" };
            let hour = parts.hour % 12;
            let hour = if hour == 0 { 12 } else { hour };
            format!("{hour}:{:02} {meridiem}", parts.minute)
        } else {
            format!("{:02}:{:02}", parts.hour, parts.minute)
        }
    }

    /// Format a date and time together.
    #[must_use]
    pub fn format_date_time(&self, parts: DateTimeParts) -> String {
        format!("{} {}", self.format_date(parts), self.format_time(parts))
    }
}

fn group_digits(digits: &str, separator: char) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(separator);
        }
        out.push(ch);
    }
    out
}

/// Calendar clock values, independent of any timezone or library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DateTimeParts {
    /// Proleptic Gregorian year.
    pub year: i32,
    /// Month, 1-12.
    pub month: u32,
    /// Day of month, 1-31.
    pub day: u32,
    /// Hour, 0-23.
    pub hour: u32,
    /// Minute, 0-59.
    pub minute: u32,
    /// Second, 0-59.
    pub second: u32,
}

impl DateTimeParts {
    /// The current local date and time.
    #[must_use]
    pub fn now_local() -> Self {
        Self::from_system_time_local(SystemTime::now())
    }

    /// Convert a [`SystemTime`] to local calendar values.
    ///
    /// Falls back to UTC when the platform cannot report a local offset
    /// (for example on Unix once other threads exist).
    #[must_use]
    pub fn from_system_time_local(time: SystemTime) -> Self {
        let datetime = time::OffsetDateTime::from(time);
        let offset = local_offset().unwrap_or(time::UtcOffset::UTC);
        Self::from_offset_datetime(datetime.to_offset(offset))
    }

    fn from_offset_datetime(datetime: time::OffsetDateTime) -> Self {
        Self {
            year: datetime.year(),
            month: u32::from(u8::from(datetime.month())),
            day: u32::from(datetime.day()),
            hour: u32::from(datetime.hour()),
            minute: u32::from(datetime.minute()),
            second: u32::from(datetime.second()),
        }
    }

    /// Convert Unix seconds (UTC) to calendar values.
    ///
    /// Uses the standard days-to-civil algorithm, so it is exact for any
    /// proleptic Gregorian date and needs no timezone database.
    #[must_use]
    pub fn from_unix_seconds(seconds: i64) -> Self {
        let days = seconds.div_euclid(86_400);
        let of_day = seconds.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        Self {
            year,
            month,
            day,
            hour: u32::try_from(of_day / 3_600).unwrap_or(0),
            minute: u32::try_from(of_day % 3_600 / 60).unwrap_or(0),
            second: u32::try_from(of_day % 60).unwrap_or(0),
        }
    }
}

/// Best-effort local UTC offset, resolved once per process.
///
/// `time` can only determine the offset on Unix while the process is
/// single-threaded; later calls yield `None` and callers fall back to UTC.
fn local_offset() -> Option<time::UtcOffset> {
    static OFFSET: std::sync::OnceLock<Option<time::UtcOffset>> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| time::UtcOffset::current_local_offset().ok())
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to (y, m, d).
#[allow(clippy::similar_names)] // names mirror the published algorithm (era/doe/yoe/doy)
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (
        i32::try_from(year).unwrap_or(1970),
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use super::{DateTimeParts, Language, Locale, Region};

    fn parts() -> DateTimeParts {
        DateTimeParts {
            year: 2026,
            month: 12,
            day: 31,
            hour: 23,
            minute: 5,
            second: 9,
        }
    }

    #[test]
    fn tags_parse_into_language_and_region() {
        let cases = [
            ("en-US", Language::English, Region::UnitedStates),
            ("en-GB", Language::English, Region::UnitedKingdom),
            ("de-DE", Language::German, Region::Germany),
            ("de_AT.UTF-8", Language::German, Region::Austria),
            ("fr-FR", Language::French, Region::France),
            ("fr", Language::French, Region::Other),
            ("C", Language::Other, Region::Other),
        ];
        for (tag, language, region) in cases {
            let locale = Locale::from_tag(tag);
            assert_eq!(locale.language(), language, "tag {tag}");
            assert_eq!(locale.region(), region, "tag {tag}");
        }
        assert_eq!(Locale::from_tag("").tag(), "en-US");
        assert_eq!(Locale::from_tag("de_DE.UTF-8").tag(), "de_DE.UTF-8");
    }

    #[test]
    fn numbers_follow_locale_separators() {
        let us = Locale::from_tag("en-US");
        let de = Locale::from_tag("de-DE");
        let fr = Locale::from_tag("fr-FR");

        assert_eq!(us.format_integer(1_234_567), "1,234,567");
        assert_eq!(de.format_integer(1_234_567), "1.234.567");
        assert_eq!(fr.format_integer(1_234_567), "1\u{202f}234\u{202f}567");
        assert_eq!(us.format_integer(0), "0");
        assert_eq!(us.format_integer(999), "999");

        assert_eq!(us.format_number(1234.5, 1), "1,234.5");
        assert_eq!(de.format_number(1234.5, 1), "1.234,5");
        assert_eq!(us.format_number(2.0, 2), "2");
        assert_eq!(de.format_number(-0.25, 2), "-0,25");
        assert_eq!(us.format_number(f64::NAN, 2), "–");
        assert_eq!(us.format_percent(125.0), "125%");
        assert_eq!(de.format_percent(12.5), "12,5%");
    }

    #[test]
    fn file_sizes_use_magnitudes_and_locale_decimals() {
        let us = Locale::from_tag("en-US");
        let de = Locale::from_tag("de-DE");
        assert_eq!(us.format_file_size(0), "0 B");
        assert_eq!(us.format_file_size(999), "999 B");
        assert_eq!(us.format_file_size(1_500), "1.5 kB");
        assert_eq!(de.format_file_size(1_500), "1,5 kB");
        assert_eq!(us.format_file_size(2_000_000), "2 MB");
        assert_eq!(de.format_file_size(2_000_000), "2 MB");
        assert_eq!(us.format_file_size(1_234_567), "1.2 MB");
        assert_eq!(us.format_file_size(999_950), "1 MB");
    }

    #[test]
    fn dates_and_times_follow_locale_order_and_clock() {
        let us = Locale::from_tag("en-US");
        let de = Locale::from_tag("de-DE");
        let fr = Locale::from_tag("fr-FR");

        assert_eq!(us.format_date(parts()), "12/31/2026");
        assert_eq!(de.format_date(parts()), "31.12.2026");
        assert_eq!(fr.format_date(parts()), "31/12/2026");

        assert_eq!(us.format_time(parts()), "11:05 PM");
        assert_eq!(de.format_time(parts()), "23:05");
        assert_eq!(fr.format_time(parts()), "23:05");

        assert_eq!(us.format_date_time(parts()), "12/31/2026 11:05 PM");
        assert_eq!(de.format_date_time(parts()), "31.12.2026 23:05");

        let midnight = DateTimeParts {
            hour: 0,
            minute: 0,
            ..parts()
        };
        assert_eq!(us.format_time(midnight), "12:00 AM");
        let noon = DateTimeParts {
            hour: 12,
            minute: 30,
            ..parts()
        };
        assert_eq!(us.format_time(noon), "12:30 PM");
    }

    #[test]
    fn unix_seconds_convert_to_calendar_parts() {
        let cases = [
            (0, 1970, 1, 1, 0, 0, 0),
            (946_684_800, 2000, 1, 1, 0, 0, 0),
            (1_709_164_800, 2024, 2, 29, 0, 0, 0),
            (1_735_689_599, 2024, 12, 31, 23, 59, 59),
        ];
        for (seconds, year, month, day, hour, minute, second) in cases {
            let got = DateTimeParts::from_unix_seconds(seconds);
            assert_eq!(
                (
                    got.year, got.month, got.day, got.hour, got.minute, got.second
                ),
                (year, month, day, hour, minute, second),
                "unix {seconds}"
            );
        }
        // Pre-epoch dates work through euclidean division.
        let before = DateTimeParts::from_unix_seconds(-1);
        assert_eq!((before.year, before.month, before.day), (1969, 12, 31));
    }
}
