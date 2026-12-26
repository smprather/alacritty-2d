//! Software renderer which draws with VTE's Cairo code into an X11 back pixmap.
//!
//! The pixmap keeps its content between frames, and what every cell of it shows
//! is remembered. A frame compares that with what it should show: rectangles
//! which moved are copied, which VNC servers can pass on cheaply, and only what
//! is still wrong gets painted and sent to the window. Terminal damage isn't
//! needed for any of that.

use std::env;
use std::ops::{Range, RangeInclusive};
use std::time::{Duration, Instant};

use log::{Level, debug, error, log_enabled, trace};
use winit::raw_window_handle::RawWindowHandle;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;

use crate::config::font::{Antialiasing, Font, Hinting};
use crate::display::SizeInfo;
use crate::display::color::Rgb;
use crate::display::content::RenderableCell;
use crate::renderer::Error;
use crate::renderer::cpu_diff::{self, ANCHORED, Key, UNKNOWN};
use crate::renderer::rects::RenderRect;

/// Lines of text to send at once while repainting the whole window.
const PART_LINES: usize = 14;

/// Frames the server may be behind before drawing is put off. One is normal, and
/// waiting for it would delay the echo of a keypress.
const MAX_FRAMES_PENDING: usize = 2;

/// Glyphs whose fill patterns are anchored to the window instead of the cell, so
/// their pixels change when moved. See `MinifontCache::draw_graphic`.
const ANCHORED_CHARS: [RangeInclusive<char>; 2] =
    ['\u{1fb95}'..='\u{1fb99}', '\u{1cc40}'..='\u{1cc47}'];

/// Frames in a row which send much of the window, before output counts as bulk.
const BULK_FRAMES: u32 = 3;
/// Part of the window which makes a frame count for that: one in this many pixels.
const BULK_PART: i64 = 20;
/// Large frames further apart than this aren't a stream of output.
const BULK_GAP: Duration = Duration::from_millis(250);
/// Time between bulk frames. Nobody reads 60 frames a second of it, but the X server and a remote
/// desktop have to process each one.
const MIN_BULK_INTERVAL: Duration = Duration::from_millis(33);
const MAX_BULK_INTERVAL: Duration = Duration::from_millis(100);
/// Share of the X server's time which bulk frames may take: one part in this many.
const BULK_SERVER_SHARE: u32 = 4;

/// Measures how long a frame keeps the X server busy.
///
/// A VNC server encodes a frame after it has answered the frame's marker, and answers nothing
/// while it does. So a second marker is sent once the first is back, and timed.
#[derive(Clone, Copy)]
enum Probe {
    Frame(Instant),
    After(Instant),
}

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

    /// What each unit of the back pixmap shows: the padding around the grid and
    /// the cells. [`UNKNOWN`] units must be repainted.
    shown: Vec<Key>,

    /// Large frames drawn in a row, and when the last one was.
    large_frames: u32,
    last_large_frame: Option<Instant>,

    probe: Option<Probe>,
    /// How long recent bulk frames kept the server busy.
    server_time: Duration,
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

/// Mix a word into a hash.
fn mix(hash: u64, word: u64) -> u64 {
    let product = u128::from(hash ^ word) * u128::from(0x9e37_79b9_7f4a_7c15_u64);
    product as u64 ^ (product >> 64) as u64
}

/// Hash of everything in a cell which changes its pixels.
fn glyph_hash(cell: &RenderableCell) -> u64 {
    let rgb = |c: Rgb| u64::from(c.r) << 16 | u64::from(c.g) << 8 | u64::from(c.b);
    let text = u64::from(cell.character) | u64::from(cell.flags.bits()) << 32;
    let colors = rgb(cell.fg) | rgb(cell.bg) << 24;
    let rest = rgb(cell.underline) | u64::from(cell.bg_alpha.to_bits()) << 24;

    let mut hash = mix(mix(mix(1, text), colors), rest);
    if let Some(zerowidth) = cell.extra.as_ref().and_then(|extra| extra.zerowidth.as_ref()) {
        for &c in zerowidth {
            hash = mix(hash, u64::from(c));
        }
    }

    let anchored = ANCHORED_CHARS.iter().any(|range| range.contains(&cell.character));
    hash & !ANCHORED | if anchored { ANCHORED } else { 0 }
}

