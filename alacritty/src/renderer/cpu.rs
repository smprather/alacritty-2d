//! Software renderer which draws with VTE's Cairo code into an X11 back pixmap.
//!
//! The pixmap keeps its content between frames, and what each line of it shows is
//! remembered. A frame compares that with what it should show: lines which moved
//! are copied, which VNC servers can pass on cheaply, and only lines which are
//! still wrong get painted. Terminal damage isn't needed for any of that.

use std::env;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;

use log::{debug, error, trace};
use winit::raw_window_handle::RawWindowHandle;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;

use crate::config::font::Font;
use crate::display::SizeInfo;
use crate::display::color::Rgb;
use crate::display::content::RenderableCell;
use crate::renderer::Error;
use crate::renderer::rects::RenderRect;

/// Frames the server may be behind before drawing is put off. One is normal, and
/// waiting for it would delay the echo of a keypress.
const MAX_FRAMES_PENDING: usize = 2;

/// Lines which have to be saved by a scroll to be worth it.
const MIN_LINES_SAVED: i32 = 2;

/// Glyphs whose fill patterns are anchored to the window instead of the cell, so
/// their pixels change when moved. See `MinifontCache::draw_graphic`.
const ANCHORED: [RangeInclusive<char>; 2] = ['\u{1fb95}'..='\u{1fb99}', '\u{1cc40}'..='\u{1cc47}'];

/// The patterns repeat every this many pixels.
const PATTERN_PERIOD: i32 = 8;

/// CPU drawing state of one window.
pub struct CpuRenderer {
    // The context draws into the canvas, so it must be dropped first.
    context: vtedraw::Context,
    canvas: Option<x11canvas::Canvas>,

    metrics: vtedraw::Metrics,

    /// Integer UI scale, used by VTE for line widths.
    scale_factor: i32,

    /// Repaint every frame completely, to have something to compare partial repaints against.
    force_full: bool,

    /// What the frame being assembled consists of.
    frame: Option<Frame>,

    /// What everything but the cells was, for the content of the back pixmap.
    look: Option<Look>,

    /// The content of each band of the back pixmap: the padding above the grid,
    /// the viewport lines, and the padding below. `None` must be repainted.
    shown: Vec<Option<Band>>,
}

/// Everything besides cells which changes the pixels of a frame.
#[derive(Debug, Copy, Clone, PartialEq)]
struct Look {
    size: SizeInfo,
    canvas: (i32, i32),
    background: Rgb,
    opacity: f32,
}

struct Frame {
    size: SizeInfo,
    background: Rgb,
    opacity: f32,
    cells: Vec<RenderableCell>,
    overlays: Vec<Overlay>,
}

/// Something drawn on top of the grid.
enum Overlay {
    Cells(Vec<RenderableCell>),
    Rects(Vec<RenderRect>),
}

/// What determines the pixels of a band: its own line, and the neighbours whose
/// text reaches into it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Band {
    above: Rc<Line>,
    own: Rc<Line>,
    below: Rc<Line>,
}

impl Band {
    fn anchored(&self) -> bool {
        self.above.anchored || self.own.anchored || self.below.anchored
    }
}

