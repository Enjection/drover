//! Turning one frame into the changes since the last one.
//!
//! A [`FrameData`] costs about 8.3 bytes per cell and is sent whole every time
//! anything on screen moves. Over a unix socket that is free. Over the ssh
//! tunnel federation runs on it means a 200x50 pane spends 83 KB to report a
//! single typed character, which is roughly a thousand times what a terminal
//! multiplexer sends for the same keystroke.
//!
//! Two things account for nearly all of the traffic, and each needs its own
//! answer:
//!
//! - **Small edits.** Typing, a cursor moving, a spinner ticking. A list of the
//!   cells that changed covers these, and there are usually very few.
//! - **Scrolling.** Output arriving pushes every row up one, so every cell
//!   differs and a cell list is no better than the whole frame. A row shift
//!   describes it in one number, which is what the scroll-region escapes a
//!   terminal already has are for.
//!
//! The two compose: shift first, then patch what still differs. Both ends run
//! [`shift_rows`], so the vacated rows agree by construction rather than by two
//! implementations happening to match.

use crate::protocol::{CellData, CellPatch, FrameData, FrameDelta};

/// What fills a row that scrolling moved out of the frame.
///
/// Only ever seen when the true content of a vacated row is also blank, since
/// anything else is corrected by the patch that follows. Sharing one definition
/// between diff and apply is what makes that guarantee hold.
fn vacated_cell() -> CellData {
    CellData {
        symbol: " ".to_owned(),
        // Reset, not black: this is an untouched cell, not a painted one.
        fg: 0,
        bg: 0,
        modifier: 0,
        skip: false,
        hyperlink: None,
    }
}

/// Moves every row `scroll` places, positive being up, and blanks the rest.
pub(crate) fn shift_rows(
    cells: &[CellData],
    width: u16,
    height: u16,
    scroll: i32,
) -> Vec<CellData> {
    let width = width as usize;
    let height = height as usize;
    if scroll == 0 || width == 0 || height == 0 {
        return cells.to_vec();
    }
    let blank = vacated_cell();
    let mut shifted = Vec::with_capacity(width * height);
    for row in 0..height {
        // A row's new content comes from `row + scroll` in the old frame.
        let source = row as i64 + scroll as i64;
        if source >= 0 && (source as usize) < height {
            let start = source as usize * width;
            shifted.extend_from_slice(&cells[start..start + width]);
        } else {
            shifted.extend(std::iter::repeat_n(blank.clone(), width));
        }
    }
    shifted
}

/// A row's contents, condensed so shifts can be searched for cheaply.
fn row_hash(cells: &[CellData]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for cell in cells {
        cell.symbol.hash(&mut hasher);
        cell.fg.hash(&mut hasher);
        cell.bg.hash(&mut hasher);
        cell.modifier.hash(&mut hasher);
        cell.skip.hash(&mut hasher);
        cell.hyperlink.hash(&mut hasher);
    }
    hasher.finish()
}

fn row_hashes(cells: &[CellData], width: usize, height: usize) -> Vec<u64> {
    (0..height)
        .map(|row| row_hash(&cells[row * width..(row + 1) * width]))
        .collect()
}

/// The shift that lines up the most rows, or zero when none beats staying put.
///
/// Only ever an optimisation: whichever shift comes back, the cells that still
/// differ afterwards are sent, so a poor guess costs bytes and never
/// correctness. That is why an approximate search over row hashes is enough.
fn detect_scroll(previous: &[CellData], next: &[CellData], width: u16, height: u16) -> i32 {
    let width = width as usize;
    let height = height as usize;
    if width == 0 || height < 2 {
        return 0;
    }
    let previous_rows = row_hashes(previous, width, height);
    let next_rows = row_hashes(next, width, height);

    let matches_at = |shift: i32| -> usize {
        (0..height)
            .filter(|row| {
                let source = *row as i64 + shift as i64;
                source >= 0
                    && (source as usize) < height
                    && next_rows[*row] == previous_rows[source as usize]
            })
            .count()
    };

    let unshifted = matches_at(0);
    if unshifted == height {
        return 0;
    }

    let mut best_shift = 0;
    let mut best_matches = unshifted;
    let limit = (height - 1) as i32;
    for shift in -limit..=limit {
        if shift == 0 {
            continue;
        }
        let matches = matches_at(shift);
        // Strictly better, so staying put wins ties. A pane of mostly blank
        // rows has many equally good shifts and none of them help.
        if matches > best_matches {
            best_matches = matches;
            best_shift = shift;
        }
    }
    best_shift
}