/// The hashes of one line's units. 0 is an empty cell.
fn line_hashes(row: &[RenderableCell], line: &mut [u64]) {
    for cell in row {
        // Unit 0 is the left padding.
        let unit = cell.point.column.0 + 1;
        if unit + 1 >= line.len() {
            break;
        }
        let hash = glyph_hash(cell);
        line[unit] = hash;
        if cell.flags.contains(Flags::WIDE_CHAR) && unit + 2 < line.len() {
            // The second column. A spacer with its own colors, like below the cursor,
            // follows and replaces this.
            line[unit + 1] = mix(hash, 2) & !ANCHORED | hash & ANCHORED;
        }
    }
}

/// Hash of up to three things next to each other, keeping their anchored bits.
fn combine([a, b, c]: [u64; 3]) -> u64 {
    mix(mix(mix(3, a), b), c) & !ANCHORED | (a | b | c) & ANCHORED
}

/// The keys of all units, band by band.
fn unit_keys(layout: &Layout, rows: &[&[RenderableCell]]) -> Vec<Key> {
    let units = layout.units();
    let mut lines = vec![0; rows.len() * units];
    for (row, line) in rows.iter().zip(lines.chunks_mut(units)) {
        line_hashes(row, line);
    }
    let empty = vec![0; units];

    let mut keys = Vec::with_capacity(layout.bands() * units);
    let mut stacks = vec![0; units + 2];
    for band in 0..layout.bands() {
        let line = |line: Option<usize>| {
            line.filter(|&line| line < rows.len())
                .map_or(&empty[..], |line| &lines[line * units..(line + 1) * units])
        };
        // The line of this band, and those whose text reaches into it.
        let own = line(band.checked_sub(1));
        let above = line(band.checked_sub(2).filter(|_| layout.overflow_bottom > 0));
        let below = line(Some(band).filter(|_| layout.overflow_top > 0));

        for unit in 0..units {
            // Without neighbours the cell's own hash says it all.
            stacks[unit + 1] = match [above[unit], own[unit], below[unit]] {
                [0, own, 0] => own,
                stack => combine(stack),
            };
        }
        // The lowest bit keeps keys from being UNKNOWN.
        keys.extend(stacks.windows(3).map(|w| combine([w[0], w[1], w[2]]) | 1));
    }

    keys
}

/// Where things are in the window, in pixels.
#[derive(Debug, Copy, Clone)]
struct Layout {
    width: i32,
    height: i32,
    left: i32,
    top: i32,
    cell_width: i32,
    cell_height: i32,
    columns: usize,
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

    /// Left and right edge of a unit. Unit 0 is the left padding, then come the columns.
    fn unit(&self, unit: usize) -> (i32, i32) {
        let edge = |column: usize| self.left + column as i32 * self.cell_width;
        let (left, right) = match unit {
            0 => (0, self.left),
            unit if unit <= self.columns => (edge(unit - 1), edge(unit)),
            _ => (edge(self.columns), self.width),
        };
        let left = left.clamp(0, self.width);
        (left, right.clamp(left, self.width))
    }

    fn units(&self) -> usize {
        self.columns + 2
    }

    /// Pixels covered by a rectangle of units.
    fn rect(&self, bands: &Range<usize>, units: &Range<usize>) -> x11canvas::Rect {
        let (x, right) = (self.unit(units.start).0, self.unit(units.end - 1).1);
        let (y, bottom) = (self.band(bands.start).0, self.band(bands.end - 1).1);
        x11canvas::Rect { x, y, width: right - x, height: bottom - y }
    }