/// The parts of a line's cells which change its pixels.
#[derive(Debug, Default, PartialEq, Eq)]
struct Line {
    glyphs: Vec<Glyph>,
    anchored: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Glyph {
    column: usize,
    character: char,
    flags: Flags,
    fg: Rgb,
    bg: Rgb,
    underline: Rgb,
    bg_alpha: u32,
    zerowidth: Vec<char>,
}

impl Line {
    fn new(cells: &[RenderableCell]) -> Self {
        let glyphs: Vec<_> = cells
            .iter()
            .map(|cell| Glyph {
                column: cell.point.column.0,
                character: cell.character,
                flags: cell.flags,
                fg: cell.fg,
                bg: cell.bg,
                underline: cell.underline,
                bg_alpha: cell.bg_alpha.to_bits(),
                zerowidth: cell
                    .extra
                    .as_ref()
                    .and_then(|extra| extra.zerowidth.clone())
                    .unwrap_or_default(),
            })
            .collect();
        let anchored = glyphs
            .iter()
            .any(|glyph| ANCHORED.iter().any(|range| range.contains(&glyph.character)));

        Self { glyphs, anchored }
    }
}

/// Where things are in the window, in pixels.
#[derive(Debug, Copy, Clone)]
struct Layout {
    width: i32,
    height: i32,
    top: i32,
    cell_height: i32,
    lines: usize,
    overflow_top: i32,
    overflow_bottom: i32,
}

impl Layout {
    /// Top and bottom of a band. Band 0 is the top padding, then come the lines.
    fn band(&self, band: usize) -> (i32, i32) {
        let edge = |line: usize| self.top + line as i32 * self.cell_height;
        let (top, bottom) = match band {
            0 => (0, self.top),
            band if band <= self.lines => (edge(band - 1), edge(band)),
            _ => (edge(self.lines), self.height),
        };
        let top = top.clamp(0, self.height);
        (top, bottom.clamp(top, self.height))
    }

    fn bands(&self) -> usize {
        self.lines + 2
    }

    /// Pixels the text of a line may cover.
    fn text_span(&self, line: usize) -> (i32, i32) {
        let top = self.top + line as i32 * self.cell_height;
        (top - self.overflow_top, top + self.cell_height + self.overflow_bottom)
    }

    /// Set the flags of all bands with pixels in `top..bottom`.
    fn touch(&self, bands: &mut [bool], top: i32, bottom: i32) {
        for (band, touched) in bands.iter_mut().enumerate() {
            let (band_top, band_bottom) = self.band(band);
            *touched |= top.max(band_top) < bottom.min(band_bottom);
        }
    }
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
            force_full: env::var_os("ALACRITTY_CPU_FULL_REPAINT").is_some_and(|v| v == "1"),
            frame: None,
            look: None,
            shown: Vec::new(),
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
        self.invalidate();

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

        self.shown.clear();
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
        self.shown.clear();
    }

    /// Whether the server has kept up well enough to draw another frame.
    pub fn ready(&mut self) -> bool {
        self.canvas.as_mut().is_none_or(|canvas| canvas.frames_pending() < MAX_FRAMES_PENDING)
    }

    /// Repaint what was exposed since the last call, between frames.
    ///
    /// Returns whether this has to be called again soon: the window's event loop
    /// can't know when something arrives on the canvas's connection.
    pub fn service(&mut self) -> bool {
        let Some(canvas) = &mut self.canvas else { return false };

        // Order matters: once a frame is done, its exposures have all arrived.
        let busy = canvas.frames_pending() > 0 || canvas.scroll_pending();
        let exposed = canvas.take_exposed();
        if !exposed.is_empty() {
            if let Err(err) = canvas.present(&exposed) {
                debug!("Error repainting exposed area: {err}");
            }
        }

        busy
    }

    /// Start a frame with the cells of the whole viewport.
    pub fn draw_grid(
        &mut self,
        size: &SizeInfo,
        cells: Vec<RenderableCell>,
        background: Rgb,
        opacity: f32,
    ) {
        let overlays = Vec::new();
        self.frame = Some(Frame { size: *size, background, opacity, cells, overlays });
    }

    /// Draw cells on top of the grid, like the search bar.
    pub fn draw_overlay(&mut self, cells: Vec<RenderableCell>) {
        if let Some(frame) = &mut self.frame {
            frame.overlays.push(Overlay::Cells(cells));
        }
    }

    pub fn draw_rects(&mut self, rects: Vec<RenderRect>) {
        if let Some(frame) = &mut self.frame {
            frame.overlays.push(Overlay::Rects(rects));
        }
    }

