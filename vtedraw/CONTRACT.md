# Workspace contract

Goal: Alacritty with a CPU renderer built from VTE's Cairo/Pango drawing code,
for X11 on machines without a GPU, viewed through remote desktops. No OpenGL at
run time when the CPU renderer is selected. X11 first; RHEL 8 port later.

## Crates

- `vtedraw/` (crate `vtedraw`): `include/vtedraw.h` is the C interface and is
  fixed. VTE's files are vendored **unmodified** under `vtedraw/vte/` by
  `vtedraw/import-vte <vte-src-dir>`, so an optimised VTE can replace them by
  re-running that script. GTK calls are satisfied by shim headers in
  `vtedraw/shim/`; the library must not link GTK or GDK. `build.rs` compiles it.
- `x11canvas/` (crate `x11canvas`): a server-side back pixmap with a Cairo Xlib
  surface, on its own X connection; copies damaged rectangles to the window.
- `alacritty/src/renderer/`: `[debug] renderer = "cpu"` selects the CPU backend.

## Safe Rust API of `vtedraw`

    pub struct Color { pub r: u16, pub g: u16, pub b: u16 }
    pub struct Cell<'a> { pub chars: &'a [char], pub x: i32, pub y: i32, pub columns: i32 }
    pub enum Underline { None, Single, Double, Curly, Dotted, Dashed }
    pub struct Style { pub fg: Color, pub bg: Color, pub deco: Color, pub bg_alpha: f64,
                       pub draw_bg: bool, pub bold: bool, pub italic: bool,
                       pub strikethrough: bool, pub overline: bool, pub boxed: bool,
                       pub underline: Underline }
    pub enum Antialias { Default, None, Gray, Subpixel }
    pub enum Hint { Default, None, Slight, Medium, Full }
    pub struct Font { pub family: String, pub size_px: f64, pub weight: i32,
                      pub cell_width_scale: f64, pub cell_height_scale: f64,
                      pub scale_factor: i32, pub antialias: Antialias, pub hint: Hint }
    pub struct Metrics { /* the fields of VtdMetrics, as i32 */ }
    impl Context {
        pub fn new() -> Option<Self>;
        pub fn set_font(&mut self, font: &Font) -> bool;
        pub fn metrics(&self) -> Metrics;
        /// # Safety: `cr` must stay valid until replaced or detached with null.
        pub unsafe fn set_target(&mut self, cr: *mut cairo_sys::cairo_t);
        pub fn push_clip(&mut self, x: i32, y: i32, w: i32, h: i32);
        pub fn pop_clip(&mut self);
        pub fn clear(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color, alpha: f64);
        pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color, alpha: f64);
        pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color);
        pub fn draw_cells(&mut self, cells: &[Cell<'_>], style: &Style);
        /// Collect drawing until end_batch, to send it in fewer requests with
        /// the same pixels. Don't draw on or read the target in between.
        pub fn begin_batch(&mut self);
        pub fn end_batch(&mut self);
        /// Draw into a second, kept surface, then copy only rectangles of it to
        /// the target: clips which cut glyphs would change their pixels.
        pub fn begin_offscreen(&mut self, width: i32, height: i32) -> bool;
        pub fn end_offscreen(&mut self, rects: &[(i32, i32, i32, i32)]);
        /// false: draw everything as VTE does, for comparison.
        pub fn set_caching(&mut self, caching: bool);
    }

`cairo_sys` is the `cairo-sys-rs` crate, the same version in both crates.
Context and Canvas are not Send.

## API of `x11canvas`

    pub struct Rect { pub x: i32, pub y: i32, pub width: i32, pub height: i32 }
    impl Canvas {
        /// Opens its own connection to `display` (None: $DISPLAY) and attaches to
        /// `window`, using the window's own visual and depth.
        pub fn new(display: Option<&CStr>, window: u64) -> Result<Self, Error>;
        pub fn size(&self) -> (i32, i32);
        /// New back pixmap; the contents are undefined afterwards.
        pub fn resize(&mut self, width: i32, height: i32) -> Result<(), Error>;
        /// Valid until the next resize; call again after it.
        pub fn cairo(&mut self) -> *mut cairo_sys::cairo_t;
        /// Copy the rectangles from the back pixmap to the window, and flush.
        pub fn present(&mut self, rects: &[Rect]) -> Result<(), Error>;
        /// Move `area`'s contents by `dy` pixels (negative: up) in the back
        /// pixmap, and in the window too when it is safe to. Returns the
        /// rectangles that present() still has to copy because the window
        /// could not be scrolled; the exposed strip is always the caller's.
        pub fn scroll(&mut self, area: Rect, dy: i32) -> Result<Vec<Rect>, Error>;
        /// Rectangles the X server exposed since the last call.
        pub fn take_exposed(&mut self) -> Vec<Rect>;
        /// Ask the server to report when it gets here, without waiting.
        pub fn mark_frame(&mut self) -> Result<(), Error>;
        /// Number of marked frames the server has not finished. Never blocks.
        pub fn frames_pending(&mut self) -> usize;
        /// Block until the server has processed everything sent.
        pub fn sync(&mut self);
    }

## House rules

- No tab characters in files we write. Vendored files stay byte-identical.
- Comments and docs: short, plain, about why.
- Commit on your own branch, with a clear message. Never push.
- Only touch the files your task owns.
- Two CPU cores are shared by everyone: `cargo build -j1`, debug builds, your
  own worktree, and no needless rebuilds. No GPU.
- Tests use a private Xvfb/Xvnc display you start and stop by pid, and tmux
  only on a private `-L` socket.
