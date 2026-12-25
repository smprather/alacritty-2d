//! VTE's Cairo/Pango cell drawing, without a GTK widget.
//!
//! The C interface and the meaning of every value are in `include/vtedraw.h`.

use std::ffi::{CStr, CString, c_char, c_int};
use std::marker::PhantomData;
use std::ptr::NonNull;

use cairo_sys::cairo_t;

mod ffi {
    use super::{c_char, c_int, cairo_t};

    #[repr(C)]
    pub struct VtdContext {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct VtdCell {
        pub chars: *const u32,
        pub n_chars: u32,
        pub x: i32,
        pub y: i32,
        pub columns: i32,
    }

    #[repr(C)]
    pub struct VtdStyle {
        pub fg: super::Color,
        pub bg: super::Color,
        pub deco: super::Color,
        pub bg_alpha: f64,
        pub draw_bg: bool,
        pub bold: bool,
        pub italic: bool,
        pub strikethrough: bool,
        pub overline: bool,
        pub boxed: bool,
        pub underline: u8,
    }

    #[repr(C)]
    pub struct VtdFont {
        pub family: *const c_char,
        pub size_px: f64,
        pub weight: c_int,
        pub cell_width_scale: f64,
        pub cell_height_scale: f64,
        pub scale_factor: c_int,
        pub antialias: c_int,
        pub hint: c_int,
    }

    unsafe extern "C" {
        pub fn vtd_context_new() -> *mut VtdContext;
        pub fn vtd_context_free(ctx: *mut VtdContext);
        pub fn vtd_vte_version() -> *const c_char;
        pub fn vtd_set_font(ctx: *mut VtdContext, font: *const VtdFont) -> bool;
        pub fn vtd_get_metrics(ctx: *const VtdContext, metrics: *mut super::Metrics);
        pub fn vtd_set_target(ctx: *mut VtdContext, cr: *mut cairo_t);
        pub fn vtd_push_clip(ctx: *mut VtdContext, x: c_int, y: c_int, w: c_int, h: c_int);
        pub fn vtd_pop_clip(ctx: *mut VtdContext);
        pub fn vtd_clear(
            ctx: *mut VtdContext,
            x: c_int,
            y: c_int,
            w: c_int,
            h: c_int,
            color: super::Color,
            alpha: f64,
        );
        pub fn vtd_fill_rect(
            ctx: *mut VtdContext,
            x: c_int,
            y: c_int,
            w: c_int,
            h: c_int,
            color: super::Color,
            alpha: f64,
        );
        pub fn vtd_stroke_rect(
            ctx: *mut VtdContext,
            x: c_int,
            y: c_int,
            w: c_int,
            h: c_int,
            color: super::Color,
        );
        pub fn vtd_begin_batch(ctx: *mut VtdContext);
        pub fn vtd_end_batch(ctx: *mut VtdContext);
        pub fn vtd_set_caching(ctx: *mut VtdContext, caching: bool);
        pub fn vtd_draw_cells(
            ctx: *mut VtdContext,
            cells: *const VtdCell,
            n_cells: usize,
            style: *const VtdStyle,
        );
    }
}

/// The surface behind [`Context::begin_offscreen`].
struct Offscreen {
    cr: *mut cairo_t,
    size: (i32, i32),
}

impl Offscreen {
    fn new(like: *mut cairo_t, width: i32, height: i32) -> Option<Self> {
        // SAFETY: `like` is live; the surface's reference passes to the new context.
        unsafe {
            let surface = cairo_sys::cairo_surface_create_similar(
                cairo_sys::cairo_get_target(like),
                cairo_sys::CONTENT_COLOR_ALPHA,
                width,
                height,
            );
            let cr = cairo_sys::cairo_create(surface);
            cairo_sys::cairo_surface_destroy(surface);
            let offscreen = Self { cr, size: (width, height) };
            (cairo_sys::cairo_status(cr) == cairo_sys::STATUS_SUCCESS).then_some(offscreen)
        }
    }
}

impl Drop for Offscreen {
    fn drop(&mut self) {
        // SAFETY: we own the context.
        unsafe { cairo_sys::cairo_destroy(self.cr) }
    }
}

/// 16 bits per channel, not premultiplied.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    pub r: u16,
    pub g: u16,
    pub b: u16,
}

/// One displayed cell. `(x, y)` is its top-left corner in pixels.
#[derive(Clone, Copy, Debug)]
pub struct Cell<'a> {
    /// Base character followed by combining marks; empty draws no text.
    pub chars: &'a [char],
    pub x: i32,
    pub y: i32,
    pub columns: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// Everything the cells of one run share.
