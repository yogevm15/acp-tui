//! Text measurement in terminal cells.
//!
//! Ratatui lays text out by grapheme cluster, so everything that has to agree with it (wrapping,
//! cursor placement, selection) must measure clusters too: the width of `❤️` is not the sum of the
//! widths of its characters.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The grapheme clusters of `s` as `(byte offset, cluster, width in cells)`.
pub fn graphemes(s: &str) -> impl DoubleEndedIterator<Item = (usize, &str, usize)> {
    s.grapheme_indices(true).map(|(i, g)| (i, g, g.width()))
}

pub fn width(s: &str) -> usize {
    graphemes(s).map(|(_, _, w)| w).sum()
}

/// Splits a line into rows of at most `max` cells. There is always at least one row.
pub fn split(s: &str, max: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for (_, cluster, w) in graphemes(s) {
        if used > 0 && used + w > max {
            rows.push(String::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push_str(cluster);
        }
        used += w;
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_clusters() {
        assert_eq!(width("abc"), 3);
        assert_eq!(width("日本"), 4);
        assert_eq!(width("❤️"), 2);
        assert_eq!(width("👩‍👩‍👧"), 2);
        assert_eq!(
            graphemes("a❤️b").map(|(i, ..)| i).collect::<Vec<_>>(),
            [0, 1, 7]
        );
    }
}
