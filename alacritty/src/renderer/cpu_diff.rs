//! What has to be copied and painted to turn one frame into the next.
//!
//! The window is divided into units: one per cell, plus the padding around the
//! grid. Each unit has a key, a hash of everything which determines its
//! pixels, so units with equal keys look the same (collisions of 63 bit hashes
//! are not a practical concern), and a rectangle of pixels
//! can be copied wherever the keys say it belongs. That covers scrolling the
//! whole grid as well as one of several panes next to each other.
//!
//! The work is bounded however much changes. Which distances to look at comes
//! from a sample of the changed units, and each of those few distances is then
//! searched in time proportional to the size of the grid. Copies are only
//! vertical: a dragged pane border rewraps text, which is just painted.

use std::ops::Range;

/// What determines the pixels of a unit: its cell column and the ones to its
/// left and right, since glyphs reach into the neighbouring cells.
pub type Key = u64;

/// Key of a unit whose pixels aren't known. No other key is zero.
pub const UNKNOWN: Key = 0;

/// Set in keys of units with a fill pattern anchored to the window, which only
/// look the same after moving by a multiple of [`PATTERN_PERIOD`] pixels.
pub const ANCHORED: Key = 1 << 63;
pub const PATTERN_PERIOD: i32 = 8;

/// Fewer cells than this aren't worth a copy of their own.
const MIN_CELLS_SAVED: i32 = 16;

/// Copies per frame, enough for a screen full of panes scrolling at once.
const MAX_COPIES: usize = 8;

/// Changed units looked at to choose the distances, the distances searched, and
/// the column ranges each search starts from.
const SAMPLES: usize = 256;
const MAX_SHIFTS: usize = 4;
const MAX_SEEDS: usize = 8;

/// A distance needs this many samples.
const MIN_VOTES: usize = 3;

/// If most of the window changed, a distance has to explain this fraction of
/// the samples, or nothing is searched: that's a new screen, not a scroll.
const MOSTLY_CHANGED_FRACTION: usize = 16;

/// Weights for choosing a copy. Breaking a unit which is correct costs as much
/// as getting one right gains. Overwriting a wrong unit only matters because a
/// later copy might have wanted it.
const GAIN: i32 = 4;
const BREAK: i32 = -4;
const OVERWRITE: i32 = -1;

/// Fill these units with the ones `shift` rows above them (negative: below).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    pub rows: Range<usize>,
    pub columns: Range<usize>,
    pub shift: isize,
}

/// The units of a window, row by row.
pub struct Frame<'a> {
    /// Units per row.
    pub width: usize,
    /// Keys of what should be shown.
    pub new: &'a [Key],
    /// Units which are painted no matter what, since something goes on top.
    pub overlaid: &'a [bool],
}

/// Plan copies for a frame, updating `shown`, the keys of what the pixmap has,
/// as if they had been made. Only `rows` can take part.
pub fn find_copies(
    shown: &mut [Key],
    frame: &Frame<'_>,
    rows: Range<usize>,
    cell_height: i32,
) -> Vec<Copy> {
    let mut copies = Vec::new();
    while copies.len() < MAX_COPIES {
        let Some(copy) = find_copy(shown, frame, rows.clone(), cell_height) else { break };
        apply(shown, frame.width, &copy, cell_height);
        copies.push(copy);
    }
    copies
}

/// Bits which keys moving by `shift` rows must not have.
fn unmovable(shift: isize, cell_height: i32) -> Key {
    if shift as i32 * cell_height % PATTERN_PERIOD == 0 { 0 } else { ANCHORED }
}

/// Update `shown` after a copy.
fn apply(shown: &mut [Key], width: usize, copy: &Copy, cell_height: i32) {
    let mask = unmovable(copy.shift, cell_height);
    // Rows are copied starting at the end, so none is overwritten before it is read.
    let mut rows: Vec<_> = copy.rows.clone().collect();
    if copy.shift > 0 {
        rows.reverse();
    }

    for row in rows {
        let source = row.wrapping_add_signed(-copy.shift);
        for column in copy.columns.clone() {
            let key = shown[source * width + column];
            shown[row * width + column] = if key & mask == 0 { key } else { UNKNOWN };
        }
    }
}

