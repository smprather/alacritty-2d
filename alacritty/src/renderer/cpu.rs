//! Software renderer which draws with VTE's Cairo code into an X11 back pixmap.
//!
//! The pixmap keeps its content between frames, so a frame only repaints the
//! viewport lines which were damaged, and only copies those to the window.

use std::env;
use std::ops::Range;

use log::{debug, error};
use winit::raw_window_handle::RawWindowHandle;

use alacritty_terminal::term::cell::Flags;

use crate::config::font::Font;
use crate::display::SizeInfo;
use crate::display::color::Rgb;
use crate::display::content::RenderableCell;
use crate::display::damage::{FrameDamage, damage_y_to_viewport_y};
use crate::renderer::Error;
use crate::renderer::rects::RenderRect;

/// CPU drawing state of one window.
pub struct CpuRenderer {
    // The context draws into the canvas, so it must be dropped first.
    context: vtedraw::Context,
    canvas: Option<x11canvas::Canvas>,

    metrics: vtedraw::Metrics,

    /// Integer UI scale, used by VTE for line widths.
    scale_factor: i32,

    /// Nothing in the back pixmap can be reused for the next frame.
    stale: bool,

    /// Repaint every frame completely, to have something to compare partial repaints against.
    force_full: bool,

    /// The current frame repainted the whole window.
    full_frame: bool,

    /// Viewport lines repainted by the current frame.
    painted: Vec<bool>,
}

impl CpuRenderer {
    pub fn new(font: &Font, scale_factor: f64) -> Result<Self, Error> {
        let context = vtedraw::Context::new()
            .ok_or_else(|| Error::Other("unable to create the CPU drawing context".into()))?;
        let metrics = context.metrics();
        let mut renderer = Self {
            context,
            canvas: None,
            metrics,
            scale_factor: 1,
            stale: true,
            force_full: env::var_os("ALACRITTY_CPU_FULL_REPAINT").is_some_and(|v| v == "1"),
            full_frame: true,
            painted: Vec::new(),
        };

        if !renderer.set_font(font, scale_factor) {
            return Err(Error::Other(format!("unable to load font {:?}", font.normal().family)));
        }

        Ok(renderer)
    }

    /// Create the back pixmap for a window.
    pub fn attach(
        &mut self,
        window: RawWindowHandle,
        width: u32,
        height: u32,
    ) -> Result<(), Error> {
        // `c_ulong` is only 32 bits wide on some targets.
        #[allow(clippy::unnecessary_cast)]
        let window = match window {
            RawWindowHandle::Xlib(handle) => handle.window as u64,
            RawWindowHandle::Xcb(handle) => u64::from(handle.window.get()),
            _ => return Err(Error::Other("the CPU renderer needs an X11 window".into())),
        };

        let canvas = x11canvas::Canvas::new(None, window)
            .map_err(|err| Error::Other(format!("unable to create X11 canvas: {err}")))?;
        self.canvas = Some(canvas);
        // The canvas may already have the right size, so `resize` can't be relied on for this.
        self.retarget();
        self.resize(width, height);

        Ok(())
    }

    /// Draw into the canvas's current surface.
    fn retarget(&mut self) {
        let Some(canvas) = &mut self.canvas else { return };

        // SAFETY: The surface lives until the next resize, which detaches it first, or until the
        // canvas is dropped, which happens after the context.
        unsafe { self.context.set_target(canvas.cairo().cast()) };
    }

    /// Change the font. Returns `false` and keeps the old one if it can't be loaded.
    pub fn set_font(&mut self, font: &Font, scale_factor: f64) -> bool {
        self.scale_factor = (scale_factor.round() as i32).max(1);
        self.stale = true;

        let normal = font.normal();
        let mut description = vtedraw::Font {
            family: normal.family.clone(),
            size_px: f64::from(font.size().as_px()),
            weight: normal.style.as_deref().map_or(0, style_weight),
            cell_width_scale: 1.,
            cell_height_scale: 1.,
            scale_factor: self.scale_factor,
            antialias: vtedraw::Antialias::Default,
            hint: vtedraw::Hint::Default,
        };

        if !self.context.set_font(&description) {
            error!("Unable to load font {:?}", normal.family);
            return false;
        }
        self.metrics = self.context.metrics();

        // `font.offset` is in pixels, VTE wants a factor of the font's own cell. The small
        // subtraction avoids rounding the result up to one pixel more.
        if font.offset.x != 0 || font.offset.y != 0 {
            let scale = |cell: i32, offset: i8| {
                if offset == 0 {
                    1.
                } else {
                    let target = (cell + i32::from(offset)).max(1);
                    (f64::from(target) - 0.001) / f64::from(cell.max(1))
                }
            };
            description.cell_width_scale = scale(self.metrics.cell_width, font.offset.x);
            description.cell_height_scale = scale(self.metrics.cell_height, font.offset.y);

            if self.context.set_font(&description) {
                self.metrics = self.context.metrics();
            }
        }

        true
    }