    /// Bring the back pixmap up to date and copy what changed to the window.
    ///
    /// Everything is drawn here, since what has to be repainted depends on what
    /// is going to be drawn on top of the grid.
    pub fn present(&mut self) {
        let Some(frame) = self.frame.take() else { return };
        let Some(canvas) = &self.canvas else { return };
        let (width, height) = canvas.size();
        let size = &frame.size;

        let cell_height = (size.cell_height() as i32).max(1);
        let layout = Layout {
            width,
            height,
            top: size.padding_y() as i32,
            cell_height,
            lines: size.screen_lines(),
            // Text is clipped to this, so it never reaches further than one line.
            overflow_top: self.metrics.overflow_top.clamp(0, cell_height),
            overflow_bottom: self.metrics.overflow_bottom.clamp(0, cell_height),
        };

        // Cells arrive line by line.
        let mut rows: Vec<&[RenderableCell]> = vec![&[]; layout.lines];
        for row in frame.cells.chunk_by(|a, b| a.point.line == b.point.line) {
            if let Some(slot) = rows.get_mut(row[0].point.line) {
                *slot = row;
            }
        }
        let bands = bands(&layout, &rows);

        let mut overlaid = vec![false; layout.bands()];
        for overlay in &frame.overlays {
            match overlay {
                Overlay::Cells(cells) => {
                    for row in cells.chunk_by(|a, b| a.point.line == b.point.line) {
                        let (top, bottom) = layout.text_span(row[0].point.line);
                        layout.touch(&mut overlaid, top, bottom);
                    }
                },
                Overlay::Rects(rects) => {
                    for rect in rects {
                        let (_, y, _, height) = pixels(rect);
                        layout.touch(&mut overlaid, y, y + height);
                    }
                },
            }
        }

        let look = Look {
            size: *size,
            canvas: (width, height),
            background: frame.background,
            opacity: frame.opacity,
        };
        let full = self.force_full
            || self.look != Some(look)
            || self.shown.len() != layout.bands();
        if full {
            self.shown = vec![None; layout.bands()];
            self.look = Some(look);
        }

        // Move lines before painting anything, while pixmap and window agree.
        let mut copies = Vec::new();
        let mut moved = 0;
        if !full {
            // Only lines which are completely inside of the window can be moved.
            let fits = ((height - layout.top).max(0) / cell_height) as usize;
            let grid = 1..1 + layout.lines.min(fits);
            let movable = |band: &Band, shift: isize| {
                !band.anchored() || (shift as i32 * cell_height) % PATTERN_PERIOD == 0
            };
            let scroll = find_scroll(
                &self.shown[grid.clone()],
                &bands[grid.clone()],
                &overlaid[grid],
                movable,
            );

            if let Some(scroll) = scroll {
                let (first, end) = (scroll.lines.start, scroll.lines.end);
                let source = first.wrapping_add_signed(-scroll.shift)
                    ..end.wrapping_add_signed(-scroll.shift);
                let top = first.min(source.start);
                let bottom = end.max(source.end);
                let area = x11canvas::Rect {
                    x: 0,
                    y: layout.top + top as i32 * cell_height,
                    width,
                    height: (bottom - top) as i32 * cell_height,
                };

                let Some(canvas) = &mut self.canvas else { return };
                match canvas.scroll(area, scroll.shift as i32 * cell_height) {
                    Ok(rest) => {
                        copies = rest;
                        moved = scroll.lines.len();
                        apply_scroll(&mut self.shown[1..], &scroll, movable);
                    },
                    Err(err) => {
                        debug!("Error scrolling: {err}");
                        self.shown.fill(None);
                    },
                }
            }
        }

        let repaint: Vec<bool> = (0..layout.bands())
            .map(|i| overlaid[i] || self.shown[i].as_ref() != Some(&bands[i]))
            .collect();

        for block in blocks(&repaint) {
            let top = layout.band(block.start).0;
            let bottom = layout.band(block.end - 1).1;
            if bottom <= top {
                continue;
            }

            self.context.push_clip(0, top, width, bottom - top);
            self.context.clear(
                0,
                top,
                width,
                bottom - top,
                color(frame.background),
                f64::from(frame.opacity),
            );
            self.paint_block(size, &layout, &rows, (top, bottom));
            self.context.pop_clip();

            copies.push(x11canvas::Rect { x: 0, y: top, width, height: bottom - top });
        }

        for overlay in &frame.overlays {
            match overlay {
                Overlay::Cells(cells) => {
                    for row in cells.chunk_by(|a, b| a.point.line == b.point.line) {
                        self.paint_backgrounds(size, row);
                        self.paint_text(size, &layout, row);
                    }
                },
                Overlay::Rects(rects) => self.fill_rects(rects),
            }
        }

        let painted = repaint[1..=layout.lines].iter().filter(|&&line| line).count();
        let presented = if full {
            layout.lines
        } else {
            (1..=layout.lines)
                .filter(|&band| {
                    let (top, bottom) = layout.band(band);
                    copies.iter().any(|copy| copy.y < bottom && top < copy.y + copy.height)
                })
                .count()
        };
        trace!("cpu frame: moved {moved} painted {painted} presented {presented} lines");

        for ((shown, band), &overlaid) in self.shown.iter_mut().zip(bands).zip(&overlaid) {
            *shown = (!overlaid).then_some(band);
        }

        let Some(canvas) = &mut self.canvas else { return };
        copies.extend(canvas.take_exposed());
        if let Err(err) = canvas.present(&copies).and_then(|()| canvas.mark_frame()) {
            debug!("Error presenting frame: {err}");
            self.shown.clear();
        }
    }