#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    /// Colours the underline only.
    pub deco: Color,
    pub bg_alpha: f64,
    pub draw_bg: bool,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub overline: bool,
    pub boxed: bool,
    pub underline: Underline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Antialias {
    #[default]
    Default,
    None,
    Gray,
    Subpixel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hint {
    #[default]
    Default,
    None,
    Slight,
    Medium,
    Full,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Font {
    pub family: String,
    pub size_px: f64,
    /// Pango/CSS weight; 0 means normal.
    pub weight: i32,
    pub cell_width_scale: f64,
    pub cell_height_scale: f64,
    pub scale_factor: i32,
    pub antialias: Antialias,
    pub hint: Hint,
}

/// All zero until a font is set.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub cell_width: i32,
    pub cell_height: i32,
    pub ascent: i32,
    pub descent: i32,
    pub overflow_top: i32,
    pub overflow_bottom: i32,
    pub underline_position: i32,
    pub underline_thickness: i32,
    pub strikethrough_position: i32,
    pub strikethrough_thickness: i32,
}

/// The version of the VTE sources this was built from.
pub fn vte_version() -> &'static str {
    // SAFETY: a string literal compiled into the library.
    unsafe { CStr::from_ptr(ffi::vtd_vte_version()) }.to_str().unwrap_or("unknown")
}

/// A drawing context. Neither `Send` nor `Sync`.
pub struct Context {
    raw: NonNull<ffi::VtdContext>,
    /// The target, for the offscreen calls which the C interface doesn't have.
    target: *mut cairo_t,
    offscreen: Option<Offscreen>,
    /// Reused between calls to avoid an allocation per run.
    cells: Vec<ffi::VtdCell>,
    _not_send: PhantomData<*mut ()>,
}

impl Context {
    pub fn new() -> Option<Self> {
        // SAFETY: no preconditions.
        let raw = NonNull::new(unsafe { ffi::vtd_context_new() })?;
        let target = std::ptr::null_mut();
        Some(Self { raw, target, offscreen: None, cells: Vec::new(), _not_send: PhantomData })
    }

    /// Load the faces. On `false` the previous font stays.
    pub fn set_font(&mut self, font: &Font) -> bool {
        let Ok(family) = CString::new(font.family.as_str()) else {
            return false;
        };
        let raw = ffi::VtdFont {
            family: family.as_ptr(),
            size_px: font.size_px,
            weight: font.weight,
            cell_width_scale: font.cell_width_scale,
            cell_height_scale: font.cell_height_scale,
            scale_factor: font.scale_factor,
            antialias: font.antialias as c_int,
            hint: font.hint as c_int,
        };
        // SAFETY: the context is live and the family string outlives the call.
        unsafe { ffi::vtd_set_font(self.raw.as_ptr(), &raw) }
    }

    pub fn metrics(&self) -> Metrics {
        let mut metrics = Metrics::default();
        // SAFETY: the context is live; `Metrics` matches `VtdMetrics`.
        unsafe { ffi::vtd_get_metrics(self.raw.as_ptr(), &mut metrics) };
        metrics
    }

    /// Draw to `cr` from now on; null detaches.
    ///
    /// # Safety
    ///
    /// `cr` must be null or a valid Cairo context that stays valid until it is
    /// replaced or detached with null, or this `Context` is dropped.
    pub unsafe fn set_target(&mut self, cr: *mut cairo_t) {
        let replaced = cr != self.target;
        self.target = cr;
        // SAFETY: upheld by the caller.
        unsafe { ffi::vtd_set_target(self.raw.as_ptr(), cr) }
        // It was made for the old target, which may go away with its connection.
        if replaced {
            self.offscreen = None;
        }
    }

    pub fn push_clip(&mut self, x: i32, y: i32, w: i32, h: i32) {
        // SAFETY: the context and its target are live.
        unsafe { ffi::vtd_push_clip(self.raw.as_ptr(), x, y, w, h) }
    }

    pub fn pop_clip(&mut self) {
        // SAFETY: the context and its target are live.
        unsafe { ffi::vtd_pop_clip(self.raw.as_ptr()) }
    }

