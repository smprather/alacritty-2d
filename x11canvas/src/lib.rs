//! A back pixmap with a Cairo surface on its own X connection.
//!
//! Pixels stay on the server: Cairo draws text through XRender glyph sets,
//! damage reaches the window by CopyArea, and scrolling is CopyArea too, which
//! VNC servers can turn into CopyRect.
//!
//! This uses XCB rather than Xlib on purpose. Xlib has one error handler per
//! process, which the window's owner (winit) also replaces, and it exits on a
//! lost connection. With XCB, errors on our connection are ordinary events in
//! our own queue: nothing is global and nothing kills the process.
//!
//! Scrolling the window copies it onto itself, and parts hidden by other
//! windows cannot be copied. Two things cover that:
//!
//! * The copy asks for graphics exposures. The server names every destination
//!   rectangle it could not fill, and `take_exposed` reports it. This is what
//!   makes the pixels correct, with no round trip.
//! * VisibilityNotify says when the window is already known to be obscured.
//!   Then `scroll` leaves the window alone and hands the area back, so no hole
//!   shows while waiting for the exposures. It is only a hint: it can be late
//!   and it ignores child windows.

use std::collections::VecDeque;
use std::ffi::CStr;
use std::fmt;
use std::os::fd::{AsRawFd, RawFd};
use std::ptr;

use cairo_sys as cairo;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt, CreateGCAux, EventMask, Rectangle, Visibility,
    Visualtype,
};
use x11rb::protocol::{ErrorKind, Event};
use x11rb::xcb_ffi::XCBConnection;

/// Coordinates in X requests are 16 bit.
const MAX_SIZE: i32 = i16::MAX as i32;
/// Unconfirmed scrolls remembered for moving late exposures.
const MAX_IN_FLIGHT: usize = 256;
/// Stored exposures beyond this are merged into their bounding box.
const MAX_EXPOSED: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.x.saturating_add(self.width).min(other.x.saturating_add(other.width));
        let bottom = self.y.saturating_add(self.height).min(other.y.saturating_add(other.height));
        Self::new(x, y, right.saturating_sub(x).max(0), bottom.saturating_sub(y).max(0))
    }

    /// Bounding box of both.
    fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        } else if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Self::new(x, y, right - x, bottom - y)
    }

    /// Include wherever a scroll of `area` by `dy` took part of this rectangle.
    fn follow(self, area: Self, dy: i32) -> Self {
        let mut moved = self.intersect(area);
        if moved.is_empty() {
            return self;
        }
        moved.y += dy;
        self.union(moved.intersect(area))
    }
}

