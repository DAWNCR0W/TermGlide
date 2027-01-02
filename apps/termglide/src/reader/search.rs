//! Match offsets refer to the original text, including after a resize. A
//! lowercase mapping can expand a character, so folded offsets alone are unsafe.
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

pub(super) struct Search {
    pub(super) query: String,
    pub(super) matches: Vec<Range<usize>>,
    pub(super) current: usize,
}

fn lowercase(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

impl Search {
    pub(super) fn new(text: &str, query: String, start: usize) -> Self {
        let needle = lowercase(&query);
        let matches: Vec<_> = if needle.is_empty() {
            Vec::new()
        } else if text.is_ascii() {
            text.to_ascii_lowercase()
                .match_indices(&needle)
                .map(|(offset, hit)| offset..offset + hit.len())
                .collect()
        } else {
            let mut folded = String::with_capacity(text.len());
            let mut boundaries = Vec::new();
            for (offset, grapheme) in text.grapheme_indices(true) {
                boundaries.push((folded.len(), offset));
                folded.extend(grapheme.chars().flat_map(char::to_lowercase));
            }
            boundaries.push((folded.len(), text.len()));
            let mut hits = Vec::new();
            for (offset, hit) in folded.match_indices(&needle) {
                let first = boundaries.partition_point(|&(index, _)| index <= offset) - 1;
                let end = boundaries.partition_point(|&(index, _)| index < offset + hit.len());
                let range = boundaries[first].1..boundaries[end].1;
                if hits.last() != Some(&range) {
                    hits.push(range);
                }
            }
            hits
        };
        let index = matches.partition_point(|hit| hit.start < start);
        let current = if index < matches.len() { index } else { 0 };
        Self {
            query,
            matches,
            current,
        }
    }

    pub(super) fn selected(&self) -> Option<&Range<usize>> {
        self.matches.get(self.current)
    }

    pub(super) fn step(&mut self, backwards: bool) {
        let count = self.matches.len();
        if count > 0 {
            self.current = if backwards {
                (self.current + count - 1) % count
            } else {
                (self.current + 1) % count
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_variable_length_lowercase_back_to_whole_graphemes() {
        for (text, query, expected) in [
            ("İstanbul ÖL", "öl", "ÖL"),
            ("one İ two", "i", "İ"),
            ("한글 미리보기", "미리", "미리"),
            ("naive e\u{301}", "\u{301}", "e\u{301}"),
            ("x 👩‍💻 y", "💻", "👩‍💻"),
            ("hello WORLD", "world", "WORLD"),
        ] {
            let search = Search::new(text, query.into(), 0);
            assert_eq!(
                search.selected().map(|range| &text[range.clone()]),
                Some(expected)
            );
        }
    }
}
