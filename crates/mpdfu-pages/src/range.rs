//! Shared 1-based page-range parser for the page tools.
//!
//! Accepted forms, comma separated (whitespace around items is ignored):
//!
//! - `all` - every page of the document;
//! - `N` - one page;
//! - `N-M` - an inclusive range (`N <= M`);
//! - `N-last` or `N-` - from `N` to the last page;
//! - `last` - the last page.
//!
//! Numbers are validated against the document's page count, so an
//! out-of-range selection is a usage error before anything is opened for
//! writing. The parser preserves item order and repeats (`1,1,2` stays
//! `[1, 1, 2]`); callers that need a set deduplicate themselves.

use mpdfu_runtime::{MpdfuError, Result};

/// Parse `text` against a document with `page_count` pages.
///
/// # Errors
/// Usage error (exit 2) for an empty range, an unknown keyword, a
/// non-numeric or zero page number, a reversed range, or a page beyond
/// `page_count`.
pub fn parse_page_range(text: &str, page_count: u32) -> Result<Vec<u32>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(MpdfuError::usage(
            "empty page range; write pages like '1-3,5,last'",
        ));
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return Ok((1..=page_count).collect());
    }
    if page_count == 0 {
        return Err(MpdfuError::usage(
            "the document has no pages to select from",
        ));
    }
    let mut out: Vec<u32> = Vec::new();
    for item in trimmed.split(',') {
        let item = item.trim();
        if item.is_empty() {
            return Err(MpdfuError::usage(format!(
                "empty item in page range '{trimmed}'; expected forms like '1-3,5,last'"
            )));
        }
        if let Some((start, end)) = item.split_once('-') {
            let start = parse_number(start.trim(), page_count)?;
            let end_text = end.trim();
            let end = if end_text.is_empty() || end_text.eq_ignore_ascii_case("last") {
                page_count
            } else {
                parse_number(end_text, page_count)?
            };
            if start > end {
                return Err(MpdfuError::usage(format!(
                    "page range '{item}' is reversed; the first page must not be after the last"
                )));
            }
            out.extend(start..=end);
        } else {
            out.push(parse_number(item, page_count)?);
        }
    }
    Ok(out)
}

fn parse_number(text: &str, page_count: u32) -> Result<u32> {
    if text.eq_ignore_ascii_case("last") {
        return Ok(page_count);
    }
    let number: u32 = text.parse().map_err(|_| {
        MpdfuError::usage(format!(
            "'{text}' is not a page number; use a number, a range like 1-3, or 'last'"
        ))
    })?;
    if number == 0 {
        return Err(MpdfuError::usage(
            "page numbers start at 1; 0 is not a page",
        ));
    }
    if number > page_count {
        return Err(MpdfuError::usage(format!(
            "page {number} is out of range; the document has {page_count} page(s)"
        )));
    }
    Ok(number)
}

/// Deduplicate preserving first-seen order.
#[must_use]
pub fn dedup(numbers: &[u32]) -> Vec<u32> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for number in numbers {
        if seen.insert(*number) {
            out.push(*number);
        }
    }
    out
}

/// Split a selection into maximal continuous ascending series
/// (`1-3,7,9-11` -> `[[1,2,3],[7],[9,10,11]]`). Repeated or descending
/// items start a new series.
#[must_use]
pub fn continuous_series(numbers: &[u32]) -> Vec<Vec<u32>> {
    let mut series: Vec<Vec<u32>> = Vec::new();
    for number in numbers {
        match series.last_mut() {
            Some(current)
                if current
                    .last()
                    .copied()
                    .is_some_and(|last| *number == last + 1) =>
            {
                current.push(*number);
            }
            _ => series.push(vec![*number]),
        }
    }
    series
}

#[cfg(test)]
mod tests {
    use super::{continuous_series, dedup, parse_page_range};

    fn range(text: &str, count: u32) -> Vec<u32> {
        parse_page_range(text, count).unwrap_or_default()
    }

    #[test]
    fn parses_numbers_ranges_keywords_and_repeats() {
        assert_eq!(range("1", 10), vec![1]);
        assert_eq!(range("1-3", 10), vec![1, 2, 3]);
        assert_eq!(range("1-3,5,8-10", 10), vec![1, 2, 3, 5, 8, 9, 10]);
        assert_eq!(range("last", 4), vec![4]);
        assert_eq!(range("2-last", 4), vec![2, 3, 4]);
        assert_eq!(range("2-", 4), vec![2, 3, 4]);
        assert_eq!(range("all", 3), vec![1, 2, 3]);
        assert_eq!(range(" 1 , 2 ", 3), vec![1, 2]);
        assert_eq!(range("1,1,2", 3), vec![1, 1, 2]);
    }

    #[test]
    fn rejects_malformed_selections_as_usage_errors() {
        for (text, count) in [
            ("", 3),
            ("0", 3),
            ("4", 3),
            ("3-1", 3),
            ("1-4", 3),
            ("x", 3),
            ("1,,2", 3),
            ("1-2-3", 3),
        ] {
            let result = parse_page_range(text, count);
            assert!(result.is_err(), "{text:?} must be rejected");
            if let Err(err) = result {
                assert_eq!(err.exit_code(), 2, "{text:?}");
            }
        }
    }

    #[test]
    fn dedup_and_series_behave() {
        assert_eq!(dedup(&[3, 1, 3, 2, 1]), vec![3, 1, 2]);
        assert_eq!(
            continuous_series(&[1, 2, 3, 7, 9, 10, 11]),
            vec![vec![1, 2, 3], vec![7], vec![9, 10, 11]]
        );
        assert_eq!(continuous_series(&[2, 2, 3]), vec![vec![2], vec![2, 3]]);
        assert!(continuous_series(&[]).is_empty());
    }
}
