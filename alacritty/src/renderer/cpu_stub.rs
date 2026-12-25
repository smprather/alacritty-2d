//! Stand-in for the `vtedraw` and `x11canvas` crates.
//!
//! It has their types and signatures, as given in `vtedraw/CONTRACT.md`, but
//! only logs what it is asked to draw, so the window stays blank. Delete this
//! file once the real crates are dependencies.

#![allow(dead_code)]

pub mod cairo_sys {
    #[allow(non_camel_case_types)]
    pub enum cairo_t {}
}

pub mod vtedraw {
    use log::trace;

    use super::cairo_sys::cairo_t;

    pub struct Color {
        pub r: u16,
        pub g: u16,
        pub b: u16,
    }

    pub struct Cell<'a> {
        pub chars: &'a [char],
        pub x: i32,
        pub y: i32,
        pub columns: i32,
    }

    pub enum Underline {
        None,
        Single,
        Double,
        Curly,
        Dotted,
        Dashed,
    }

    pub struct Style {
        pub fg: Color,
        pub bg: Color,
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

    pub enum Antialias {
        Default,
        None,
        Gray,
        Subpixel,
    }

    pub enum Hint {
        Default,
        None,
        Slight,
        Medium,
        Full,
    }

    pub struct Font {
        pub family: String,
        pub size_px: f64,
        pub weight: i32,
        pub cell_width_scale: f64,
        pub cell_height_scale: f64,
        pub scale_factor: i32,
        pub antialias: Antialias,
        pub hint: Hint,
    }

    #[derive(Default)]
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

    pub struct Context {
        metrics: Metrics,
    }

    impl Context {
        pub fn new() -> Option<Self> {
            Some(Self { metrics: Metrics::default() })
        }

        pub fn set_font(&mut self, font: &Font) -> bool {
            // Roughly the proportions of a monospace font.
            let width = (font.size_px * 0.6).round().max(1.);
            let height = (font.size_px * 1.25).round().max(1.);
            let cell_width = (width * font.cell_width_scale).round() as i32;
            let cell_height = (height * font.cell_height_scale).round() as i32;
            let ascent = (font.size_px * 0.95).round() as i32;

            self.metrics = Metrics {
                cell_width,
                cell_height,
                ascent,
                descent: height as i32 - ascent,
                overflow_top: 1,
                overflow_bottom: 1,
                underline_position: ascent + 1,
                underline_thickness: 1,
                strikethrough_position: ascent * 2 / 3,
                strikethrough_thickness: 1,
            };

            true
        }

        pub fn metrics(&self) -> Metrics {
            Metrics { ..self.metrics }
        }

        /// # Safety
        ///
        /// `cr` must stay valid until replaced or detached with null.
        pub unsafe fn set_target(&mut self, _cr: *mut cairo_t) {}

        pub fn push_clip(&mut self, x: i32, y: i32, w: i32, h: i32) {
            trace!("stub: push clip {w}x{h}+{x}+{y}");
        }

        pub fn pop_clip(&mut self) {}

        pub fn clear(&mut self, x: i32, y: i32, w: i32, h: i32, _color: Color, alpha: f64) {
            trace!("stub: clear {w}x{h}+{x}+{y} alpha {alpha}");
        }

        pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, _color: Color, alpha: f64) {
            trace!("stub: fill {w}x{h}+{x}+{y} alpha {alpha}");
        }

        pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, _color: Color) {
            trace!("stub: stroke {w}x{h}+{x}+{y}");
        }

        pub fn draw_cells(&mut self, cells: &[Cell<'_>], _style: &Style) {
            if let Some(first) = cells.first() {
                let text: String = cells.iter().flat_map(|cell| cell.chars).collect();
                trace!("stub: draw at +{}+{}: {text:?}", first.x, first.y);
            }
        }
    }
}

pub mod x11canvas {
    use std::ffi::CStr;
    use std::fmt::{self, Display, Formatter};
    use std::ptr;

    use log::{debug, trace};

    use super::cairo_sys::cairo_t;

    #[derive(Debug)]
    pub struct Error;

    impl Display for Error {
        fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
            f.write_str("canvas error")
        }
    }

    pub struct Rect {
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
    }

    pub struct Canvas {
        width: i32,
        height: i32,
    }

    impl Canvas {
        pub fn new(_display: Option<&CStr>, window: u64) -> Result<Self, Error> {
            debug!("stub: canvas for window {window:#x}");
            Ok(Self { width: 0, height: 0 })
        }

        pub fn size(&self) -> (i32, i32) {
            (self.width, self.height)
        }

        pub fn resize(&mut self, width: i32, height: i32) -> Result<(), Error> {
            debug!("stub: canvas resize to {width}x{height}");
            self.width = width;
            self.height = height;
            Ok(())
        }

        pub fn cairo(&mut self) -> *mut cairo_t {
            ptr::null_mut()
        }

        pub fn present(&mut self, rects: &[Rect]) -> Result<(), Error> {
            for rect in rects {
                trace!("stub: present {}x{}+{}+{}", rect.width, rect.height, rect.x, rect.y);
            }
            Ok(())
        }

        pub fn scroll(&mut self, area: Rect, _dy: i32) -> Result<Vec<Rect>, Error> {
            Ok(vec![area])
        }

        pub fn take_exposed(&mut self) -> Vec<Rect> {
            Vec::new()
        }

        pub fn sync(&mut self) {}
    }
}
