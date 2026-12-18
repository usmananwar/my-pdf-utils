//! Text search shared by the PDF, ePub, and comic readers.
//!
//! Matching is literal text (no regular expressions), optionally
//! case-insensitive and whole-word. Case-insensitive matching keeps a byte
//! map back to the original text so highlights and snippets refer to the
//! source, not the folded copy. Results are capped so a hostile document
//! cannot force unbounded memory.

use mpdfu_engine::PageBox;

/// Upper bound on stored matches per search.
pub const MAX_SEARCH_MATCHES: usize = 5000;

/// Characters considered part of a word for whole-word matching.
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// How a query is matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchOptions {
    /// Distinguish upper and lower case.
    pub case_sensitive: bool,
    /// Only match whole words.
    pub whole_word: bool,
    /// Restrict to the current page/chapter.
    pub current_page_only: bool,
}

/// One matched byte span in the original text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextMatch {
    /// Start byte offset.
    pub start: usize,
    /// End byte offset (exclusive).
    pub end: usize,
}

/// Fold `text` to lowercase while recording, for every byte of the folded
/// string, the byte offset of the original character it came from.
fn fold_lowercase(text: &str) -> (String, Vec<usize>) {
    let mut folded = String::with_capacity(text.len());
    let mut origins = Vec::with_capacity(text.len());
    for (index, ch) in text.char_indices() {
        for lower in ch.to_lowercase() {
            let before = folded.len();
            folded.push(lower);
            let added = folded.len() - before;
            origins.extend(std::iter::repeat_n(index, added));
        }
    }
    (folded, origins)
}

/// Every literal occurrence of `needle` in `haystack`, honouring the
/// options. Overlapping occurrences are not reported twice.
#[must_use]
pub fn find_matches(haystack: &str, needle: &str, options: &SearchOptions) -> Vec<TextMatch> {
    if needle.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    let (haystack_folded, origins) = if options.case_sensitive {
        (haystack.to_owned(), (0..haystack.len()).collect())
    } else {
        fold_lowercase(haystack)
    };
    let needle_folded = if options.case_sensitive {
        needle.to_owned()
    } else {
        needle.to_lowercase()
    };
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(relative) = haystack_folded
        .get(from..)
        .and_then(|tail| tail.find(&needle_folded))
    {
        let start_folded = from + relative;
        let end_folded = start_folded + needle_folded.len();
        let start = origins.get(start_folded).copied().unwrap_or(0);
        let end = if end_folded >= origins.len() {
            haystack.len()
        } else {
            origins.get(end_folded).copied().unwrap_or(haystack.len())
        };
        let whole_word_ok = !options.whole_word || {
            let before = haystack[..start].chars().next_back();
            let after = haystack[end..].chars().next();
            !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
        };
        if whole_word_ok && end > start {
            out.push(TextMatch { start, end });
        }
        from = end_folded.max(start_folded + 1);
        if out.len() >= MAX_SEARCH_MATCHES {
            break;
        }
    }
    out
}

/// A short snippet around a match, on character boundaries, with ellipses
/// when text was trimmed.
#[must_use]
pub fn snippet(text: &str, start: usize, end: usize, radius: usize) -> String {
    let start = floor_char_boundary(text, start.min(text.len()));
    let end = ceil_char_boundary(text, end.min(text.len())).max(start);
    let mut from = start.saturating_sub(radius);
    while from > 0 && !text.is_char_boundary(from) {
        from -= 1;
    }
    let mut to = end.saturating_add(radius).min(text.len());
    while to < text.len() && !text.is_char_boundary(to) {
        to += 1;
    }
    let mut out = String::new();
    if from > 0 {
        out.push('…');
    }
    out.push_str(text.get(from..to).unwrap_or(""));
    if to < text.len() {
        out.push('…');
    }
    out
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// One search hit with its location and display text.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchMatch {
    /// 1-based page or chapter number the match is on.
    pub page: u32,
    /// Highlight rectangle in page coordinates, when the source has one.
    pub rect: Option<PageBox>,
    /// Surrounding text for the result list.
    pub snippet: String,
}

/// Ordered search results with a current selection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResults {
    matches: Vec<SearchMatch>,
    current: Option<usize>,
    truncated: bool,
}

impl SearchResults {
    /// Empty results.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one match, marking the list truncated at the cap.
    pub fn push(&mut self, item: SearchMatch) -> bool {
        if self.matches.len() >= MAX_SEARCH_MATCHES {
            self.truncated = true;
            return false;
        }
        self.matches.push(item);
        if self.current.is_none() {
            self.current = Some(0);
        }
        true
    }

    /// Number of stored matches.
    #[must_use]
    pub fn len(&self) -> usize {
        self.matches.len()
    }

    /// Whether nothing matched.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }

    /// Whether the cap stopped the search early.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// All matches in document order.
    #[must_use]
    pub fn matches(&self) -> &[SearchMatch] {
        &self.matches
    }

    /// Index of the selected match.
    #[must_use]
    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    /// The selected match.
    #[must_use]
    pub fn current(&self) -> Option<&SearchMatch> {
        self.current.and_then(|index| self.matches.get(index))
    }