    fn fill_rects(&mut self, rects: &[RenderRect]) {
        for rect in rects {
            let (x, y, width, height) = pixels(rect);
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

    /// Paint the cleared pixels `top..bottom` of the grid and padding.
    fn paint_block(
        &mut self,
        size: &SizeInfo,
        layout: &Layout,
        rows: &[&[RenderableCell]],
        (top, bottom): (i32, i32),
    ) {
        let overlaps = |(start, end): (i32, i32)| start < bottom && top < end;

        // All backgrounds come first, so they don't cover text reaching in from another line.
        for (line, row) in rows.iter().enumerate() {
            if overlaps(layout.band(line + 1)) {
                self.paint_backgrounds(size, row);
            }
        }

        // Lines next to the block keep their pixels, but their text reaches into it.
        for (line, row) in rows.iter().enumerate() {
            if overlaps(layout.text_span(line)) {
                self.paint_text(size, layout, row);
            }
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

    fn paint_text(&mut self, size: &SizeInfo, layout: &Layout, row: &[RenderableCell]) {
        let Some(line) = row.first().map(|cell| cell.point.line) else { return };
        let (y, cell_width, _) = cell_geometry(size, line);

        // Fallback fonts can be taller than the metrics say. Cutting that off makes a line's
        // reach the same however much is repainted.
        let (top, bottom) = layout.text_span(line);
        self.context.push_clip(0, top, layout.width, bottom - top);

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

        self.context.pop_clip();
    }
}

/// What each band has to show.
fn bands(layout: &Layout, rows: &[&[RenderableCell]]) -> Vec<Band> {
    let empty = Rc::new(Line::default());
    let lines: Vec<_> = rows.iter().map(|row| Rc::new(Line::new(row))).collect();
    let line = |line: Option<usize>| {
        line.and_then(|line| lines.get(line)).unwrap_or(&empty).clone()
    };
    // Lines whose text reaches into the one at `i` from above and below.
    let above = |i: usize| line(i.checked_sub(1).filter(|_| layout.overflow_bottom > 0));
    let below = |i: usize| line(Some(i + 1).filter(|_| layout.overflow_top > 0));

    let mut bands = Vec::with_capacity(layout.bands());
    let first = line(Some(0).filter(|_| layout.overflow_top > 0));
    bands.push(Band { above: empty.clone(), own: empty.clone(), below: first });
    for i in 0..layout.lines {
        bands.push(Band { above: above(i), own: line(Some(i)), below: below(i) });
    }
    let last = above(layout.lines);
    bands.push(Band { above: last, own: empty.clone(), below: empty.clone() });

    bands
}

/// Lines to get by copying the lines `shift` above them (negative: below).
#[derive(Debug, PartialEq, Eq)]
struct Scroll {
    lines: Range<usize>,
    shift: isize,
}

/// The copy of one band of lines which saves the most repainting.
///
/// `shown` is what the lines show now, `new` what they should show. Lines which
/// are `overlaid` get repainted no matter what.
fn find_scroll<T: PartialEq>(
    shown: &[Option<T>],
    new: &[T],
    overlaid: &[bool],
    movable: impl Fn(&T, isize) -> bool,
) -> Option<Scroll> {
    let lines = new.len();
    let in_place: Vec<bool> =
        shown.iter().zip(new).map(|(shown, new)| shown.as_ref() == Some(new)).collect();
    let mut best = None;
    let mut saved = MIN_LINES_SAVED - 1;

    // Short distances first, so they win ties.
    for shift in (1..lines as isize).flat_map(|shift| [-shift, shift]) {
        let distance = shift.unsigned_abs();
        let targets = if shift > 0 { distance..lines } else { 0..lines - distance };

        // Maximum subarray: every line the copy gets right counts, every line it
        // breaks costs, and the rest is repainted either way.
        let (mut start, mut sum) = (targets.start, 0);
        for line in targets {
            let source = line.wrapping_add_signed(-shift);
            let matches = shown[source]
                .as_ref()
                .is_some_and(|band| *band == new[line] && movable(band, shift));
            let weight =
                if overlaid[line] { 0 } else { i32::from(matches) - i32::from(in_place[line]) };

            if sum <= 0 {
                (start, sum) = (line, 0);
            }
            sum += weight;

            if sum > saved {
                saved = sum;
                best = Some(Scroll { lines: start..line + 1, shift });
            }
        }
    }

    best
}

/// Update what the lines show after a copy.
fn apply_scroll<T: Clone>(
    shown: &mut [Option<T>],
    scroll: &Scroll,
    movable: impl Fn(&T, isize) -> bool,
) {
    let old = shown.to_vec();
    for line in scroll.lines.clone() {
        let source = line.wrapping_add_signed(-scroll.shift);
        shown[line] = old[source].clone().filter(|band| movable(band, scroll.shift));
    }
}

/// Position and size of a rectangle in whole pixels.
fn pixels(rect: &RenderRect) -> (i32, i32, i32, i32) {
    let x = rect.x.round() as i32;
    let y = rect.y.round() as i32;
    let width = (rect.x + rect.width).round() as i32 - x;
    let height = (rect.y + rect.height).round() as i32 - y;
    (x, y, width, height)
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
    fn lines_form_blocks() {
        let lines = [false, true, true, false, true];
        assert_eq!(blocks(&lines), [1..3, 4..5]);
        assert!(blocks(&[false; 3]).is_empty());
    }

    /// The copy found, and the lines which still need painting after it. Every
    /// line is one character, and `overlaid` lists lines with something on top.
    fn scroll(old: &str, new: &str, overlaid: &[usize]) -> (Option<Scroll>, Vec<usize>) {
        let mut shown: Vec<_> = old.chars().map(Some).collect();
        let new: Vec<_> = new.chars().collect();
        let overlaid: Vec<_> = (0..new.len()).map(|line| overlaid.contains(&line)).collect();

        let found = find_scroll(&shown, &new, &overlaid, |_, _| true);
        if let Some(found) = &found {
            apply_scroll(&mut shown, found, |_, _| true);
        }
        let paint =
            (0..new.len()).filter(|&i| overlaid[i] || shown[i] != Some(new[i])).collect();

        (found, paint)
    }

    fn copy(lines: Range<usize>, shift: isize) -> Option<Scroll> {
        Some(Scroll { lines, shift })
    }

    #[test]
    fn scroll_up_and_down() {
        assert_eq!(scroll("abcdef", "bcdefg", &[]), (copy(0..5, -1), vec![5]));
        assert_eq!(scroll("abcdef", "zabcde", &[]), (copy(1..6, 1), vec![0]));
    }

    #[test]
    fn scroll_inside_region() {
        // The first and last line stay, like with status lines.
        assert_eq!(scroll("Tabcde$", "Tbcdex$", &[]), (copy(1..5, -1), vec![5]));
        assert_eq!(scroll("Tabcde$", "Txabcd$", &[]), (copy(2..6, 1), vec![1]));
    }

    #[test]
    fn several_scrolls_at_once() {
        // Three scrolls between two frames are one copy.
        assert_eq!(scroll("abcdefgh", "defghijk", &[]), (copy(0..5, -3), vec![5, 6, 7]));
    }

    #[test]
    fn repeated_and_blank_lines() {
        // Nothing to gain: the lines are right where they are.
        assert_eq!(scroll("      ", "      ", &[]), (None, vec![]));
        assert_eq!(scroll("xxxxxx", "xxxxxx", &[]), (None, vec![]));
        // Text above blank lines only has to move as far as it differs.
        assert_eq!(scroll("abcd    ", "bcde    ", &[]), (copy(0..3, -1), vec![3]));
        // Alternating lines scroll by one, not by any larger odd distance.
        assert_eq!(scroll("ababab", "bababa", &[]), (copy(0..5, -1), vec![5]));
    }

    #[test]
    fn nothing_to_gain() {
        assert_eq!(scroll("abcdef", "uvwxyz", &[]), (None, vec![0, 1, 2, 3, 4, 5]));
        // Saving a single line isn't worth it.
        assert_eq!(scroll("abcdef", "bvwxyz", &[]).0, None);
        assert_eq!(scroll("abc", "abc", &[]), (None, vec![]));
    }

    #[test]
    fn one_band_bridges_lines_which_changed() {
        // Repainting a changed line in the middle beats two copies.
        assert_eq!(scroll("abcdefgh", "bcdXfghi", &[]), (copy(0..7, -1), vec![3, 7]));
    }

    #[test]
    fn overlaid_lines() {
        // Lines which get something drawn on them are painted in any case.
        assert_eq!(scroll("abcdef", "bcdefg", &[2]), (copy(0..5, -1), vec![2, 5]));

        // What was under an overlay is unknown and can't be copied.
        let mut shown = vec![Some('a'), Some('b'), None, Some('d'), Some('e')];
        let new = ['b', 'c', 'd', 'e', 'f'];
        let found = find_scroll(&shown, &new, &[false; 5], |_, _| true).unwrap();
        apply_scroll(&mut shown, &found, |_, _| true);
        assert_ne!(shown[1], Some('c'));
    }

    #[test]
    fn anchored_patterns_only_move_by_whole_periods() {
        let mut shown = vec![Some('a'), Some('b'), Some('#'), Some('d')];
        let movable = |line: &char, _| *line != '#';
        let new = ['b', '#', 'd', 'e'];
        let found = find_scroll(&shown, &new, &[false; 4], movable).unwrap();
        apply_scroll(&mut shown, &found, movable);
        assert_ne!(shown[1], Some('#'));
    }

    #[test]
    fn neighbours_are_part_of_a_band_with_overflow() {
        let layout = Layout {
            width: 10,
            height: 40,
            top: 2,
            cell_height: 10,
            lines: 3,
            overflow_top: 0,
            overflow_bottom: 0,
        };
        let cells = [row("a"), row("b"), row("c")];
        let rows: Vec<_> = cells.iter().map(Vec::as_slice).collect();

        let exact = bands(&layout, &rows);
        assert!(exact[1].above.glyphs.is_empty() && exact[1].below.glyphs.is_empty());
        assert_eq!(exact[0], exact[4]);

        let overflowing = Layout { overflow_top: 1, overflow_bottom: 1, ..layout };
        let both = bands(&overflowing, &rows);
        assert_eq!(both[2].above, exact[1].own);
        assert_eq!(both[2].below, exact[3].own);
        // The padding shows what reaches out of the first and last line.
        assert_eq!(both[0].below, exact[1].own);
        assert_eq!(both[4].above, exact[3].own);

        assert_eq!(layout.band(0), (0, 2));
        assert_eq!(layout.band(3), (22, 32));
        assert_eq!(layout.band(4), (32, 40));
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
