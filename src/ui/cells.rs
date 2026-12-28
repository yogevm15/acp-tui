//! Text measurement in terminal cells.
//!
//! Ratatui lays text out by grapheme cluster, so everything that has to agree with it (wrapping,
//! cursor placement, selection) must measure clusters too: the width of `❤️` is not the sum of the
//! widths of its characters.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The grapheme clusters of `s` as `(byte offset, cluster, width in cells)`.
#[allow(dead_code)]
pub fn graphemes(s: &str) -> impl DoubleEndedIterator<Item = (usize, &str, usize)> {
    s.grapheme_indices(true).map(|(i, g)| (i, g, g.width()))
}

#[allow(dead_code)]
pub fn width(s: &str) -> usize {
    graphemes(s).map(|(_, _, w)| w).sum()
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