/// The copy which saves the most painting.
fn find_copy(
    shown: &[Key],
    frame: &Frame<'_>,
    rows: Range<usize>,
    cell_height: i32,
) -> Option<Copy> {
    let width = frame.width;
    let grid = rows.start * width..rows.end * width;
    let wrong: Vec<bool> = grid
        .clone()
        .map(|i| !frame.overlaid[i] && shown[i] != frame.new[i])
        .collect();
    let changed: Vec<usize> =
        wrong.iter().enumerate().filter(|(_, wrong)| **wrong).map(|(i, _)| i).collect();
    if changed.len() < MIN_CELLS_SAVED as usize {
        return None;
    }

    // Everything below is relative to the first row which takes part.
    let new = &frame.new[grid.clone()];
    let overlaid = &frame.overlaid[grid.clone()];
    let shown = &shown[grid];
    let height = rows.len();
    let shifts = find_shifts(&changed, width, height, shown, new, cell_height);

    let mut best = None;
    let mut best_score = MIN_CELLS_SAVED * GAIN - 1;
    // Sums of the weights above and left of each position.
    let stride = width + 1;
    let mut sums = vec![0; (height + 1) * stride];
    let mut gains = vec![false; width];
    for shift in shifts {
        // Rows which have something to copy from.
        let targets = if shift > 0 {
            shift as usize..height
        } else {
            0..height - shift.unsigned_abs()
        };
        let mask = unmovable(shift, cell_height);

        sums.fill(0);
        gains.fill(false);
        for row in 0..height {
            let (done, rest) = sums.split_at_mut((row + 1) * stride);
            let above = &done[row * stride + 1..];
            let line = &mut rest[1..stride];
            if !targets.contains(&row) {
                line.copy_from_slice(above);
                continue;
            }

            let here = row * width..(row + 1) * width;
            let source = here.start.wrapping_add_signed(-shift * width as isize);
            let source = &shown[source..source + width];
            let mut row_sum = 0;
            for column in 0..width {
                let i = here.start + column;
                if !overlaid[i] {
                    let matches = source[column] == new[i] && source[column] & mask == 0;
                    row_sum += match (matches, wrong[i]) {
                        (true, true) => {
                            gains[column] = true;
                            GAIN
                        },
                        (false, false) => BREAK,
                        (false, true) => OVERWRITE,
                        (true, false) => 0,
                    };
                }
                line[column] = above[column] + row_sum;
            }
        }
        let sum = |lines: &Range<usize>, columns: &Range<usize>| {
            let at = |row: usize, column: usize| sums[row * stride + column];
            at(lines.end, columns.end) - at(lines.start, columns.end)
                - at(lines.end, columns.start)
                + at(lines.start, columns.start)
        };

        for seed in column_ranges(&gains) {
            // Alternate between the best rows for these columns and the best
            // columns for those rows.
            let mut columns = seed;
            let mut found = None;
            for _ in 0..2 {
                let Some((lines, _)) =
                    best_range(targets.clone(), |row| sum(&(row..row + 1), &columns))
                else {
                    break;
                };
                let Some((range, score)) =
                    best_range(0..width, |column| sum(&lines, &(column..column + 1)))
                else {
                    break;
                };
                columns = range;
                found = Some((lines, score));
            }

            if let Some((lines, score)) = found {
                if score > best_score {
                    best_score = score;
                    let lines = rows.start + lines.start..rows.start + lines.end;
                    best = Some(Copy { rows: lines, columns, shift });
                }
            }
        }
    }

    best
}