/// Describes `next` as changes to `previous`.
///
/// Returns `None` when the two cannot be related — different sizes, or a
/// baseline whose cell count does not match its own dimensions — leaving the
/// caller to send a full frame instead.
pub(crate) fn diff(previous: &FrameData, next: &FrameData) -> Option<FrameDelta> {
    if previous.width != next.width || previous.height != next.height {
        return None;
    }
    let width = next.width as usize;
    let height = next.height as usize;
    let expected = width.checked_mul(height)?;
    if previous.cells.len() != expected || next.cells.len() != expected {
        return None;
    }

    let scroll = detect_scroll(&previous.cells, &next.cells, next.width, next.height);
    let base = shift_rows(&previous.cells, next.width, next.height, scroll);

    // A cell's `hyperlink` is an index into its own frame's table, so two
    // frames whose tables differ can spell the same URI with different numbers
    // — or worse, different URIs with the same number. Comparing what the
    // index resolves to keeps a surviving cell from silently re-pointing when
    // the table is replaced.
    let resolve = |table: &[String], cell: &CellData| -> Option<String> {
        cell.hyperlink
            .and_then(|index| table.get(index as usize))
            .cloned()
    };
    let tables_differ = previous.hyperlinks != next.hyperlinks;

    let mut cells = Vec::new();
    for (index, (base_cell, next_cell)) in base.iter().zip(next.cells.iter()).enumerate() {
        let changed = base_cell != next_cell
            || (tables_differ
                && resolve(&previous.hyperlinks, base_cell)
                    != resolve(&next.hyperlinks, next_cell));
        if changed {
            cells.push(CellPatch {
                x: (index % width) as u16,
                y: (index / width) as u16,
                cell: next_cell.clone(),
            });
        }
    }

    Some(FrameDelta {
        width: next.width,
        height: next.height,
        scroll,
        cells,
        cursor: next.cursor.clone(),
        hyperlinks: next.hyperlinks.clone(),
        graphics: next.graphics.clone(),
    })
}