#[derive(Debug)]
pub enum Error {
    /// The display could not be opened.
    Connect(String),
    /// The connection to the server is broken.
    Connection(String),
    /// The window has been destroyed.
    WindowGone,
    /// Width or height outside what X can address.
    BadSize,
    /// The server or window lacks something needed.
    Unsupported(&'static str),
    Cairo(String),
    /// The server refused a request.
    X(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(e) => write!(f, "cannot open display: {e}"),
            Self::Connection(e) => write!(f, "X connection lost: {e}"),
            Self::WindowGone => f.write_str("window destroyed"),
            Self::BadSize => f.write_str("invalid canvas size"),
            Self::Unsupported(e) => write!(f, "unsupported: {e}"),
            Self::Cairo(e) => write!(f, "cairo: {e}"),
            Self::X(e) => write!(f, "X error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

fn lost(e: impl fmt::Display) -> Error {
    Error::Connection(e.to_string())
}

fn refused(e: impl fmt::Display) -> Error {
    Error::X(e.to_string())
}

/// Memory layout of `xcb_visualtype_t`, which Cairo reads.
#[repr(C)]
struct XcbVisual {
    visual_id: u32,
    class: u8,
    bits_per_rgb_value: u8,
    colormap_entries: u16,
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
    pad: [u8; 4],
}

impl From<Visualtype> for XcbVisual {
    fn from(v: Visualtype) -> Self {
        Self {
            visual_id: v.visual_id,
            class: v.class.into(),
            bits_per_rgb_value: v.bits_per_rgb_value,
            colormap_entries: v.colormap_entries,
            red_mask: v.red_mask,
            green_mask: v.green_mask,
            blue_mask: v.blue_mask,
            pad: [0; 4],
        }
    }
}

/// The back pixmap and the Cairo objects drawing on it.
struct Back {
    pixmap: u32,
    surface: *mut cairo::cairo_surface_t,
    cr: *mut cairo::cairo_t,
}

/// A window scroll the server has not confirmed yet.
struct Scroll {
    sequence: u64,
    area: Rect,
    dy: i32,
}

pub struct Canvas {
    conn: XCBConnection,
    window: u32,
    depth: u8,
    visual: Box<XcbVisual>,
    /// For copies from the pixmap, which never need exposures.
    copy_gc: u32,
    /// For copying the window onto itself.
    scroll_gc: u32,
    back: Back,
    /// Cairo's per-connection state. Must be finished before disconnecting.
    device: *mut cairo::cairo_device_t,
    width: i32,
    height: i32,
    exposed: Vec<Rect>,
    in_flight: VecDeque<Scroll>,
    /// Sequences of the frame markers the server has not reached yet.
    frames: VecDeque<u64>,
    /// Exposures older than this may have been moved by a forgotten scroll.
    forgotten: u64,
    obscured: bool,
    gone: bool,
}

impl Canvas {
    /// Opens its own connection to `display` (None: $DISPLAY) and attaches to
    /// `window`, using the window's own visual and depth.
    pub fn new(display: Option<&CStr>, window: u64) -> Result<Self, Error> {
        let window = u32::try_from(window).map_err(|_| Error::WindowGone)?;
        let (conn, _) =
            XCBConnection::connect(display).map_err(|e| Error::Connect(e.to_string()))?;

        // Selecting input is per client, so the owner's mask is not touched.
        let events =
            EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY | EventMask::VISIBILITY_CHANGE;
        let aux = ChangeWindowAttributesAux::new().event_mask(events);
        conn.change_window_attributes(window, &aux)
            .map_err(lost)?
            .check()
            .map_err(|_| Error::WindowGone)?;

        let attributes = conn
            .get_window_attributes(window)
            .map_err(lost)?
            .reply()
            .map_err(|_| Error::WindowGone)?;
        let geometry =
            conn.get_geometry(window).map_err(lost)?.reply().map_err(|_| Error::WindowGone)?;
        let visual = conn
            .setup()
            .roots
            .iter()
            .flat_map(|screen| &screen.allowed_depths)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.visual_id == attributes.visual)
            .copied()
            .ok_or(Error::Unsupported("window visual"))?;
        let mut visual = Box::new(XcbVisual::from(visual));

        let copy_gc = create_gc(&conn, window, false)?;
        let scroll_gc = create_gc(&conn, window, true)?;

        let width = i32::from(geometry.width);
        let height = i32::from(geometry.height);
        let back = create_back(&conn, window, geometry.depth, &mut visual, copy_gc, width, height)?;
        // SAFETY: the surface is live; the reference is dropped in `drop`.
        let device =
            unsafe { cairo::cairo_device_reference(cairo::cairo_surface_get_device(back.surface)) };

        Ok(Self {
            conn,
            window,
            depth: geometry.depth,
            visual,
            copy_gc,
            scroll_gc,
            back,
            device,
            width,
            height,
            exposed: Vec::new(),
            in_flight: VecDeque::new(),
            frames: VecDeque::new(),
            forgotten: 0,
            obscured: false,
            gone: false,
        })
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// New back pixmap; the contents are undefined afterwards.
    ///
    /// Costs a round trip unless the size is unchanged.
    pub fn resize(&mut self, width: i32, height: i32) -> Result<(), Error> {
        if (width, height) == (self.width, self.height) {
            return Ok(());
        }
        self.check()?;

        let back = create_back(
            &self.conn,
            self.window,
            self.depth,
            &mut self.visual,
            self.copy_gc,
            width,
            height,
        )?;
        let old = std::mem::replace(&mut self.back, back);
        self.destroy_back(old);
        self.width = width;
        self.height = height;

        let bounds = self.bounds();
        for rect in &mut self.exposed {
            *rect = rect.intersect(bounds);
        }
        self.exposed.retain(|rect| !rect.is_empty());

        Ok(())
    }

    /// Valid until the next resize; call again after it.
    pub fn cairo(&mut self) -> *mut cairo::cairo_t {
        self.back.cr
    }

    /// Send what was drawn to the back pixmap so far, for the server to start on it.
    pub fn flush(&self) -> Result<(), Error> {
        // SAFETY: the surface lives as long as `back`.
        unsafe { cairo::cairo_surface_flush(self.back.surface) };
        self.conn.flush().map_err(lost)
    }

    /// Copy the rectangles from the back pixmap to the window, and flush.
    pub fn present(&mut self, rects: &[Rect]) -> Result<(), Error> {
        self.check()?;

        // SAFETY: the surface lives as long as `back`.
        unsafe { cairo::cairo_surface_flush(self.back.surface) };

        let bounds = self.bounds();
        for rect in rects {
            let rect = rect.intersect(bounds);
            if !rect.is_empty() {
                self.copy(self.back.pixmap, self.window, self.copy_gc, rect, rect.y)?;
            }
        }

        self.conn.flush().map_err(lost)
    }

    /// Move `area`'s contents by `dy` pixels (negative: up) in the back
    /// pixmap, and in the window too when it is safe to. Returns the
    /// rectangles that present() still has to copy because the window
    /// could not be scrolled; the exposed strip is always the caller's.
    ///
    /// Parts of the window that turn out to be hidden are only known later and
    /// come from `take_exposed`; see `scroll_pending`.
    ///
    /// The window moves what it currently shows. Present drawing inside `area`
    /// before scrolling it, or move that damage by `dy` as well.
    pub fn scroll(&mut self, area: Rect, dy: i32) -> Result<Vec<Rect>, Error> {
        self.check()?;

        let area = area.intersect(self.bounds());
        if area.is_empty() || dy == 0 || dy.unsigned_abs() >= area.height as u32 {
            return Ok(Vec::new());
        }

        let kept = area.height - dy.abs();
        let source = Rect::new(area.x, area.y + (-dy).max(0), area.width, kept);
        let target_y = area.y + dy.max(0);

        // SAFETY: the surface lives as long as `back`.
        unsafe { cairo::cairo_surface_flush(self.back.surface) };
        self.copy(self.back.pixmap, self.back.pixmap, self.copy_gc, source, target_y)?;
        // SAFETY: as above.
        unsafe { cairo::cairo_surface_mark_dirty(self.back.surface) };

        // Damage already waiting to be repainted moves with the contents.
        for rect in &mut self.exposed {
            *rect = rect.follow(area, dy);
        }

        let rest = if self.obscured {
            vec![Rect::new(area.x, target_y, area.width, kept)]
        } else {
            let sequence = self.copy(self.window, self.window, self.scroll_gc, source, target_y)?;
            if self.in_flight.len() == MAX_IN_FLIGHT {
                if let Some(old) = self.in_flight.pop_front() {
                    self.forgotten = old.sequence;
                }
            }
            self.in_flight.push_back(Scroll { sequence, area, dy });
            Vec::new()
        };

        self.conn.flush().map_err(lost)?;
        Ok(rest)
    }

    /// Rectangles the X server exposed since the last call.
    ///
    /// They are in current coordinates, so present them before the next scroll.
    pub fn take_exposed(&mut self) -> Vec<Rect> {
        self.drain();
        std::mem::take(&mut self.exposed)
    }

    /// Whether a window scroll may still produce exposures.
    ///
    /// These arrive on this connection only, so the window owner's event loop
    /// will not wake for them: while this is true, call `take_exposed` again
    /// shortly.
    pub fn scroll_pending(&self) -> bool {
        !self.in_flight.is_empty() && !self.gone
    }

    /// Ask the server to report when it gets here, without waiting for it.
    ///
    /// Call after presenting a frame; `frames_pending` then tells whether the
    /// server is keeping up. Exposures the server generated before reaching
    /// the marker have arrived once it is no longer pending.
    pub fn mark_frame(&mut self) -> Result<(), Error> {
        self.check()?;

        // Copying a pixel of the pixmap onto itself changes nothing, but the
        // GC asks for exposures, so the server answers with NoExposure.
        let pixel = Rect::new(0, 0, 1, 1);
        let sequence = self.copy(self.back.pixmap, self.back.pixmap, self.scroll_gc, pixel, 0)?;
        self.frames.push_back(sequence);

        self.conn.flush().map_err(lost)
    }

    /// Number of marked frames the server has not finished. Never blocks.
    pub fn frames_pending(&mut self) -> usize {
        self.drain();
        // A dead connection or window will never answer.
        if self.gone || self.conn.flush().is_err() {
            self.frames.clear();
        }
        self.frames.len()
    }

    /// Block until the server has processed everything sent.
    pub fn sync(&mut self) {
        // Any reply will do. A broken connection shows up on the next call.
        if let Ok(cookie) = self.conn.get_input_focus() {
            let _ = cookie.reply();
        }
        self.drain();
    }

    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    fn check(&mut self) -> Result<(), Error> {
        self.drain();
        if self.gone {
            return Err(Error::WindowGone);
        }
        // Fails once the connection is broken.
        self.conn.flush().map_err(lost)
    }

    /// Unchecked CopyArea of `source` to (source.x, y). Returns its sequence.
    fn copy(&self, from: u32, to: u32, gc: u32, source: Rect, y: i32) -> Result<u64, Error> {
        // Callers clip to the canvas, so everything fits in 16 bits.
        let cookie = self
            .conn
            .copy_area(
                from,
                to,
                gc,
                source.x as i16,
                source.y as i16,
                source.x as i16,
                y as i16,
                source.width as u16,
                source.height as u16,
            )
            .map_err(lost)?;
        let sequence = cookie.sequence_number();
        // Errors (window destroyed) then arrive as events.
        std::mem::forget(cookie);
        Ok(sequence)
    }

    /// Handle whatever has arrived, without blocking.
    fn drain(&mut self) {
        while let Ok(Some((event, sequence))) = self.conn.poll_for_event_with_sequence() {
            // Everything before this request has been fully answered.
            while self.in_flight.front().is_some_and(|s| s.sequence < sequence) {
                self.in_flight.pop_front();
            }
            while self.frames.front().is_some_and(|&frame| frame <= sequence) {
                self.frames.pop_front();
            }

            match event {
                Event::Expose(e) if e.window == self.window => {
                    let rect = Rect::new(e.x.into(), e.y.into(), e.width.into(), e.height.into());
                    self.expose(rect, sequence);
                },
                Event::GraphicsExposure(e) if e.drawable == self.window => {
                    let rect = Rect::new(e.x.into(), e.y.into(), e.width.into(), e.height.into());
                    self.expose(rect, sequence);
                    if e.count == 0 {
                        self.confirm(sequence);
                    }
                },
                Event::NoExposure(_) => self.confirm(sequence),
                Event::VisibilityNotify(e) if e.window == self.window => {
                    self.obscured = e.state != Visibility::UNOBSCURED;
                },
                Event::DestroyNotify(e) if e.window == self.window => self.gone = true,
                Event::Error(e) => {
                    let missing = matches!(e.error_kind, ErrorKind::Window | ErrorKind::Drawable);
                    if missing && e.bad_value == self.window {
                        self.gone = true;
                    }
                },
                _ => (),
            }
        }
    }

    fn confirm(&mut self, sequence: u64) {
        while self.in_flight.front().is_some_and(|s| s.sequence <= sequence) {
            self.in_flight.pop_front();
        }
    }

    /// Store an exposure the server generated after request `sequence`.
    fn expose(&mut self, mut rect: Rect, sequence: u64) {
        // Scrolls sent but not yet seen by the server then moved the hole.
        if sequence < self.forgotten {
            rect = self.bounds();
        }
        for scroll in self.in_flight.iter().filter(|s| s.sequence > sequence) {
            rect = rect.follow(scroll.area, scroll.dy);
        }

        let rect = rect.intersect(self.bounds());
        if rect.is_empty() {
            return;
        }
        self.exposed.push(rect);
        if self.exposed.len() > MAX_EXPOSED {
            let all = self.exposed.drain(..).fold(rect, Rect::union);
            self.exposed.push(all);
        }
    }

    fn destroy_back(&self, back: Back) {
        // SAFETY: we own both objects, and finishing the surface makes any
        // reference someone else still holds inert.
        unsafe {
            cairo::cairo_destroy(back.cr);
            cairo::cairo_surface_finish(back.surface);
            cairo::cairo_surface_destroy(back.surface);
        }
        if let Ok(cookie) = self.conn.free_pixmap(back.pixmap) {
            std::mem::forget(cookie);
        }
    }
}

/// The connection's socket, for waiting on exposures. Events can already be
/// queued in the library, so call `take_exposed` before sleeping on it.
impl AsRawFd for Canvas {
    fn as_raw_fd(&self) -> RawFd {
        self.conn.as_raw_fd()
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        let empty = Back { pixmap: x11rb::NONE, surface: ptr::null_mut(), cr: ptr::null_mut() };
        let back = std::mem::replace(&mut self.back, empty);
        self.destroy_back(back);
        // Cairo caches per connection state; it must let go before `conn` is
        // closed, which also frees the GCs.
        // SAFETY: we hold a reference to the device.
        unsafe {
            cairo::cairo_device_finish(self.device);
            cairo::cairo_device_destroy(self.device);
        }
    }
}

fn create_gc(conn: &XCBConnection, window: u32, exposures: bool) -> Result<u32, Error> {
    let gc = conn.generate_id().map_err(refused)?;
    let aux = CreateGCAux::new().graphics_exposures(u32::from(exposures));
    conn.create_gc(gc, window, &aux).map_err(lost)?.check().map_err(|_| Error::WindowGone)?;
    Ok(gc)
}

fn create_back(
    conn: &XCBConnection,
    window: u32,
    depth: u8,
    visual: &mut XcbVisual,
    gc: u32,
    width: i32,
    height: i32,
) -> Result<Back, Error> {
    if !(1..=MAX_SIZE).contains(&width) || !(1..=MAX_SIZE).contains(&height) {
        return Err(Error::BadSize);
    }

    let pixmap = conn.generate_id().map_err(refused)?;
    // Checked: a pixmap can fail to allocate, and resizes are rare.
    conn.create_pixmap(depth, pixmap, window, width as u16, height as u16)
        .map_err(lost)?
        .check()
        .map_err(refused)?;
    // New pixmaps hold old server memory, which must never reach the screen.
    let all = Rectangle { x: 0, y: 0, width: width as u16, height: height as u16 };
    conn.poly_fill_rectangle(pixmap, gc, &[all]).map_err(lost)?;

    // SAFETY: the connection outlives the surface (see `drop`), and `visual`
    // has the layout of `xcb_visualtype_t`.
    unsafe {
        let surface = cairo::cairo_xcb_surface_create(
            conn.get_raw_xcb_connection().cast(),
            pixmap,
            (visual as *mut XcbVisual).cast(),
            width,
            height,
        );
        let cr = cairo::cairo_create(surface);
        let status = cairo::cairo_status(cr);
        if status != cairo::STATUS_SUCCESS {
            cairo::cairo_destroy(cr);
            cairo::cairo_surface_destroy(surface);
            let _ = conn.free_pixmap(pixmap);
            return Err(Error::Cairo(format!("status {status}")));
        }
        Ok(Back { pixmap, surface, cr })
    }
}
