//! Each physical blank line has one editable row at its Markdown byte offset.

use crate::Page;

/// A trailing editable row counts as a following paragraph, even before
/// the first keystroke. Use the same spacing for layout and cached heights.
pub fn ends_flow(page: &Page, source: &str, block: usize) -> bool {
    block + 1 == page.blocks.len() && !source.ends_with('\n')
}

/// Include the last caret stop after the final newline, even on blur.
pub fn trailing_lines(source: &str) -> Vec<usize> {
    let from = source.trim_end_matches(['\r', '\n']).len();
    let mut lines = Vec::new();
    if from == 0 {
        lines.push(0);
    }
    lines.extend(
        source[from..]
            .match_indices('\n')
            .map(|(i, _)| from + i + 1),
    );
    lines
}

/// Starts of blank source lines strictly before the next block. The first
/// newline ends the previous block. Each subsequent one ends an empty row.
pub fn blank_lines(source: &str, from: usize, to: usize, top: bool) -> Vec<usize> {
    let Some(gap) = source.get(from..to).filter(|_| from < to) else {
        return Vec::new();
    };
    let mut starts: Vec<usize> = Vec::new();
    if top && from == 0 && to > 0 {
        starts.push(0);
    }
    for (i, c) in gap.char_indices() {
        if c == '\n' && from + i + 1 < to {
            starts.push(from + i + 1);
        }
    }
    // Only blank lines count (a block's own last line can end in spaces).
    starts.retain(|&at| {
        source[at..]
            .split('\n')
            .next()
            .is_some_and(|line| line.trim().is_empty())
    });
    starts
}