    pub fn cell_size(&self) -> (f32, f32) {
        (self.metrics.cell_width.max(1) as f32, self.metrics.cell_height.max(1) as f32)
    }

    /// The metrics in the form used by code shared with the GL renderer.
    pub fn font_metrics(&self) -> crossfont::Metrics {
        let metrics = &self.metrics;
        let spacing = (metrics.cell_height - metrics.ascent - metrics.descent).max(0);
        let baseline = (spacing / 2 + metrics.ascent) as f32;

        // Positions here are of a line's center above the baseline, VTE's of its top below the
        // top of the cell.
        let position = |top: i32, thickness: i32| baseline - top as f32 - thickness as f32 / 2.;

        crossfont::Metrics {
            average_advance: f64::from(metrics.cell_width),
            line_height: f64::from(metrics.cell_height),
            descent: baseline - metrics.cell_height as f32,
            underline_position: position(metrics.underline_position, metrics.underline_thickness),
            underline_thickness: metrics.underline_thickness as f32,
            strikeout_position: position(
                metrics.strikethrough_position,
                metrics.strikethrough_thickness,
            ),
            strikeout_thickness: metrics.strikethrough_thickness as f32,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let Some(canvas) = &mut self.canvas else { return };
        let (width, height) = (width.max(1) as i32, height.max(1) as i32);

        self.stale = true;
        if canvas.size() == (width, height) {
            return;
        }

        // SAFETY: Detaching with null is always valid.
        unsafe { self.context.set_target(std::ptr::null_mut()) };

        if let Err(err) = canvas.resize(width, height) {
            error!("Unable to resize X11 canvas: {err}");
        }

        self.retarget();
    }

    /// Repaint everything with the next frame.
    pub fn invalidate(&mut self) {
        self.stale = true;
    }

    /// Start a frame by repainting the damaged part of the grid.
    pub fn draw_grid(
        &mut self,
        size: &SizeInfo,
        damage: &FrameDamage,
        cells: &[RenderableCell],
        background: Rgb,
        opacity: f32,
    ) {
        let Some((width, height)) = self.canvas.as_ref().map(|canvas| canvas.size()) else {
            return;
        };

        // Cells arrive line by line.
        let mut rows: Vec<&[RenderableCell]> = vec![&[]; damage.lines().len()];
        for row in cells.chunk_by(|a, b| a.point.line == b.point.line) {
            if let Some(slot) = rows.get_mut(row[0].point.line) {
                *slot = row;
            }
        }

        let overflow = (self.metrics.overflow_top > 0, self.metrics.overflow_bottom > 0);

        self.full_frame = self.force_full || self.stale || damage.is_full();
        self.stale = false;

        // Scrolling by copy belongs here: move the pixmap with `Canvas::scroll`, then only mark
        // the exposed and changed lines instead of repainting everything.
        if self.full_frame {
            self.painted = vec![true; rows.len()];
            self.context.clear(0, 0, width, height, color(background), f64::from(opacity));
            self.paint_block(size, &rows, 0..rows.len(), overflow);
            return;
        }

        let damaged: Vec<bool> = damage.lines().iter().map(|line| line.is_damaged()).collect();
        self.painted = repaint_lines(&damaged, overflow.0, overflow.1);

        for block in blocks(&self.painted) {
            let rect = self.block_rect(size, width, height, &block, rows.len());
            self.context.push_clip(rect.x, rect.y, rect.width, rect.height);
            self.context.clear(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                color(background),
                f64::from(opacity),
            );
            self.paint_block(size, &rows, block, overflow);
            self.context.pop_clip();
        }
    }

    /// Draw cells on top of the grid, like the search bar.
    pub fn draw_overlay(&mut self, size: &SizeInfo, cells: &[RenderableCell]) {
        for row in cells.chunk_by(|a, b| a.point.line == b.point.line) {
            self.paint_backgrounds(size, row);
            self.paint_text(size, row);
        }
    }

    pub fn draw_rects(&mut self, rects: &[RenderRect]) {
        for rect in rects {
            let x = rect.x.round() as i32;
            let y = rect.y.round() as i32;
            let width = (rect.x + rect.width).round() as i32 - x;
            let height = (rect.y + rect.height).round() as i32 - y;
            if width > 0 && height > 0 {
                self.context.fill_rect(
                    x,
                    y,
                    width,
                    height,
                    color(rect.color),
                    f64::from(rect.alpha),
                );
            }
        }
    }

    /// Copy everything which changed to the window.
    pub fn present(&mut self, size: &SizeInfo, damage: &FrameDamage) {
        let Some((width, height)) = self.canvas.as_ref().map(|canvas| canvas.size()) else {
            return;
        };

        let mut rects = Vec::new();
        if self.full_frame {
            rects.push(x11canvas::Rect { x: 0, y: 0, width, height });
        } else {
            // Elements drawn over the grid have added their own damage since it was painted.
            let lines: Vec<bool> = damage
                .lines()
                .iter()
                .enumerate()
                .map(|(i, line)| line.is_damaged() || self.painted.get(i) == Some(&true))
                .collect();

            for block in blocks(&lines) {
                rects.push(self.block_rect(size, width, height, &block, lines.len()));
            }

            rects.extend(damage.rects().iter().map(|rect| x11canvas::Rect {
                x: rect.x,
                y: damage_y_to_viewport_y(size, rect),
                width: rect.width,
                height: rect.height,
            }));
        }

        let Some(canvas) = &mut self.canvas else { return };

        // Waits for the server to finish the last frame, so frames can't pile up, and makes
        // sure that exposures which caused this frame have arrived.
        canvas.sync();
        rects.extend(canvas.take_exposed());

        if let Err(err) = canvas.present(&rects) {
            debug!("Error presenting frame: {err}");
        }
    }

    /// Pixels covered by a block of lines, including the padding next to it.
    fn block_rect(
        &self,
        size: &SizeInfo,
        width: i32,
        height: i32,
        block: &Range<usize>,
        lines: usize,
    ) -> x11canvas::Rect {
        let top = size.padding_y() as i32;
        let cell_height = size.cell_height() as i32;

        let mut y = top + block.start as i32 * cell_height;
        if block.start == 0 {
            y -= self.metrics.overflow_top;
        }

        let mut bottom = top + block.end as i32 * cell_height;
        if block.end == lines {
            bottom += self.metrics.overflow_bottom;
        }

        let y = y.clamp(0, height);
        x11canvas::Rect { x: 0, y, width, height: bottom.clamp(y, height) - y }
    }

    /// Paint a block of cleared lines, clipped to that block.
    fn paint_block(
        &mut self,
        size: &SizeInfo,
        rows: &[&[RenderableCell]],
        block: Range<usize>,
        (overflow_top, overflow_bottom): (bool, bool),
    ) {
        // All backgrounds come first, so they don't cover text reaching in from another line.
        for row in &rows[block.clone()] {
            self.paint_backgrounds(size, row);
        }

        // Lines next to the block keep their pixels, but their text reaches into it.
        let start = block.start - usize::from(overflow_bottom && block.start > 0);
        let end = block.end + usize::from(overflow_top && block.end < rows.len());
        for row in &rows[start..end] {
            self.paint_text(size, row);
        }
    }

    fn paint_backgrounds(&mut self, size: &SizeInfo, row: &[RenderableCell]) {
        let Some(line) = row.first().map(|cell| cell.point.line) else { return };
        let (y, cell_width, cell_height) = cell_geometry(size, line);

        for run in background_runs(row) {
            self.context.clear(
                size.padding_x() as i32 + run.columns.start as i32 * cell_width,
                y,
                run.columns.len() as i32 * cell_width,
                cell_height,
                color(run.color),
                f64::from(run.alpha),
            );
        }
    }

    fn paint_text(&mut self, size: &SizeInfo, row: &[RenderableCell]) {
        let Some(line) = row.first().map(|cell| cell.point.line) else { return };
        let (y, cell_width, _) = cell_geometry(size, line);

        for run in text_runs(row) {
            let cells: Vec<_> = run
                .cells
                .iter()
                .map(|cell| vtedraw::Cell {
                    chars: &run.chars[cell.chars.clone()],
                    x: size.padding_x() as i32 + cell.column as i32 * cell_width,
                    y,
                    columns: cell.columns as i32,
                })
                .collect();
            self.context.draw_cells(&cells, &run.style.to_vtedraw());
        }
    }
}

/// Top of a line, and the cell size, in pixels.
fn cell_geometry(size: &SizeInfo, line: usize) -> (i32, i32, i32) {
    let cell_width = size.cell_width() as i32;
    let cell_height = size.cell_height() as i32;
    (size.padding_y() as i32 + line as i32 * cell_height, cell_width, cell_height)
}

fn color(color: Rgb) -> vtedraw::Color {
    // Repeat the byte, so that 0xff becomes 0xffff.
    let channel = |value: u8| u16::from(value) * 0x101;
    vtedraw::Color { r: channel(color.r), g: channel(color.g), b: channel(color.b) }
}

/// Pango weight for a font style name like "SemiBold".
fn style_weight(style: &str) -> i32 {
    let style = style.to_ascii_lowercase().replace([' ', '-'], "");
    // Longer names come before the names they contain.
    let weights = [
        ("thin", 100),
        ("extralight", 200),
        ("ultralight", 200),
        ("light", 300),
        ("medium", 500),
        ("semibold", 600),
        ("demibold", 600),
        ("extrabold", 800),
        ("ultrabold", 800),
        ("bold", 700),
        ("black", 900),
        ("heavy", 900),
    ];
    weights.iter().find(|(name, _)| style.contains(name)).map_or(0, |&(_, weight)| weight)
}

/// Lines to repaint for a set of damaged lines.
///
/// When text reaches into a neighbouring line, the old pixels of a changed line have to be erased
/// from that neighbour too.
fn repaint_lines(damaged: &[bool], overflow_top: bool, overflow_bottom: bool) -> Vec<bool> {
    (0..damaged.len())
        .map(|line| {
            damaged[line]
                || (overflow_top && damaged.get(line + 1) == Some(&true))
                || (overflow_bottom && line > 0 && damaged[line - 1])
        })
        .collect()
}

/// Ranges of consecutive set lines.
fn blocks(lines: &[bool]) -> Vec<Range<usize>> {
    let mut blocks: Vec<Range<usize>> = Vec::new();
    for (line, _) in lines.iter().enumerate().filter(|(_, set)| **set) {
        match blocks.last_mut() {
            Some(block) if block.end == line => block.end += 1,
            _ => blocks.push(line..line + 1),
        }
    }
    blocks
}

/// Columns sharing a background color.
#[derive(Debug, PartialEq)]
struct BackgroundRun {
    columns: Range<usize>,
    color: Rgb,
    alpha: f32,
}

/// Backgrounds of one line, to be painted in order.
fn background_runs(row: &[RenderableCell]) -> Vec<BackgroundRun> {
    let mut runs: Vec<BackgroundRun> = Vec::new();

    // Transparent cells show the default background, which is already there.
    for cell in row.iter().filter(|cell| cell.bg_alpha > 0.) {
        let start = cell.point.column.0;
        let end = start + columns(cell);

        match runs.last_mut() {
            Some(run)
                if run.columns.end == start
                    && run.color == cell.bg
                    && run.alpha == cell.bg_alpha =>
            {
                run.columns.end = end;
            },
            // A spacer with its own color, like below the cursor, paints over its wide char.
            _ => runs.push(BackgroundRun {
                columns: start..end,
                color: cell.bg,
                alpha: cell.bg_alpha,
            }),
        }
    }

    runs
}

fn columns(cell: &RenderableCell) -> usize {
    if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Underline {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// What the cells of a text run have in common.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct TextStyle {
    fg: Rgb,
    bg: Rgb,
    deco: Rgb,
    bold: bool,
    italic: bool,
    strikethrough: bool,
    underline: Underline,
}

impl TextStyle {
    fn new(cell: &RenderableCell) -> Self {
        let flags = cell.flags;
        let underline = if flags.contains(Flags::DOUBLE_UNDERLINE) {
            Underline::Double
        } else if flags.contains(Flags::UNDERCURL) {
            Underline::Curly
        } else if flags.contains(Flags::DOTTED_UNDERLINE) {
            Underline::Dotted
        } else if flags.contains(Flags::DASHED_UNDERLINE) {
            Underline::Dashed
        } else if flags.contains(Flags::UNDERLINE) {
            Underline::Single
        } else {
            Underline::None
        };

        Self {
            fg: cell.fg,
            bg: cell.bg,
            deco: cell.underline,
            bold: flags.contains(Flags::BOLD),
            italic: flags.contains(Flags::ITALIC),
            strikethrough: flags.contains(Flags::STRIKEOUT),
            underline,
        }
    }

    fn to_vtedraw(self) -> vtedraw::Style {
        vtedraw::Style {
            fg: color(self.fg),
            bg: color(self.bg),
            deco: color(self.deco),
            bg_alpha: 0.,
            // Backgrounds are painted separately, to replace rather than blend their alpha.
            draw_bg: false,
            bold: self.bold,
            italic: self.italic,
            strikethrough: self.strikethrough,
            overline: false,
            boxed: false,
            underline: match self.underline {
                Underline::None => vtedraw::Underline::None,
                Underline::Single => vtedraw::Underline::Single,
                Underline::Double => vtedraw::Underline::Double,
                Underline::Curly => vtedraw::Underline::Curly,
                Underline::Dotted => vtedraw::Underline::Dotted,
                Underline::Dashed => vtedraw::Underline::Dashed,
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RunCell {
    column: usize,
    columns: usize,
    /// This cell's part of [`TextRun::chars`].
    chars: Range<usize>,
}

/// Adjacent cells of one line drawn with the same style.
#[derive(Debug)]
struct TextRun {
    style: TextStyle,
    cells: Vec<RunCell>,
    chars: Vec<char>,
}

impl TextRun {
    fn end(&self) -> usize {
        self.cells.last().map_or(0, |cell| cell.column + cell.columns)
    }
}

/// Split one line into runs of text and decorations, leaving out cells without either.
fn text_runs(row: &[RenderableCell]) -> Vec<TextRun> {
    let mut runs: Vec<TextRun> = Vec::new();

    // The wide char before a spacer covers its column.
    for cell in row.iter().filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER)) {
        let style = TextStyle::new(cell);
        let hidden = cell.flags.contains(Flags::HIDDEN);
        let character = if hidden || cell.character == '\t' { ' ' } else { cell.character };
        let zerowidth = cell
            .extra
            .as_ref()
            .and_then(|extra| extra.zerowidth.as_deref())
            .filter(|_| !hidden)
            .unwrap_or_default();

        let decorated = style.strikethrough || style.underline != Underline::None;
        if character == ' ' && zerowidth.is_empty() && !decorated {
            continue;
        }

        let column = cell.point.column.0;
        if runs.last().is_none_or(|run| run.style != style || run.end() != column) {
            runs.push(TextRun { style, cells: Vec::new(), chars: Vec::new() });
        }
        let run = runs.last_mut().unwrap();

        let start = run.chars.len();
        run.chars.push(character);
        run.chars.extend_from_slice(zerowidth);
        run.cells.push(RunCell { column, columns: columns(cell), chars: start..run.chars.len() });
    }

    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    use alacritty_terminal::index::{Column, Point};

    use crate::display::content::RenderableCellExtra;
    use crate::renderer::string_cells;

    const FG: Rgb = Rgb::new(255, 255, 255);
    const BG: Rgb = Rgb::new(0, 0, 0);
    const RED: Rgb = Rgb::new(255, 0, 0);

    fn row(text: &str) -> Vec<RenderableCell> {
        string_cells(Point::new(0, Column(0)), FG, BG, text.chars()).collect()
    }

    fn texts(runs: &[TextRun]) -> Vec<String> {
        runs.iter().map(|run| run.chars.iter().collect()).collect()
    }

    #[test]
    fn spaces_and_style_changes_split_runs() {
        let mut cells = row("ab cdef");
        cells[5].flags.insert(Flags::BOLD);
        cells[6].flags.insert(Flags::BOLD);

        let runs = text_runs(&cells);
        assert_eq!(texts(&runs), ["ab", "cd", "ef"]);
        assert!(!runs[1].style.bold);
        assert!(runs[2].style.bold);
        assert_eq!(runs[2].cells[0].column, 5);
    }

    #[test]
    fn decorated_spaces_are_drawn() {
        let mut cells = row("a b");
        cells.iter_mut().for_each(|cell| cell.flags.insert(Flags::UNDERCURL));

        let runs = text_runs(&cells);
        assert_eq!(texts(&runs), ["a b"]);
        assert_eq!(runs[0].style.underline, Underline::Curly);
    }

    #[test]
    fn hidden_cells_and_tabs_have_no_text() {
        let mut cells = row("a\tb");
        cells[2].flags.insert(Flags::HIDDEN);

        assert_eq!(texts(&text_runs(&cells)), ["a"]);
    }

    #[test]
    fn wide_chars_cover_two_columns() {
        // Like all strings outside of the grid, this has a placeholder after the wide char.
        let cells = row("a漢 b");

        let runs = text_runs(&cells);
        assert_eq!(texts(&runs), ["a漢b"]);
        let columns: Vec<_> =
            runs[0].cells.iter().map(|cell| (cell.column, cell.columns)).collect();
        assert_eq!(columns, [(0, 1), (1, 2), (3, 1)]);
        assert_eq!(
            background_runs(&cells),
            [BackgroundRun { columns: 0..4, color: BG, alpha: 1. }]
        );
    }

    #[test]
    fn spacer_under_cursor_only_has_background() {
        let mut cells = row("漢 ");
        let mut spacer = cells[0].clone();
        spacer.point.column = Column(1);
        spacer.character = ' ';
        spacer.flags = Flags::WIDE_CHAR_SPACER;
        spacer.bg = RED;
        cells.push(spacer);

        assert_eq!(texts(&text_runs(&cells)), ["漢"]);
        let backgrounds = background_runs(&cells);
        assert_eq!(backgrounds.len(), 2);
        assert_eq!(backgrounds[1], BackgroundRun { columns: 1..2, color: RED, alpha: 1. });
    }

    #[test]
    fn combining_marks_stay_in_their_cell() {
        let mut cells = row("ex");
        cells[0].extra = Some(Box::new(RenderableCellExtra {
            zerowidth: Some(vec!['\u{301}']),
            hyperlink: None,
        }));

        let runs = text_runs(&cells);
        assert_eq!(runs[0].chars, ['e', '\u{301}', 'x']);
        assert_eq!(runs[0].cells[0].chars, 0..2);
        assert_eq!(runs[0].cells[1].chars, 2..3);
    }

    #[test]
    fn transparent_cells_have_no_background() {
        let mut cells = row("abc");
        cells[1].bg_alpha = 0.;

        let columns: Vec<_> = background_runs(&cells).into_iter().map(|run| run.columns).collect();
        assert_eq!(columns, [0..1, 2..3]);
    }

    #[test]
    fn damage_to_strips() {
        let damaged = [false, false, true, false, false, false, true, true];

        let exact = repaint_lines(&damaged, false, false);
        assert_eq!(blocks(&exact), [2..3, 6..8]);

        let above = repaint_lines(&damaged, true, false);
        assert_eq!(blocks(&above), [1..3, 5..8]);

        let both = repaint_lines(&damaged, true, true);
        assert_eq!(blocks(&both), [1..4, 5..8]);

        assert!(blocks(&[false; 3]).is_empty());
    }

    #[test]
    fn font_style_weights() {
        assert_eq!(style_weight("Regular"), 0);
        assert_eq!(style_weight("Light Italic"), 300);
        assert_eq!(style_weight("Extra-Light"), 200);
        assert_eq!(style_weight("SemiBold"), 600);
        assert_eq!(style_weight("Bold"), 700);
    }
}