    /// Draw into a second surface of this size until [`Self::end_offscreen`], to then keep
    /// only parts of it. Returns false, and changes nothing, if there is none to be had.
    ///
    /// Cairo cuts glyphs off at their nominal extents when a clip cuts into them, but not
    /// otherwise. Drawing with more room than is kept makes the pixels independent of how
    /// much is repainted at once. The surface is kept, and its old content with it.
    pub fn begin_offscreen(&mut self, width: i32, height: i32) -> bool {
        if self.target.is_null() {
            return false;
        }
        if self.offscreen.as_ref().is_none_or(|o| o.size != (width, height)) {
            self.offscreen = Offscreen::new(self.target, width, height);
        }
        let Some(offscreen) = &self.offscreen else { return false };
        // SAFETY: the context is live, and owns the surface behind `cr`.
        unsafe { ffi::vtd_set_target(self.raw.as_ptr(), offscreen.cr) };
        true
    }

    /// Draw to the target again, replacing these rectangles of it with what the second
    /// surface has there.
    pub fn end_offscreen(&mut self, rects: &[(i32, i32, i32, i32)]) {
        let cr = self.target;
        let Some(offscreen) = &self.offscreen else { return };
        // SAFETY: the target is live, see `set_target`, and so is the second surface.
        unsafe {
            ffi::vtd_set_target(self.raw.as_ptr(), cr);
            cairo_sys::cairo_save(cr);
            cairo_sys::cairo_new_path(cr);
            for &(x, y, w, h) in rects {
                cairo_sys::cairo_rectangle(cr, x.into(), y.into(), w.into(), h.into());
            }
            let surface = cairo_sys::cairo_get_target(offscreen.cr);
            cairo_sys::cairo_set_source_surface(cr, surface, 0., 0.);
            cairo_sys::cairo_set_operator(cr, cairo_sys::OPERATOR_SOURCE);
            cairo_sys::cairo_fill(cr);
            cairo_sys::cairo_restore(cr);
        }
    }

    /// Replace the rectangle's contents, alpha included.
    pub fn clear(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color, alpha: f64) {
        // SAFETY: the context and its target are live.
        unsafe { ffi::vtd_clear(self.raw.as_ptr(), x, y, w, h, color, alpha) }
    }

    /// Paint over the rectangle.
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color, alpha: f64) {
        // SAFETY: the context and its target are live.
        unsafe { ffi::vtd_fill_rect(self.raw.as_ptr(), x, y, w, h, color, alpha) }
    }

    /// A one-pixel outline inside the rectangle.
    pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        // SAFETY: the context and its target are live.
        unsafe { ffi::vtd_stroke_rect(self.raw.as_ptr(), x, y, w, h, color) }
    }

    /// Collect drawing until [`Self::end_batch`], to send it in fewer requests with the same
    /// result. Nothing else may draw on or read the target in between. Nests.
    pub fn begin_batch(&mut self) {
        // SAFETY: the context is live.
        unsafe { ffi::vtd_begin_batch(self.raw.as_ptr()) }
    }

    /// Draw what was collected.
    pub fn end_batch(&mut self) {
        // SAFETY: the context and its target are live.
        unsafe { ffi::vtd_end_batch(self.raw.as_ptr()) }
    }

    /// Whether VTE's graphics are rasterised once and reused (the default).
    pub fn set_caching(&mut self, caching: bool) {
        // SAFETY: the context and its target are live.
        unsafe { ffi::vtd_set_caching(self.raw.as_ptr(), caching) }
    }

    /// Background, decorations, then text.
    pub fn draw_cells(&mut self, cells: &[Cell<'_>], style: &Style) {
        self.cells.clear();
        self.cells.extend(cells.iter().map(|cell| ffi::VtdCell {
            // `char` has the layout of `u32`.
            chars: cell.chars.as_ptr().cast(),
            n_chars: cell.chars.len().min(u32::MAX as usize) as u32,
            x: cell.x,
            y: cell.y,
            columns: cell.columns,
        }));
        let style = ffi::VtdStyle {
            fg: style.fg,
            bg: style.bg,
            deco: style.deco,
            bg_alpha: style.bg_alpha,
            draw_bg: style.draw_bg,
            bold: style.bold,
            italic: style.italic,
            strikethrough: style.strikethrough,
            overline: style.overline,
            boxed: style.boxed,
            underline: style.underline as u8,
        };
        // SAFETY: the pointers into `cells` borrow for the duration of the call.
        unsafe {
            ffi::vtd_draw_cells(self.raw.as_ptr(), self.cells.as_ptr(), self.cells.len(), &style)
        };
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: the context is live and not used again. The target is not touched.
        unsafe { ffi::vtd_context_free(self.raw.as_ptr()) }
    }
}