/// Distances which would get the most wrong units right, judging by a sample.
fn find_shifts(
    changed: &[usize],
    width: usize,
    height: usize,
    shown: &[Key],
    new: &[Key],
    cell_height: i32,
) -> Vec<isize> {
    // Stepping through the list mustn't hit the same columns over and over.
    let mut step = (changed.len() / SAMPLES).max(1);
    while gcd(step, width) != 1 {
        step += 1;
    }

    // Short distances first, so they win ties in the stable sort.
    let mut votes: Vec<(usize, isize)> = (1..height as isize)
        .flat_map(|shift| [(0, -shift), (0, shift)])
        .collect();
    let mut samples = 0;
    for &i in changed.iter().step_by(step) {
        samples += 1;
        let key = new[i];
        for (count, shift) in &mut votes {
            let source = i.wrapping_add_signed(-*shift * width as isize);
            // Sources above the first row wrap around to huge numbers.
            if shown.get(source) == Some(&key) && key & unmovable(*shift, cell_height) == 0 {
                *count += 1;
            }
        }
    }

    let needed = if changed.len() > new.len() / 2 {
        (samples / MOSTLY_CHANGED_FRACTION).max(MIN_VOTES)
    } else {
        MIN_VOTES
    };
    votes.retain(|&(count, _)| count >= needed);
    votes.sort_by_key(|&(count, _)| std::cmp::Reverse(count));
    votes.iter().take(MAX_SHIFTS).map(|&(_, shift)| shift).collect()
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Ranges of columns where a shift gains something, to start searching from.
fn column_ranges(gains: &[bool]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for column in (0..gains.len()).filter(|&column| gains[column]) {
        match ranges.last_mut() {
            // A space between words doesn't separate anything.
            Some(range) if column - range.end <= 1 => range.end = column + 1,
            _ => ranges.push(column..column + 1),
        }
    }

    // Sparse text leaves many gaps, so also try everything at once.
    let hull = match (ranges.first(), ranges.last()) {
        (Some(first), Some(last)) if ranges.len() > 1 => Some(first.start..last.end),
        _ => None,
    };
    ranges.sort_by_key(|range| std::cmp::Reverse(range.len()));
    ranges.truncate(MAX_SEEDS);
    ranges.extend(hull);

    ranges
}

/// The consecutive part of `range` with the largest positive sum of weights.
fn best_range(range: Range<usize>, weight: impl Fn(usize) -> i32) -> Option<(Range<usize>, i32)> {
    let mut best = None;
    let mut best_sum = 0;
    let (mut start, mut sum) = (range.start, 0);
    for i in range {
        if sum <= 0 {
            (start, sum) = (i, 0);
        }
        sum += weight(i);

        if sum > best_sum {
            best_sum = sum;
            best = Some((start..i + 1, sum));
        }
    }
    best
}

/// Cover the set units with rectangles, as (rows, columns).
pub fn rectangles(set: &[bool], width: usize) -> Vec<(Range<usize>, Range<usize>)> {
    let mut rects: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    // Rectangles which the next row may extend.
    let mut open = 0;
    for (row, line) in set.chunks(width).enumerate() {
        let mut spans: Vec<Range<usize>> = Vec::new();
        for column in (0..line.len()).filter(|&column| line[column]) {
            match spans.last_mut() {
                // Bridging a single unit is cheaper than another rectangle.
                Some(span) if column - span.end <= 1 => span.end = column + 1,
                _ => spans.push(column..column + 1),
            }
        }

        let previous = open;
        open = rects.len();
        for span in spans {
            let above = (previous..open)
                .find(|&i| rects[i].0.end == row && rects[i].1 == span);
            match above {
                Some(i) => {
                    // Moved to the back, where the next row looks for it.
                    let (rows, columns) = rects[i].clone();
                    rects[i] = (0..0, 0..0);
                    rects.push((rows.start..row + 1, columns));
                },
                None => rects.push((row..row + 1, span)),
            }
        }
    }
    rects.retain(|(rows, _)| !rows.is_empty());
    rects
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Units from text, one character each. A key is made of the character and its
    /// neighbours, like the renderer does it.
    fn keys(lines: &[&str]) -> Vec<Key> {
        lines
            .iter()
            .flat_map(|line| {
                let chars: Vec<u32> = line.chars().map(u32::from).collect();
                (0..chars.len()).map(move |i| {
                    let at = |i: Option<usize>| i.and_then(|i| chars.get(i)).copied().unwrap_or(0);
                    let around = [at(i.checked_sub(1)), at(Some(i)), at(Some(i + 1))];
                    // Unicode needs 21 bits, so three characters fit exactly.
                    around.iter().fold(0, |key, &c| key << 21 | Key::from(c)) | 1
                })
            })
            .collect()
    }

    /// The copies found, and the number of units left to paint.
    fn plan(old: &[&str], new: &[&str], overlaid: &[(usize, usize)]) -> (Vec<Copy>, usize) {
        let width = old[0].chars().count();
        let new = keys(new);
        let mut shown = keys(old);
        let mut on_top = vec![false; new.len()];
        for &(row, column) in overlaid {
            on_top[row * width + column] = true;
        }

        let frame = Frame { width, new: &new, overlaid: &on_top };
        let copies = find_copies(&mut shown, &frame, 0..old.len(), 16);
        let paint = (0..new.len()).filter(|&i| on_top[i] || shown[i] != new[i]).count();
        (copies, paint)
    }

    /// Lines of distinct characters, so that nothing matches by chance.
    fn line(n: usize, width: usize) -> String {
        (0..width).map(|i| char::from_u32(0x4e00 + (n * 100 + i) as u32).unwrap()).collect()
    }

    fn screen(lines: impl IntoIterator<Item = usize>, width: usize) -> Vec<String> {
        lines.into_iter().map(|n| line(n, width)).collect()
    }

    fn refs(lines: &[String]) -> Vec<&str> {
        lines.iter().map(String::as_str).collect()
    }

    fn check(old: &[String], new: &[String]) -> (Vec<Copy>, usize) {
        plan(&refs(old), &refs(new), &[])
    }

    fn copy(rows: Range<usize>, columns: Range<usize>, shift: isize) -> Copy {
        Copy { rows, columns, shift }
    }

    #[test]
    fn scroll_up_and_down() {
        let old = screen(0..6, 20);
        assert_eq!(check(&old, &screen(1..7, 20)), (vec![copy(0..5, 0..20, -1)], 20));
        assert_eq!(check(&old, &screen([9, 0, 1, 2, 3, 4], 20)), (
            vec![copy(1..6, 0..20, 1)],
            20
        ));
    }

    #[test]
    fn scroll_inside_region() {
        // The first and last line stay, like with status lines.
        let old = screen([90, 1, 2, 3, 4, 91], 20);
        let new = screen([90, 2, 3, 4, 5, 91], 20);
        assert_eq!(check(&old, &new), (vec![copy(1..4, 0..20, -1)], 20));
    }

    #[test]
    fn several_scrolls_at_once() {
        // Three scrolls between two frames are one copy.
        assert_eq!(
            check(&screen(0..8, 20), &screen(3..11, 20)),
            (vec![copy(0..5, 0..20, -3)], 60)
        );
    }

    #[test]
    fn repeated_and_blank_lines() {
        let blank = vec![" ".repeat(20); 6];
        assert_eq!(check(&blank, &blank), (vec![], 0));
        let same = vec![line(1, 20); 6];
        assert_eq!(check(&same, &same), (vec![], 0));

        // Alternating lines scroll by one, not by any larger odd distance.
        let (a, b) = (line(1, 20), line(2, 20));
        let old = [a.clone(), b.clone(), a.clone(), b.clone()];
        let new = [b.clone(), a.clone(), b, a];
        // The last line is then found two rows up, so nothing is painted.
        let copies = vec![copy(0..3, 0..20, -1), copy(3..4, 0..20, 2)];
        assert_eq!(check(&old, &new), (copies, 0));
    }

    #[test]
    fn nothing_to_gain() {
        assert_eq!(check(&screen(0..6, 20), &screen(10..16, 20)), (vec![], 120));
        // A handful of cells isn't worth a copy.
        assert_eq!(check(&screen(0..4, 8), &screen([1, 7, 8, 9], 8)).0, []);
    }

    /// Two panes of 20 columns with a border between them.
    fn panes(left: [usize; 6], right: [usize; 6]) -> Vec<String> {
        left.iter()
            .zip(right)
            .map(|(&l, r)| format!("{}|{}", line(l, 20), line(r, 20)))
            .collect()
    }

    #[test]
    fn one_pane_scrolls() {
        let old = panes([0, 1, 2, 3, 4, 5], [10, 11, 12, 13, 14, 15]);
        let left = panes([1, 2, 3, 4, 5, 6], [10, 11, 12, 13, 14, 15]);
        let (copies, paint) = check(&old, &left);
        // The border unit sees both panes, but the one before it only the border.
        assert_eq!(copies, [copy(0..5, 0..20, -1)]);
        // The new line, and the border next to the moved text.
        assert_eq!(paint, 21 + 5);

        let right = panes([0, 1, 2, 3, 4, 5], [11, 12, 13, 14, 15, 16]);
        let (copies, _) = check(&old, &right);
        assert_eq!(copies, [copy(0..5, 21..41, -1)]);
    }

    #[test]
    fn two_panes_scroll_differently() {
        let old = panes([0, 1, 2, 3, 4, 5], [10, 11, 12, 13, 14, 15]);
        let new = panes([1, 2, 3, 4, 5, 6], [12, 13, 14, 15, 16, 17]);
        let (mut copies, _) = check(&old, &new);
        copies.sort_by_key(|copy| copy.columns.start);
        assert_eq!(copies, [copy(0..5, 0..20, -1), copy(0..4, 21..41, -2)]);
    }

    #[test]
    fn status_line_below_panes_stays() {
        let mut old = panes([0, 1, 2, 3, 4, 5], [10, 11, 12, 13, 14, 15]);
        let mut new = panes([1, 2, 3, 4, 5, 6], [10, 11, 12, 13, 14, 15]);
        old.push(line(50, 41));
        new.push(line(50, 41));
        assert_eq!(check(&old, &new).0, [copy(0..5, 0..20, -1)]);
    }

    #[test]
    fn overlaid_units() {
        let old = screen(0..6, 20);
        let new = screen(1..7, 20);
        let (copies, paint) = plan(&refs(&old), &refs(&new), &[(2, 4)]);
        assert_eq!(copies, [copy(0..5, 0..20, -1)]);
        assert_eq!(paint, 21);
    }

    #[test]
    fn anchored_units_only_move_by_whole_periods() {
        let mut shown = keys(&refs(&screen(0..6, 20)));
        let mut new = keys(&refs(&screen(1..7, 20)));
        shown[2 * 20 + 3] |= ANCHORED;
        new[20 + 3] |= ANCHORED;
        let overlaid = vec![false; new.len()];
        let frame = Frame { width: 20, new: &new, overlaid: &overlaid };

        // Cells 9 pixels high move the pattern out of phase.
        let mut moved = shown.clone();
        assert_eq!(find_copies(&mut moved, &frame, 0..6, 9), [copy(0..5, 0..20, -1)]);
        assert_eq!(moved[20 + 3], UNKNOWN);
        // With 16 pixels it stays in place.
        find_copies(&mut shown, &frame, 0..6, 16);
        assert_eq!(shown[20 + 3], new[20 + 3]);
    }

    #[test]
    fn five_panes_scroll_at_their_own_speeds() {
        // Two panes above each other on the left, three on the right.
        let screen = |speeds: [usize; 5]| -> Vec<String> {
            (0..30)
                .map(|row| {
                    let pane = |pane: usize, top: usize| line(pane * 40 + row - top + speeds[pane], 24);
                    let left = if row < 15 { pane(0, 0) } else { pane(1, 15) };
                    let right = if row < 10 {
                        pane(2, 0)
                    } else if row < 20 {
                        pane(3, 10)
                    } else {
                        pane(4, 20)
                    };
                    format!("{left}|{right}")
                })
                .collect()
        };

        let (copies, paint) = check(&screen([0; 5]), &screen([1, 2, 3, 1, 2]));
        // Panes which happen to move alike share a copy, or build on each other's.
        assert!((3..=6).contains(&copies.len()), "{copies:?}");
        // New lines and the border, much less than the whole window.
        assert!(paint < 30 * 49 / 4, "{paint}");
    }

    #[test]
    fn rectangles_cover_set_units() {
        let set: Vec<bool> = ["##..##", "##..##", "#.#...", "......", "##...."]
            .iter()
            .flat_map(|line| line.chars().map(|c| c == '#'))
            .collect();
        let mut rects = rectangles(&set, 6);
        rects.sort_by_key(|(rows, columns)| (rows.start, columns.start));
        // Single unit gaps are bridged.
        assert_eq!(rects, [(0..2, 0..2), (0..2, 4..6), (2..3, 0..3), (4..5, 0..2)]);
    }
}