/// Rebuilds a frame from a baseline and the changes since.
///
/// Returns `None` when the delta does not describe this baseline, which a
/// client should treat as a desynchronised stream rather than render.
pub(crate) fn apply(base: &FrameData, delta: &FrameDelta) -> Option<FrameData> {
    if base.width != delta.width || base.height != delta.height {
        return None;
    }
    let width = delta.width as usize;
    let height = delta.height as usize;
    let expected = width.checked_mul(height)?;
    if base.cells.len() != expected {
        return None;
    }

    let mut cells = shift_rows(&base.cells, delta.width, delta.height, delta.scroll);
    for patch in &delta.cells {
        if patch.x >= delta.width || patch.y >= delta.height {
            return None;
        }
        cells[patch.y as usize * width + patch.x as usize] = patch.cell.clone();
    }

    Some(FrameData {
        cells,
        width: delta.width,
        height: delta.height,
        cursor: delta.cursor.clone(),
        hyperlinks: delta.hyperlinks.clone(),
        graphics: delta.graphics.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::CursorState;

    fn cell(symbol: &str) -> CellData {
        CellData {
            symbol: symbol.to_owned(),
            fg: 7,
            bg: 0,
            modifier: 0,
            skip: false,
            hyperlink: None,
        }
    }

    /// A frame whose every row is distinguishable, so a shift is visible.
    fn frame(width: u16, height: u16) -> FrameData {
        let mut cells = Vec::new();
        for row in 0..height {
            for col in 0..width {
                cells.push(cell(&format!("{}", (b'a' + (row % 26) as u8) as char)));
                let _ = col;
            }
        }
        FrameData {
            cells,
            width,
            height,
            cursor: Some(CursorState {
                x: 0,
                y: 0,
                visible: true,
                shape: 0,
            }),
            hyperlinks: Vec::new(),
            graphics: Vec::new(),
        }
    }

    fn encoded_len(delta: &FrameDelta) -> usize {
        bincode::serde::encode_to_vec(
            crate::protocol::ServerMessage::FrameDelta(delta.clone()),
            bincode::config::standard(),
        )
        .expect("delta encodes")
        .len()
    }

    fn encoded_full_len(frame: &FrameData) -> usize {
        bincode::serde::encode_to_vec(
            crate::protocol::ServerMessage::Frame(frame.clone()),
            bincode::config::standard(),
        )
        .expect("frame encodes")
        .len()
    }

    /// The whole point: one typed character must not cost a whole grid.
    #[test]
    fn one_changed_cell_costs_one_cell() {
        let before = frame(200, 50);
        let mut after = before.clone();
        after.cells[25 * 200 + 10] = cell("Z");

        let delta = diff(&before, &after).expect("same size frames diff");
        assert_eq!(delta.cells.len(), 1, "only one cell changed");
        assert_eq!(delta.cells[0].x, 10);
        assert_eq!(delta.cells[0].y, 25);
        assert_eq!(delta.scroll, 0, "an edit in place is not a scroll");

        let full = encoded_full_len(&after);
        let small = encoded_len(&delta);
        assert!(
            small * 100 < full,
            "a one-cell edit must cost under a hundredth of a full frame, got {small} vs {full}"
        );
    }

    /// Reconstruction is the contract everything else rests on.
    #[test]
    fn applying_a_delta_reproduces_the_frame() {
        let before = frame(40, 12);
        let mut after = before.clone();
        after.cells[3 * 40 + 7] = cell("Q");
        after.cells[9 * 40 + 1] = cell("R");
        after.cursor = Some(CursorState {
            x: 5,
            y: 6,
            visible: false,
            shape: 2,
        });

        let delta = diff(&before, &after).expect("same size frames diff");
        assert_eq!(apply(&before, &delta), Some(after));
    }

    /// Output arriving moves every row, so a cell list would be no better than
    /// the whole frame. This is the case that decides whether streaming output
    /// is usable at all.
    #[test]
    fn a_scroll_is_one_shift_and_one_row() {
        let before = frame(200, 50);
        let mut after = before.clone();
        for row in 0..49usize {
            for col in 0..200usize {
                after.cells[row * 200 + col] = before.cells[(row + 1) * 200 + col].clone();
            }
        }
        for col in 0..200usize {
            after.cells[49 * 200 + col] = cell("n");
        }

        let delta = diff(&before, &after).expect("same size frames diff");
        assert_eq!(delta.scroll, 1, "content moved up one row");
        assert!(
            delta.cells.len() <= 200,
            "only the new bottom row should still differ, got {}",
            delta.cells.len()
        );
        assert_eq!(apply(&before, &delta), Some(after));

        let full = encoded_full_len(&before);
        let small = encoded_len(&delta);
        assert!(
            small * 20 < full,
            "a scroll must cost well under a full frame, got {small} vs {full}"
        );
    }

    /// Scrolling back through history moves rows the other way.
    #[test]
    fn a_reverse_scroll_shifts_the_other_way() {
        let before = frame(60, 20);
        let mut after = before.clone();
        for row in (1..20usize).rev() {
            for col in 0..60usize {
                after.cells[row * 60 + col] = before.cells[(row - 1) * 60 + col].clone();
            }
        }
        for col in 0..60usize {
            after.cells[col] = cell("t");
        }

        let delta = diff(&before, &after).expect("same size frames diff");
        assert_eq!(delta.scroll, -1, "content moved down one row");
        assert_eq!(apply(&before, &delta), Some(after));
    }

    /// A resize has no baseline to describe, so the caller must send a frame.
    #[test]
    fn a_size_change_refuses_to_diff() {
        let before = frame(40, 12);
        let after = frame(41, 12);
        assert_eq!(diff(&before, &after), None);
        let taller = frame(40, 13);
        assert_eq!(diff(&before, &taller), None);
    }

    /// A delta aimed at a baseline of another size describes nothing here.
    #[test]
    fn applying_a_mismatched_delta_is_refused() {
        let before = frame(40, 12);
        let mut after = before.clone();
        after.cells[5] = cell("Z");
        let delta = diff(&before, &after).expect("same size frames diff");

        let other = frame(41, 12);
        assert_eq!(
            apply(&other, &delta),
            None,
            "a client must never render a delta it cannot place"
        );
    }

    /// Hyperlink indexes point into a table, so a partial table would leave
    /// untouched cells pointing at the wrong URI.
    #[test]
    fn hyperlinks_and_graphics_are_carried_whole() {
        let before = frame(20, 6);
        let mut after = before.clone();
        after.hyperlinks = vec!["https://example.invalid/one".to_owned()];
        after.graphics = vec![1, 2, 3];
        after.cells[0] = CellData {
            hyperlink: Some(0),
            ..cell("L")
        };

        let delta = diff(&before, &after).expect("same size frames diff");
        assert_eq!(delta.hyperlinks, after.hyperlinks);
        assert_eq!(delta.graphics, after.graphics);
        assert_eq!(apply(&before, &delta), Some(after));
    }

    /// A cell's link is an index, so the same number can mean a different URI
    /// once the table is replaced. A cell that "did not change" would then
    /// quietly start pointing somewhere else.
    #[test]
    fn a_cell_whose_link_target_changed_is_patched_even_though_its_index_did_not() {
        let mut before = frame(10, 3);
        before.hyperlinks = vec!["https://example.invalid/first".to_owned()];
        before.cells[4] = CellData {
            hyperlink: Some(0),
            ..cell("L")
        };

        let mut after = before.clone();
        after.hyperlinks = vec!["https://example.invalid/second".to_owned()];

        let delta = diff(&before, &after).expect("same size frames diff");
        assert!(
            delta.cells.iter().any(|patch| patch.y == 0 && patch.x == 4),
            "the relinked cell must be resent: {:?}",
            delta.cells
        );
        assert_eq!(apply(&before, &delta), Some(after));
    }

    /// Two identical frames are a real case — the server skips them — and must
    /// not be mistaken for a scroll of zero rows that changed everything.
    #[test]
    fn an_unchanged_frame_is_an_empty_delta() {
        let before = frame(30, 10);
        let delta = diff(&before, &before).expect("same size frames diff");
        assert_eq!(delta.scroll, 0);
        assert!(delta.cells.is_empty());
        assert_eq!(apply(&before, &delta), Some(before));
    }

    /// A frame that changed everywhere gains nothing from a delta, and the
    /// caller needs to know so it can send the frame instead.
    #[test]
    fn a_wholesale_repaint_reports_itself_as_unprofitable() {
        let before = frame(40, 12);
        let mut after = before.clone();
        for (index, cell_data) in after.cells.iter_mut().enumerate() {
            *cell_data = cell(if index % 2 == 0 { "#" } else { "@" });
        }
        let delta = diff(&before, &after).expect("same size frames diff");
        assert!(
            !delta.is_cheaper_than_full(),
            "a delta covering every cell is not worth sending"
        );

        let mut small = before.clone();
        small.cells[0] = cell("Z");
        assert!(diff(&before, &small)
            .expect("same size frames diff")
            .is_cheaper_than_full());
    }

    /// Rows moving is the mechanism both ends share; if they disagree the
    /// stream corrupts silently.
    #[test]
    fn shifting_moves_rows_and_blanks_the_rest() {
        let source = frame(3, 4);
        let up = shift_rows(&source.cells, 3, 4, 1);
        assert_eq!(up[0].symbol, "b", "row 1 became row 0");
        assert_eq!(up[2 * 3].symbol, "d");
        assert_eq!(up[3 * 3].symbol, " ", "the vacated row is blank");

        let down = shift_rows(&source.cells, 3, 4, -1);
        assert_eq!(down[0].symbol, " ", "the vacated row is blank");
        assert_eq!(down[3].symbol, "a", "row 0 became row 1");

        let past_the_end = shift_rows(&source.cells, 3, 4, 99);
        assert!(
            past_the_end.iter().all(|cell| cell.symbol == " "),
            "a shift larger than the frame blanks all of it"
        );
        assert_eq!(past_the_end.len(), 12, "the frame keeps its size");
    }
}