    /// Select a match by index.
    pub fn set_current(&mut self, index: usize) -> bool {
        if index < self.matches.len() {
            self.current = Some(index);
            true
        } else {
            false
        }
    }

    /// Move to the next match, wrapping. Returns the selected match.
    pub fn next_match(&mut self) -> Option<&SearchMatch> {
        if self.matches.is_empty() {
            return None;
        }
        let next = match self.current {
            Some(index) => (index + 1) % self.matches.len(),
            None => 0,
        };
        self.current = Some(next);
        self.matches.get(next)
    }

    /// Move to the previous match, wrapping. Returns the selected match.
    pub fn previous_match(&mut self) -> Option<&SearchMatch> {
        if self.matches.is_empty() {
            return None;
        }
        let previous = match self.current {
            Some(0) | None => self.matches.len().saturating_sub(1),
            Some(index) => index - 1,
        };
        self.current = Some(previous);
        self.matches.get(previous)
    }

    /// Matches on one page.
    pub fn on_page(&self, page: u32) -> impl Iterator<Item = &SearchMatch> {
        self.matches.iter().filter(move |item| item.page == page)
    }

    /// Human-readable count: matches found plus a truncation marker.
    #[must_use]
    pub fn count_text(&self) -> String {
        if self.truncated {
            format!("{}+", self.matches.len())
        } else {
            self.matches.len().to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SearchMatch, SearchOptions, SearchResults, find_matches};

    fn options(case_sensitive: bool, whole_word: bool) -> SearchOptions {
        SearchOptions {
            case_sensitive,
            whole_word,
            current_page_only: false,
        }
    }

    #[test]
    fn case_sensitive_and_insensitive_matching() {
        let text = "Page page PAGE";
        let sensitive = find_matches(text, "page", &options(true, false));
        assert_eq!(sensitive.len(), 1);
        let insensitive = find_matches(text, "page", &options(false, false));
        assert_eq!(insensitive.len(), 3);
        assert_eq!(insensitive[0].start, 0);
        assert_eq!(insensitive[1].start, 5);
        assert_eq!(insensitive[2].start, 10);
    }

    #[test]
    fn whole_word_rejects_substrings() {
        let text = "cat catalog cat_ cat.";
        let matches = find_matches(text, "cat", &options(true, true));
        assert_eq!(matches.len(), 2, "standalone words only: {matches:?}");
        assert_eq!(matches[0].start, 0);
        assert_eq!(matches[1].start, 17);
    }

    #[test]
    fn unicode_folding_keeps_original_offsets() {
        let text = "École école";
        let matches = find_matches(text, "école", &options(false, false));
        assert_eq!(matches.len(), 2);
        for item in matches {
            assert!(text.get(item.start..item.end).is_some());
        }
    }

    #[test]
    fn empty_inputs_match_nothing() {
        assert!(find_matches("", "x", &options(false, false)).is_empty());
        assert!(find_matches("x", "", &options(false, false)).is_empty());
    }

    #[test]
    fn snippets_stay_on_character_boundaries() {
        let text = "αβγ the needle δεζ";
        let start = text.find("needle").unwrap_or(0);
        let end = start + "needle".len();
        let cut = super::snippet(text, start, end, 3);
        assert!(cut.contains("needle"));
        assert!(cut.chars().all(|ch| ch != '\u{FFFD}'));
        let clipped = super::snippet(text, start, end, 100);
        assert_eq!(clipped, text);
        let mid = super::snippet("é", 0, 2, 0);
        assert!(!mid.is_empty());
    }

    #[test]
    fn results_navigate_with_wrap_around() {
        let mut results = SearchResults::new();
        assert!(results.next_match().is_none());
        for page in 1..=3 {
            results.push(SearchMatch {
                page,
                rect: None,
                snippet: format!("match {page}"),
            });
        }
        assert_eq!(results.len(), 3);
        assert_eq!(results.current().map(|item| item.page), Some(1));
        assert_eq!(results.next_match().map(|item| item.page), Some(2));
        assert_eq!(results.next_match().map(|item| item.page), Some(3));
        assert_eq!(results.next_match().map(|item| item.page), Some(1));
        assert_eq!(results.previous_match().map(|item| item.page), Some(3));
        assert!(results.set_current(1));
        assert!(!results.set_current(9));
        assert_eq!(results.on_page(2).count(), 1);
        assert_eq!(results.count_text(), "3");
    }

    #[test]
    fn results_cap_and_report_truncation() {
        let mut results = SearchResults::new();
        for index in 0..super::MAX_SEARCH_MATCHES {
            assert!(results.push(SearchMatch {
                page: u32::try_from(index % 7 + 1).unwrap_or(1),
                rect: None,
                snippet: String::new(),
            }));
        }
        assert!(!results.truncated());
        assert!(!results.push(SearchMatch {
            page: 1,
            rect: None,
            snippet: String::new(),
        }));
        assert!(results.truncated());
        assert_eq!(results.len(), super::MAX_SEARCH_MATCHES);
        assert_eq!(
            results.count_text(),
            format!("{}+", super::MAX_SEARCH_MATCHES)
        );
    }
}