    /// Pixels the text of a line may cover vertically.
    fn text_span(&self, line: usize) -> (i32, i32) {
        let top = self.top + line as i32 * self.cell_height;
        (top - self.overflow_top, top + self.cell_height + self.overflow_bottom)
    }

    /// Set the flags of all units with pixels in the rectangle.
    fn touch(&self, set: &mut [bool], x: Range<i32>, y: Range<i32>) {
        let overlaps = |(start, end): (i32, i32), other: &Range<i32>| {
            start.max(other.start) < end.min(other.end)
        };
        for (band, line) in set.chunks_mut(self.units()).enumerate() {
            if overlaps(self.band(band), &y) {
                for (unit, set) in line.iter_mut().enumerate() {
                    *set |= overlaps(self.unit(unit), &x);
                }
            }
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
            large_frames: 0,
            last_large_frame: None,
            probe: None,
            server_time: Duration::ZERO,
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
            antialias: match font.antialiasing {
                Antialiasing::Default => vtedraw::Antialias::Default,
                Antialiasing::None => vtedraw::Antialias::None,
                Antialiasing::Grayscale => vtedraw::Antialias::Gray,
                Antialiasing::Subpixel => vtedraw::Antialias::Subpixel,
            },
            hint: match font.hinting {
                Hinting::Default => vtedraw::Hint::Default,
                Hinting::None => vtedraw::Hint::None,
                Hinting::Slight => vtedraw::Hint::Slight,
                Hinting::Medium => vtedraw::Hint::Medium,
                Hinting::Full => vtedraw::Hint::Full,
            },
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

    /// The least time between frames while output keeps changing much of the window.
    pub fn bulk_interval(&self) -> Option<Duration> {
        (self.large_frames >= BULK_FRAMES).then(|| {
            (self.server_time * BULK_SERVER_SHARE).clamp(MIN_BULK_INTERVAL, MAX_BULK_INTERVAL)
        })
    }

    fn start_probe(&mut self) {
        // The server is still busy with an earlier frame, which is a measurement too.
        if let Some(Probe::Frame(at) | Probe::After(at)) = self.probe {
            self.server_time = self.server_time.max(at.elapsed());
        }
        self.probe = (self.large_frames > 0).then(|| Probe::Frame(Instant::now()));
    }

    fn advance_probe(&mut self) {
        let Some(canvas) = &mut self.canvas else { return };
        if canvas.frames_pending() > 0 {
            return;
        }
        self.probe = match self.probe {
            Some(Probe::Frame(at)) => canvas.mark_frame().is_ok().then_some(Probe::After(at)),
            Some(Probe::After(at)) => {
                self.server_time = (self.server_time * 3 + at.elapsed()) / 4;
                None
            },
            None => None,
        };
    }

    fn count_large_frame(&mut self, sent: i64, window: i64) {
        let now = Instant::now();
        let streak = self.last_large_frame.is_some_and(|last| now - last < BULK_GAP);
        if sent * BULK_PART < window {
            self.large_frames = 0;
        } else {
            self.large_frames = if streak { self.large_frames.saturating_add(1) } else { 1 };
            self.last_large_frame = Some(now);
        }
    }

    /// Repaint what was exposed since the last call, between frames.
    ///
    /// Returns whether this has to be called again soon: the window's event loop
    /// can't know when something arrives on the canvas's connection.
    pub fn service(&mut self) -> bool {
        self.advance_probe();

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
        let started = Instant::now();
        let Some(canvas) = &self.canvas else { return };
        let (width, height) = canvas.size();
        let size = &frame.size;

        let cell_height = (size.cell_height() as i32).max(1);
        let layout = Layout {
            width,
            height,
            left: size.padding_x() as i32,
            top: size.padding_y() as i32,
            cell_width: (size.cell_width() as i32).max(1),
            cell_height,
            columns: size.columns(),
            lines: size.screen_lines(),
            // Text is clipped to this, so it never reaches further than one line.
            overflow_top: self.metrics.overflow_top.clamp(0, cell_height),
            overflow_bottom: self.metrics.overflow_bottom.clamp(0, cell_height),
        };
        let units = layout.units();

        // Cells arrive line by line.
        let mut rows: Vec<&[RenderableCell]> = vec![&[]; layout.lines];
        for row in frame.cells.chunk_by(|a, b| a.point.line == b.point.line) {
            if let Some(slot) = rows.get_mut(row[0].point.line) {
                *slot = row;
            }
        }

        let new = unit_keys(&layout, &rows);

        let mut overlaid = vec![false; new.len()];
        for overlay in &frame.overlays {
            match overlay {
                Overlay::Cells(cells) => {
                    for row in cells.chunk_by(|a, b| a.point.line == b.point.line) {
                        let (top, bottom) = layout.text_span(row[0].point.line);
                        // Glyphs reach at most one cell further.
                        let first = row[0].point.column.0 as i32 - 1;
                        let last = row.last().map_or(0, |cell| cell.point.column.0) as i32 + 3;
                        let x = |column: i32| layout.left + column * layout.cell_width;
                        layout.touch(&mut overlaid, x(first)..x(last), top..bottom);
                    }
                },
                Overlay::Rects(rects) => {
                    for rect in rects {
                        let (x, y, width, height) = pixels(rect);
                        layout.touch(&mut overlaid, x..x + width, y..y + height);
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
        let full = self.force_full || self.look != Some(look) || self.shown.len() != new.len();
        if full {
            self.shown = vec![UNKNOWN; new.len()];
            self.look = Some(look);
        }

        // Copy before painting anything, while pixmap and window agree.
        let mut present = Vec::new();
        let mut copies = Vec::new();
        if !full {
            // Only lines which are completely inside of the window can be copied.
            let fits = ((height - layout.top).max(0) / cell_height) as usize;
            let grid = 1..1 + layout.lines.min(fits);
            let diff = cpu_diff::Frame { width: units, new: &new, overlaid: &overlaid };
            copies = cpu_diff::find_copies(&mut self.shown, &diff, grid, cell_height);
        }

        let mut moved = 0;
        for copy in &copies {
            let dy = copy.shift as i32 * cell_height;
            let source = copy.rows.start.wrapping_add_signed(-copy.shift);
            let bands = copy.rows.start.min(source)
                ..copy.rows.end.max(copy.rows.end.wrapping_add_signed(-copy.shift));
            let area = layout.rect(&bands, &copy.columns);
            moved += copy.rows.len() * copy.columns.len();

            let Some(canvas) = &mut self.canvas else { return };
            // What the window couldn't scroll is copied right away, so a following
            // scroll doesn't move stale content.
            let result = canvas.scroll(area, dy).and_then(|rest| {
                canvas.present(&rest)?;
                present.extend(rest);
                Ok(())
            });
            if let Err(err) = result {
                debug!("Error scrolling: {err}");
                self.shown.fill(UNKNOWN);
            }
        }

        let mut repaint: Vec<bool> =
            (0..new.len()).map(|i| overlaid[i] || self.shown[i] != new[i]).collect();
        // With most of the window changed, one rectangle is cheaper than many.
        if repaint.iter().filter(|&&unit| unit).count() * 3 > repaint.len() * 2 {
            repaint.fill(true);
        }

        let mut painted = 0;
        let mut rects = Vec::new();
        for (bands, columns) in cpu_diff::rectangles(&repaint, units) {
            let rect = layout.rect(&bands, &columns);
            if rect.width <= 0 || rect.height <= 0 {
                continue;
            }
            painted += bands.filter(|&band| band > 0 && band <= layout.lines).count()
                * (columns.end.min(units - 1) - columns.start.max(1));
            rects.push(rect);
        }

        self.paint(size, &layout, &rows, &rects, frame.background, frame.opacity);
        present.extend(rects);

        self.context.begin_batch();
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
        self.context.end_batch();

        let sent: i64 = present.iter().map(|r| i64::from(r.width) * i64::from(r.height)).sum();
        self.count_large_frame(sent, i64::from(width) * i64::from(height));
        self.start_probe();

        if log_enabled!(Level::Trace) {
            trace!(
                "cpu frame: moved {moved} painted {painted} cells, copies {}, presented {sent} \
                 pixels in {} rects, \
                 us {}",
                copies.len(),
                present.len(),
                started.elapsed().as_micros()
            );
        }

        for ((shown, key), &overlaid) in self.shown.iter_mut().zip(new).zip(&overlaid) {
            *shown = if overlaid { UNKNOWN } else { key };
        }

        let Some(canvas) = &mut self.canvas else { return };
        present.extend(canvas.take_exposed());
        if let Err(err) = canvas.present(&present).and_then(|()| canvas.mark_frame()) {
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

    /// Repaint parts of the back pixmap.
    ///
    /// Everything reaching into them is drawn offscreen with room for all of it,
    /// of which only the parts are kept. Without anything to keep out of it, the
    /// back pixmap is drawn to directly, which saves the server a copy of the window.
    fn paint(
        &mut self,
        size: &SizeInfo,
        layout: &Layout,
        rows: &[&[RenderableCell]],
        rects: &[x11canvas::Rect],
        background: Rgb,
        opacity: f32,
    ) {
        if rects.is_empty() {
            return;
        }
        let whole = x11canvas::Rect { x: 0, y: 0, width: layout.width, height: layout.height };
        let offscreen = !rects.contains(&whole);
        if offscreen && !self.context.begin_offscreen(layout.width, layout.height) {
            // With nowhere to draw, try again with the next frame.
            self.shown.clear();
            return;
        }

        self.context.begin_batch();
        for rect in rects {
            self.context.clear(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                color(background),
                f64::from(opacity),
            );
        }

        // All backgrounds come first, so they don't cover text reaching in from another line.
        // Each cell is drawn once, however many rectangles it reaches into.
        for (line, row) in rows.iter().enumerate() {
            for cells in near(layout, row, rects, layout.band(line + 1)) {
                self.paint_backgrounds(size, cells);
            }
        }
        // Lines next to a rectangle keep their pixels, but their text reaches into it.
        for (line, row) in rows.iter().enumerate() {
            // The server can already draw the first parts while the others are prepared. None of
            // it is visible before the back pixmap is copied to the window.
            if !offscreen && line % PART_LINES == 0 {
                self.context.end_batch();
                if let Some(Err(err)) = self.canvas.as_ref().map(|canvas| canvas.flush()) {
                    debug!("Error sending part of a frame: {err}");
                }
                self.context.begin_batch();
            }
            for cells in near(layout, row, rects, layout.text_span(line)) {
                self.paint_text(size, layout, cells);
            }
        }
        self.context.end_batch();

        if offscreen {
            let rects: Vec<_> = rects.iter().map(|r| (r.x, r.y, r.width, r.height)).collect();
            self.context.end_offscreen(&rects);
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
            let style = run.style.to_vtedraw();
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

            // Unusual glyphs can be of any width, so each is cut off one cell away.
            for group in cells.chunk_by(|a, b| is_plain(a.chars) && is_plain(b.chars)) {
                if is_plain(group[0].chars) {
                    self.context.draw_cells(group, &style);
                } else {
                    let cell = &group[0];
                    let width = (cell.columns + 2) * cell_width;
                    self.context.push_clip(cell.x - cell_width, top, width, bottom - top);
                    self.context.draw_cells(group, &style);
                    self.context.pop_clip();
                }
            }
        }

        self.context.pop_clip();
    }
}

/// The parts of a line with cells which can reach into any of the rectangles
/// from within `span`, its top and bottom.
fn near<'a>(
    layout: &Layout,
    row: &'a [RenderableCell],
    rects: &[x11canvas::Rect],
    (top, bottom): (i32, i32),
) -> impl Iterator<Item = &'a [RenderableCell]> + use<'a> {
    // A wide glyph starting two columns before a rectangle, up to the one next to it.
    let column = |x: i32| (x - layout.left).div_euclid(layout.cell_width);
    let mut ranges: Vec<_> = rects
        .iter()
        .filter(|rect| top < rect.y + rect.height && rect.y < bottom)
        .map(|rect| {
            let first = (column(rect.x) - 2).max(0) as usize;
            let last = (column(rect.x + rect.width - 1) + 3).max(0) as usize;
            first..last
        })
        .collect();
    ranges.sort_unstable_by_key(|range| range.start);
    ranges.dedup_by(|next, merged| {
        let touches = next.start <= merged.end;
        if touches {
            merged.end = merged.end.max(next.end);
        }
        touches
    });

    ranges.into_iter().map(move |range| {
        let start = row.partition_point(|cell| cell.point.column.0 < range.start);
        let end = row.partition_point(|cell| cell.point.column.0 < range.end);
        &row[start..end]
    })
}

/// Whether a cell's glyph is known to stay within a cell of its own.
fn is_plain(chars: &[char]) -> bool {
    matches!(chars, [' '..='~' | '\u{a0}'..='\u{ff}' | '\u{2500}'..='\u{259f}'])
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

    fn layout() -> Layout {
        Layout {
            width: 40,
            height: 40,
            left: 3,
            top: 2,
            cell_width: 10,
            cell_height: 10,
            columns: 3,
            lines: 3,
            overflow_top: 0,
            overflow_bottom: 0,
        }
    }

    #[test]
    fn units_cover_the_window() {
        let layout = layout();
        assert_eq!(layout.band(0), (0, 2));
        assert_eq!(layout.band(3), (22, 32));
        assert_eq!(layout.band(4), (32, 40));
        assert_eq!(layout.unit(0), (0, 3));
        assert_eq!(layout.unit(3), (23, 33));
        assert_eq!(layout.unit(4), (33, 40));
    }

    #[test]
    fn keys_depend_on_neighbours_which_reach_in() {
        let cells = [row("a"), row("b"), row("c")];
        let rows: Vec<_> = cells.iter().map(Vec::as_slice).collect();
        let mut changed = cells.clone();
        changed[0][0].character = 'z';
        let changed: Vec<_> = changed.iter().map(Vec::as_slice).collect();

        // Bands whose first column differs after changing the first line.
        let differing = |layout: &Layout| {
            let (a, b) = (unit_keys(layout, &rows), unit_keys(layout, &changed));
            let units = layout.units();
            (0..layout.bands()).filter(|i| a[i * units + 1] != b[i * units + 1]).collect::<Vec<_>>()
        };

        assert_eq!(differing(&layout()), [1]);
        let overflowing = Layout { overflow_top: 1, overflow_bottom: 1, ..layout() };
        assert_eq!(differing(&overflowing), [0, 1, 2]);
    }

    #[test]
    fn keys_depend_on_the_cells_next_to_them() {
        let layout = Layout { columns: 6, lines: 1, ..layout() };
        let before = row("abcdef");
        let mut after = row("abcdef");
        after[3].character = 'z';

        let a = unit_keys(&layout, &[&before]);
        let b = unit_keys(&layout, &[&after]);
        let units = layout.units();
        let differing: Vec<_> = (0..units).filter(|&i| a[units + i] != b[units + i]).collect();
        assert_eq!(differing, [3, 4, 5]);
    }

    /// Time spent finding out what to copy and paint: median and worst of many frames.
    ///
    ///     cargo test --release -p alacritty matching_time -- --ignored --nocapture
    #[test]
    #[ignore]
    fn matching_time() {
        // Text for line `n` of pane `pane`, different for every kind of worst case.
        let numbered = |pane: usize, n: usize, width: usize| -> String {
            format!("{pane} {n:08} the quick brown fox jumps over the lazy dog ")
                .chars()
                .cycle()
                .take(width)
                .collect()
        };
        let repetitive = |pane: usize, n: usize, width: usize| -> String {
            "ab  ".chars().cycle().skip((n + pane) % 3).take(width).collect()
        };
        let noise = |pane: usize, n: usize, width: usize| -> String {
            let mut state = (pane * 7919 + n * 104729 + 1) as u64;
            (0..width)
                .map(|_| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    char::from(b'!' + (state >> 40) as u8 % 90)
                })
                .collect()
        };

        for (columns, lines) in [(192, 56), (400, 100)] {
            // Six panes, two columns of three, moving by `speeds`.
            let screen = |text: &dyn Fn(usize, usize, usize) -> String, speeds: [usize; 6]| {
                (0..lines)
                    .map(|line| {
                        let pane = line * 3 / lines;
                        let left = text(pane, line + speeds[pane], columns / 2 - 1);
                        let right = text(pane + 3, line + speeds[pane + 3], columns / 2);
                        row(&format!("{left}|{right}"))
                    })
                    .collect::<Vec<_>>()
            };
            let layout = Layout {
                width: columns as i32 * 9 + 6,
                height: lines as i32 * 18 + 10,
                left: 3,
                top: 5,
                cell_width: 9,
                cell_height: 18,
                columns,
                lines,
                overflow_top: 1,
                overflow_bottom: 1,
            };

            let still = [0; 6];
            let cases = [
                ("nothing changed", screen(&numbered, still), screen(&numbered, still)),
                ("layout switch", screen(&numbered, still), screen(&noise, still)),
                ("all panes flood", screen(&numbered, still), screen(&numbered, [97; 6])),
                ("six speeds", screen(&numbered, still), screen(&numbered, [1, 2, 3, 4, 5, 6])),
                ("repetitive", screen(&repetitive, still), screen(&repetitive, [1, 2, 1, 2, 1, 2])),
                ("noise scrolling", screen(&noise, still), screen(&noise, [1, 2, 3, 4, 5, 6])),
            ];

            for (name, old, new) in cases {
                let old: Vec<_> = old.iter().map(Vec::as_slice).collect();
                let new: Vec<_> = new.iter().map(Vec::as_slice).collect();
                let shown = unit_keys(&layout, &old);
                let overlaid = vec![false; shown.len()];

                let (mut key_times, mut diff_times) = (Vec::new(), Vec::new());
                let (mut copies, mut paint) = (0, 0);
                for _ in 0..101 {
                    let start = Instant::now();
                    let keys = unit_keys(&layout, &new);
                    key_times.push(start.elapsed().as_micros());

                    let mut shown = shown.clone();
                    let start = Instant::now();
                    let frame =
                        cpu_diff::Frame { width: layout.units(), new: &keys, overlaid: &overlaid };
                    let found = cpu_diff::find_copies(&mut shown, &frame, 1..1 + lines, 18);
                    let repaint: Vec<_> =
                        keys.iter().zip(&shown).map(|(key, old)| key != old).collect();
                    let rects = cpu_diff::rectangles(&repaint, layout.units());
                    diff_times.push(start.elapsed().as_micros());
                    copies = found.len();
                    paint = repaint.iter().filter(|&&unit| unit).count();
                    assert!(rects.len() <= paint);
                }
                key_times.sort_unstable();
                diff_times.sort_unstable();
                println!(
                    "{columns}x{lines} {name:16} keys {:5}/{:5} us, matching {:5}/{:5} us \
                     (median/worst), {copies} copies, {paint} units to paint",
                    key_times[50], key_times[100], diff_times[50], diff_times[100],
                );
            }
        }
    }

    #[test]
    fn unusual_glyphs() {
        assert!(is_plain(&['a']) && is_plain(&['\u{2502}']));
        assert!(!is_plain(&['\u{6f22}']) && !is_plain(&['e', '\u{301}']));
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
