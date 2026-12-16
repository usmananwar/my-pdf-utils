//! Placeholder expansion and date formatting for headers, footers, and page
//! numbers.
//!
//! Templates use `{name}` placeholders:
//!
//! | Placeholder | Value |
//! | --- | --- |
//! | `{page}` | displayed page number (start value + page offset) |
//! | `{pages}` | displayed number of the last page |
//! | `{date}` | current UTC date, `YYYY-MM-DD` |
//! | `{date:%Y-%m-%d %H:%M}` | current UTC date/time with `%Y %m %d %H %M %S %%` |
//! | `{filename}` | input file name including its extension |
//! | `{stem}` | input file name without extension |
//! | `{title}` | document title from the information dictionary, if any |
//!
//! Unknown placeholders are left verbatim, and `{{`/`}}` write literal
//! braces. Dates are UTC on purpose: the output then does not depend on the
//! machine's time zone, and `--deterministic` pins the clock to
//! [`DateTime::DETERMINISTIC`].

/// A UTC date and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DateTime {
    /// Four-digit year.
    pub year: i32,
    /// Month, 1-12.
    pub month: u32,
    /// Day, 1-31.
    pub day: u32,
    /// Hour, 0-23.
    pub hour: u32,
    /// Minute, 0-59.
    pub minute: u32,
    /// Second, 0-59.
    pub second: u32,
}

impl DateTime {
    /// Fixed date used in deterministic mode (`2000-01-01T00:00:00Z`).
    pub const DETERMINISTIC: Self = Self {
        year: 2000,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
    };

    /// Convert Unix seconds (UTC) to a calendar date.
    ///
    /// Uses the civil-from-days algorithm so no calendar crate is needed;
    /// dates before 1970 are handled too.
    #[must_use]
    #[allow(
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        reason = "day and time-of-day values are small and non-negative after rem_euclid"
    )]
    pub fn from_unix_seconds(seconds: i64) -> Self {
        let days = seconds.div_euclid(86_400);
        let of_day = seconds.rem_euclid(86_400) as u64;
        let (year, month, day) = civil_from_days(days);
        Self {
            year,
            month,
            day,
            hour: u32::try_from(of_day / 3600).unwrap_or(0),
            minute: u32::try_from((of_day % 3600) / 60).unwrap_or(0),
            second: u32::try_from(of_day % 60).unwrap_or(0),
        }
    }

    /// Current UTC time (clamped to the epoch if the system clock is
    /// before it).
    #[must_use]
    pub fn now_utc() -> Self {
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| {
                i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
            });
        Self::from_unix_seconds(seconds)
    }

    /// Format with `%Y %m %d %H %M %S` tokens; `%%` is a literal percent
    /// and unknown tokens are kept as written.
    #[must_use]
    pub fn format(&self, pattern: &str) -> String {
        use std::fmt::Write as _;

        let mut out = String::with_capacity(pattern.len() + 8);
        let mut chars = pattern.chars();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some('Y') => {
                    let _ = write!(out, "{:04}", self.year);
                }
                Some('m') => {
                    let _ = write!(out, "{:02}", self.month);
                }
                Some('d') => {
                    let _ = write!(out, "{:02}", self.day);
                }
                Some('H') => {
                    let _ = write!(out, "{:02}", self.hour);
                }
                Some('M') => {
                    let _ = write!(out, "{:02}", self.minute);
                }
                Some('S') => {
                    let _ = write!(out, "{:02}", self.second);
                }
                Some('%') | None => out.push('%'),
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
            }
        }
        out
    }

    /// Default date form `YYYY-MM-DD`.
    #[must_use]
    pub fn date(&self) -> String {
        self.format("%Y-%m-%d")
    }
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::similar_names,
    reason = "the algorithm's standard names (era/doe/yoe/doy) and small bounded day counts"
)]
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (
        i32::try_from(year).unwrap_or(0),
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

/// Clock supplying the date placeholders.
pub trait Clock: Send + Sync {
    /// The current instant.
    fn now(&self) -> DateTime;
}

/// Real system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime {
        DateTime::now_utc()
    }
}

/// Clock pinned to one instant (tests and deterministic mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedClock {
    /// The instant every call returns.
    pub at: DateTime,
}

impl FixedClock {
    /// A clock returning `at`.
    #[must_use]
    pub fn new(at: DateTime) -> Self {
        Self { at }
    }

    /// The deterministic clock (`2000-01-01T00:00:00Z`).
    #[must_use]
    pub fn deterministic() -> Self {
        Self {
            at: DateTime::DETERMINISTIC,
        }
    }
}

impl Clock for FixedClock {
    fn now(&self) -> DateTime {
        self.at
    }
}

/// Values available to a template.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceholderValues {
    /// Displayed page number.
    pub page: Option<u32>,
    /// Displayed number of the last page.
    pub pages: Option<u32>,
    /// Current date/time.
    pub date: Option<DateTime>,
    /// Input file name including its extension.
    pub filename: Option<String>,
    /// Input file name without extension.
    pub stem: Option<String>,
    /// Document title.
    pub title: Option<String>,
}

impl PlaceholderValues {
    /// Values for one page of a document.
    #[must_use]
    pub fn for_page(
        page: u32,
        pages: u32,
        date: DateTime,
        input: &std::path::Path,
        title: Option<String>,
    ) -> Self {
        let filename = input
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let stem = input
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned());
        Self {
            page: Some(page),
            pages: Some(pages),
            date: Some(date),
            filename,
            stem,
            title,
        }
    }
}

/// Expand `{name}` placeholders in `template`.
///
/// Known placeholders with no value (for example `{title}` on a document
/// without a title) expand to an empty string; unknown placeholders are
/// kept verbatim. `{{` and `}}` produce literal braces.
#[must_use]
pub fn expand_placeholders(template: &str, values: &PlaceholderValues) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(index) = rest.find(['{', '}']) {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        if let Some(stripped) = tail.strip_prefix("{{") {
            out.push('{');
            rest = stripped;
            continue;
        }
        if let Some(stripped) = tail.strip_prefix("}}") {
            out.push('}');
            rest = stripped;
            continue;
        }
        if let Some(stripped) = tail.strip_prefix('{') {
            if let Some(end) = stripped.find('}') {
                out.push_str(&resolve(&stripped[..end], values));
                rest = &stripped[end + 1..];
                continue;
            }
            out.push('{');
            rest = stripped;
            continue;
        }
        out.push('}');
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

fn resolve(inner: &str, values: &PlaceholderValues) -> String {
    match inner {
        "page" => values
            .page
            .map(|value| value.to_string())
            .unwrap_or_default(),
        "pages" => values
            .pages
            .map(|value| value.to_string())
            .unwrap_or_default(),
        "date" => values.date.map(|date| date.date()).unwrap_or_default(),
        "filename" => values.filename.clone().unwrap_or_default(),
        "stem" => values.stem.clone().unwrap_or_default(),
        "title" => values.title.clone().unwrap_or_default(),
        other => match other.strip_prefix("date:") {
            Some(pattern) => values
                .date
                .map(|date| date.format(pattern))
                .unwrap_or_default(),
            None => format!("{{{other}}}"),
        },
    }
}

/// Render a page-number template for one page.
///
/// `start` is the number shown on page 1; `{pages}` is the number of the
/// document's last page.
#[must_use]
pub fn page_number_text(format: &str, page: u32, document_pages: u32, start: u32) -> String {
    let displayed = start.saturating_add(page.saturating_sub(1));
    let last = start.saturating_add(document_pages.saturating_sub(1));
    let values = PlaceholderValues {
        page: Some(displayed),
        pages: Some(last),
        ..PlaceholderValues::default()
    };
    expand_placeholders(format, &values)
}

#[cfg(test)]
mod tests {
    use super::{
        Clock, DateTime, FixedClock, PlaceholderValues, expand_placeholders, page_number_text,
    };

    #[test]
    fn unix_seconds_convert_to_civil_dates() {
        assert_eq!(
            DateTime::from_unix_seconds(0),
            DateTime {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0
            }
        );
        let leap = DateTime::from_unix_seconds(951_782_400); // 2000-02-29
        assert_eq!((leap.year, leap.month, leap.day), (2000, 2, 29));
        let earlier = DateTime::from_unix_seconds(-86_400);
        assert_eq!((earlier.year, earlier.month, earlier.day), (1969, 12, 31));
    }

    #[test]
    fn format_tokens_expand_and_unknown_tokens_stay() {
        let date = DateTime {
            year: 2026,
            month: 3,
            day: 7,
            hour: 9,
            minute: 5,
            second: 2,
        };
        assert_eq!(date.format("%Y-%m-%d"), "2026-03-07");
        assert_eq!(date.format("%H:%M:%S"), "09:05:02");
        assert_eq!(date.format("100%% %q"), "100% %q");
        assert_eq!(date.date(), "2026-03-07");
    }

    #[test]
    fn placeholders_expand_per_page_and_leave_unknown_ones() {
        let values = PlaceholderValues {
            page: Some(3),
            pages: Some(9),
            date: Some(DateTime::DETERMINISTIC),
            filename: Some("report.pdf".to_owned()),
            stem: Some("report".to_owned()),
            title: Some("Quarterly report".to_owned()),
        };
        assert_eq!(
            expand_placeholders("{page}/{pages} {date} {filename} {stem} {title}", &values),
            "3/9 2000-01-01 report.pdf report Quarterly report"
        );
        assert_eq!(
            expand_placeholders("{date:%d.%m.%Y} {unknown} {{literal}}", &values),
            "01.01.2000 {unknown} {literal}"
        );
        let empty = PlaceholderValues::default();
        assert_eq!(expand_placeholders("[{title}]", &empty), "[]");
    }

    #[test]
    fn page_numbers_honour_start_and_total() {
        assert_eq!(page_number_text("{page}/{pages}", 1, 5, 1), "1/5");
        assert_eq!(page_number_text("{page}/{pages}", 5, 5, 1), "5/5");
        assert_eq!(page_number_text("Page {page}", 2, 5, 10), "Page 11");
        assert_eq!(page_number_text("{page}/{pages}", 1, 5, 10), "10/14");
    }

    #[test]
    fn fixed_clock_is_stable() {
        let clock = FixedClock::deterministic();
        assert_eq!(clock.now(), DateTime::DETERMINISTIC);
        assert_eq!(clock.now().date(), "2000-01-01");
    }
}
