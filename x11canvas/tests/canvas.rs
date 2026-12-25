//! Each test runs its own Xvfb. A second connection plays the window's owner.

use std::ffi::CString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cairo_sys as cairo;
use x11canvas::{Canvas, Error, Rect};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

const W: i32 = 400;
const H: i32 = 300;
const DEPTHS: [u8; 2] = [24, 32];

struct Server {
    child: Child,
    number: u32,
}

impl Server {
    fn start() -> Self {
        let mut child = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "800x600x24", "-nolisten", "tcp"])
            .arg("-noreset")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start Xvfb");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let number = line.trim().parse().expect("display number");
        Self { child, number }
    }

    fn name(&self) -> CString {
        CString::new(format!(":{}", self.number)).unwrap()
    }

    fn signal(pid: u32, signal: &str) {
        Command::new("kill").args([signal, &pid.to_string()]).status().unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Expected window contents, one 0xRRGGBB per pixel.
#[derive(Clone)]
struct Image {
    width: i32,
    pixels: Vec<u32>,
}

impl Image {
    fn pattern(width: i32, height: i32, seed: u32) -> Self {
        let pixels = (0..height).flat_map(|y| (0..width).map(move |x| color(x, y, seed))).collect();
        Self { width, pixels }
    }

    fn height(&self) -> i32 {
        self.pixels.len() as i32 / self.width
    }

    fn copy(&mut self, from: &Image, rect: Rect) {
        for y in rect.y..rect.y + rect.height {
            for x in rect.x..rect.x + rect.width {
                let i = (y * self.width + x) as usize;
                self.pixels[i] = from.pixels[i];
            }
        }
    }

    fn scroll(&mut self, area: Rect, dy: i32) {
        let old = self.pixels.clone();
        for y in area.y..area.y + area.height {
            let from = y - dy;
            if from < area.y || from >= area.y + area.height {
                continue;
            }
            for x in area.x..area.x + area.width {
                self.pixels[(y * self.width + x) as usize] = old[(from * self.width + x) as usize];
            }
        }
    }
}

fn color(x: i32, y: i32, seed: u32) -> u32 {
    let r = (x / 8) as u32 * 5 % 256;
    let g = y as u32 % 256;
    let b = (seed * 40 + y as u32 / 256) % 256;
    r << 16 | g << 8 | b
}

/// Paint `rect` of the back pixmap with what `image` holds there.
fn draw(canvas: &mut Canvas, image: &Image, rect: Rect) {
    let cr = canvas.cairo();
    unsafe {
        cairo::cairo_set_antialias(cr, cairo::ANTIALIAS_NONE);
        for y in rect.y..rect.y + rect.height {
            let mut x = rect.x;
            while x < rect.x + rect.width {
                let c = image.pixels[(y * image.width + x) as usize];
                let mut end = x + 1;
                while end < rect.x + rect.width
                    && image.pixels[(y * image.width + end) as usize] == c
                {
                    end += 1;
                }
                cairo::cairo_set_source_rgb(
                    cr,
                    f64::from(c >> 16 & 255) / 255.,
                    f64::from(c >> 8 & 255) / 255.,
                    f64::from(c & 255) / 255.,
                );
                cairo::cairo_rectangle(cr, x.into(), y.into(), (end - x).into(), 1.);
                cairo::cairo_fill(cr);
                x = end;
            }
        }
    }
}

struct Owner {
    conn: RustConnection,
    root: Window,
}

impl Owner {
    fn new(server: &Server) -> Self {
        let name = server.name().into_string().unwrap();
        let (conn, screen) = x11rb::connect(Some(&name)).unwrap();
        let root = conn.setup().roots[screen].root;
        Self { conn, root }
    }

    /// A mapped window; `parent` 0 means the root.
    fn window(&self, parent: Window, depth: u8, rect: Rect) -> Window {
        let parent = if parent == 0 { self.root } else { parent };
        let screen = &self.conn.setup().roots[0];
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == depth)
            .flat_map(|d| &d.visuals)
            .find(|v| v.class == VisualClass::TRUE_COLOR)
            .expect("visual")
            .visual_id;
        let colormap = self.conn.generate_id().unwrap();
        self.conn.create_colormap(ColormapAlloc::NONE, colormap, self.root, visual).unwrap();
        let window = self.conn.generate_id().unwrap();
        let aux = CreateWindowAux::new().colormap(colormap).border_pixel(0).background_pixel(0);
        self.conn
            .create_window(
                depth,
                window,
                parent,
                rect.x as i16,
                rect.y as i16,
                rect.width as u16,
                rect.height as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &aux,
            )
            .unwrap()
            .check()
            .unwrap();
        self.map(window);
        window
    }

    fn map(&self, window: Window) {
        self.conn.map_window(window).unwrap();
        self.sync();
    }

    fn unmap(&self, window: Window) {
        self.conn.unmap_window(window).unwrap();
        self.sync();
    }

    fn sync(&self) {
        self.conn.get_input_focus().unwrap().reply().unwrap();
    }

    fn read(&self, window: Window, width: i32, height: i32) -> Image {
        let reply = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, window, 0, 0, width as u16, height as u16, !0)
            .unwrap()
            .reply()
            .unwrap();
        let pixels = reply
            .data
            .chunks_exact(4)
            .map(|p| u32::from_le_bytes(p.try_into().unwrap()) & 0xff_ffff)
            .collect();
        Image { width, pixels }
    }

    /// Compare the window to `expected`, ignoring `covered`.
    #[track_caller]
    fn assert_shows(&self, window: Window, expected: &Image, covered: Option<Rect>) {
        let got = self.read(window, expected.width, expected.height());
        let mut wrong = Vec::new();
        for y in 0..expected.height() {
            for x in 0..expected.width {
                let hidden = covered.is_some_and(|c| {
                    x >= c.x && x < c.x + c.width && y >= c.y && y < c.y + c.height
                });
                let i = (y * expected.width + x) as usize;
                if !hidden && got.pixels[i] != expected.pixels[i] {
                    wrong.push((x, y));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} wrong pixels, first {:?}, last {:?}",
            wrong.len(),
            wrong.first(),
            wrong.last()
        );
    }
}

fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect { x, y, width, height }
}

const ALL: Rect = Rect { x: 0, y: 0, width: W, height: H };

/// A window at (50, 50) showing pattern 0, with nothing left to report.
fn shown(server: &Server, owner: &Owner, depth: u8) -> (Window, Canvas, Image) {
    let window = owner.window(0, depth, rect(50, 50, W, H));
    let mut canvas = Canvas::new(Some(&server.name()), window.into()).unwrap();
    assert_eq!(canvas.size(), (W, H));
    let image = Image::pattern(W, H, 0);
    draw(&mut canvas, &image, ALL);
    canvas.present(&[ALL]).unwrap();
    canvas.sync();
    canvas.take_exposed();
    (window, canvas, image)
}

/// Repaint exposures until no scroll is unconfirmed.
fn settle(owner: &Owner, canvas: &mut Canvas) {
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(10), "scroll never confirmed");
        owner.sync();
        canvas.sync();
        let exposed = canvas.take_exposed();
        if exposed.is_empty() && !canvas.scroll_pending() {
            break;
        }
        canvas.present(&exposed).unwrap();
    }
}

#[test]
fn present_copies_only_damage() {
    let server = Server::start();
    let owner = Owner::new(&server);
    for depth in DEPTHS {
        let (window, mut canvas, mut expected) = shown(&server, &owner, depth);
        owner.assert_shows(window, &expected, None);

        let new = Image::pattern(W, H, 1);
        draw(&mut canvas, &new, ALL);
        canvas.sync();
        // Drawing alone leaves the window alone.
        owner.assert_shows(window, &expected, None);

        // The last two are partly and wholly outside.
        let damage = [rect(10, 20, 30, 40), rect(100, 0, 1, 1), rect(-5, 290, 20, 40)];
        canvas.present(&damage).unwrap();
        canvas.present(&[rect(500, 500, 5, 5)]).unwrap();
        canvas.sync();
        for r in [damage[0], damage[1], rect(0, 290, 15, 10)] {
            expected.copy(&new, r);
        }
        owner.assert_shows(window, &expected, None);
        owner.conn.destroy_window(window).unwrap();
    }
}

#[test]
fn scroll_moves_exact_pixels() {
    let server = Server::start();
    let owner = Owner::new(&server);
    for depth in DEPTHS {
        for area in [ALL, rect(16, 40, 200, 100)] {
            for dy in [-13, 13] {
                let (window, mut canvas, mut expected) = shown(&server, &owner, depth);
                assert_eq!(canvas.scroll(area, dy).unwrap(), []);
                canvas.sync();
                assert_eq!(canvas.take_exposed(), []);
                assert!(!canvas.scroll_pending());
                expected.scroll(area, dy);
                owner.assert_shows(window, &expected, None);

                // The pixmap moved the same way.
                canvas.present(&[ALL]).unwrap();
                canvas.sync();
                owner.assert_shows(window, &expected, None);

                // Nothing to keep, nothing to do.
                assert_eq!(canvas.scroll(area, 1000).unwrap(), []);
                assert_eq!(canvas.scroll(area, 0).unwrap(), []);
                canvas.sync();
                owner.assert_shows(window, &expected, None);
                owner.conn.destroy_window(window).unwrap();
            }
        }
    }
}

/// Cover part of the window, scroll, repaint what is reported.
fn scroll_covered(child: bool, seen_by_canvas: bool) {
    let server = Server::start();
    let owner = Owner::new(&server);
    for depth in DEPTHS {
        for dy in [-30, 30] {
            let hole = rect(100, 100, 80, 60);
            let window = owner.window(0, depth, rect(50, 50, W, H));
            let cover = |owner: &Owner| {
                if child {
                    owner.window(window, depth, hole)
                } else {
                    owner.window(0, depth, rect(50 + hole.x, 50 + hole.y, hole.width, hole.height))
                }
            };
            // Covering before attaching means no VisibilityNotify for us.
            let early = (!seen_by_canvas).then(|| cover(&owner));
            let mut canvas = Canvas::new(Some(&server.name()), window.into()).unwrap();
            let mut expected = Image::pattern(W, H, 0);
            draw(&mut canvas, &expected, ALL);
            let top = early.unwrap_or_else(|| cover(&owner));
            canvas.present(&[ALL]).unwrap();
            settle(&owner, &mut canvas);

            let rest = canvas.scroll(ALL, dy).unwrap();
            expected.scroll(ALL, dy);
            // The server redirects a 32 bit window on a 24 bit screen to its
            // own storage, so other top-level windows cannot obscure it.
            let hidden = child || depth == 24;
            if hidden && seen_by_canvas && !child {
                assert_eq!(rest, [rect(0, dy.max(0), W, H - dy.abs())]);
            } else {
                assert_eq!(rest, []);
                assert!(canvas.scroll_pending());
                canvas.sync();
                let exposed = canvas.take_exposed();
                assert_eq!(exposed.is_empty(), !hidden, "exposures: {exposed:?}");
                canvas.present(&exposed).unwrap();
            }
            canvas.present(&rest).unwrap();
            settle(&owner, &mut canvas);
            owner.assert_shows(window, &expected, hidden.then_some(hole));

            owner.conn.destroy_window(top).unwrap();
            owner.conn.destroy_window(window).unwrap();
        }
    }
}

#[test]
fn scroll_under_child_window() {
    scroll_covered(true, false);
}

#[test]
fn scroll_under_other_window() {
    scroll_covered(false, false);
}

#[test]
fn scroll_known_to_be_obscured() {
    scroll_covered(false, true);
}

/// The window is exposed after a scroll is sent but before the server runs it,
/// so the scroll moves the hole.
#[test]
fn late_exposure_follows_scroll() {
    let server = Server::start();
    let owner = Owner::new(&server);
    for depth in DEPTHS {
        let (window, mut canvas, mut expected) = shown(&server, &owner, depth);
        let child = owner.window(window, depth, rect(100, 100, 80, 60));
        settle(&owner, &mut canvas);

        owner.conn.grab_server().unwrap();
        owner.sync();
        canvas.scroll(ALL, -40).unwrap();
        canvas.scroll(ALL, -25).unwrap();
        owner.unmap(child);
        owner.conn.ungrab_server().unwrap();
        owner.sync();

        expected.scroll(ALL, -40);
        expected.scroll(ALL, -25);
        settle(&owner, &mut canvas);
        owner.assert_shows(window, &expected, None);
        owner.conn.destroy_window(window).unwrap();
    }
}

/// Many scrolls without waiting, while a child window comes, goes and moves.
#[test]
fn scroll_stress() {
    let server = Server::start();
    let owner = Owner::new(&server);
    for depth in DEPTHS {
        let (window, mut canvas, mut expected) = shown(&server, &owner, depth);
        let child = owner.window(window, depth, rect(100, 100, 80, 60));
        let mut hole = Some(rect(100, 100, 80, 60));
        let mut random = 12345u32;
        let mut next = |n: u32| {
            random = random.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (random >> 16) % n
        };
        for i in 0..600 {
            match next(12) {
                0 => {
                    owner.unmap(child);
                    hole = None;
                },
                1 => {
                    let (x, y) = (next(300) as i32, next(220) as i32);
                    let aux = ConfigureWindowAux::new().x(x).y(y);
                    owner.conn.configure_window(child, &aux).unwrap();
                    owner.map(child);
                    hole = Some(rect(x, y, 80, 60));
                },
                _ => (),
            }
            let top = next(100) as i32;
            let area = rect(0, top, W, 100 + next((H - 100 - top) as u32 + 1) as i32);
            let dy = (next(40) as i32 + 1) * if next(2) == 0 { 1 } else { -1 };
            let rest = canvas.scroll(area, dy).unwrap();
            expected.scroll(area, dy);

            // As a terminal would: repaint the strip that scrolled in.
            let y = if dy < 0 { area.y + area.height + dy } else { area.y };
            let strip = rect(area.x, y, area.width, dy.abs());
            let fresh = Image::pattern(W, H, 1 + i % 5);
            expected.copy(&fresh, strip);
            draw(&mut canvas, &fresh, strip);
            let mut damage = rest;
            damage.push(strip);
            if next(4) == 0 {
                damage.extend(canvas.take_exposed());
            }
            canvas.present(&damage).unwrap();

            if i % 100 == 99 {
                settle(&owner, &mut canvas);
                owner.assert_shows(window, &expected, hole);
            }
        }
        owner.conn.destroy_window(window).unwrap();
    }
}

#[test]
fn exposed_after_remap() {
    let server = Server::start();
    let owner = Owner::new(&server);
    for depth in DEPTHS {
        let (window, mut canvas, expected) = shown(&server, &owner, depth);
        owner.unmap(window);
        owner.map(window);
        canvas.sync();
        let exposed = canvas.take_exposed();
        assert_eq!(exposed, [ALL]);
        canvas.present(&exposed).unwrap();
        canvas.sync();
        owner.assert_shows(window, &expected, None);
        assert_eq!(canvas.take_exposed(), []);
        owner.conn.destroy_window(window).unwrap();
    }
}

#[test]
fn resize() {
    let server = Server::start();
    let owner = Owner::new(&server);
    for depth in DEPTHS {
        let (window, mut canvas, _) = shown(&server, &owner, depth);
        let cr = canvas.cairo();
        canvas.resize(W, H).unwrap();
        assert_eq!(canvas.cairo(), cr);
        assert!(matches!(canvas.resize(0, 10), Err(Error::BadSize)));
        assert!(matches!(canvas.resize(10, 40000), Err(Error::BadSize)));
        assert_eq!(canvas.size(), (W, H));

        for (w, h) in [(600, 450), (123, 77)] {
            let aux = ConfigureWindowAux::new().width(w as u32).height(h as u32);
            owner.conn.configure_window(window, &aux).unwrap();
            owner.sync();
            canvas.resize(w, h).unwrap();
            assert_eq!(canvas.size(), (w, h));
            let image = Image::pattern(w, h, 2);
            draw(&mut canvas, &image, rect(0, 0, w, h));
            canvas.present(&[rect(0, 0, w, h)]).unwrap();
            canvas.sync();
            canvas.take_exposed();
            owner.assert_shows(window, &image, None);
        }

        // A canvas larger than the window, as during a resize race.
        canvas.resize(900, 900).unwrap();
        canvas.present(&[rect(0, 0, 900, 900)]).unwrap();
        canvas.scroll(rect(0, 0, 900, 900), -10).unwrap();
        settle(&owner, &mut canvas);
        owner.conn.destroy_window(window).unwrap();
    }
}

#[test]
fn window_destroyed_underneath() {
    let server = Server::start();
    let owner = Owner::new(&server);
    assert!(matches!(Canvas::new(Some(&server.name()), 0x1234), Err(Error::WindowGone)));
    for depth in DEPTHS {
        // Noticed while working.
        let (window, mut canvas, _) = shown(&server, &owner, depth);
        owner.conn.destroy_window(window).unwrap();
        owner.sync();
        // May still succeed: the news can be in flight.
        let _ = canvas.scroll(ALL, -5);
        let _ = canvas.present(&[ALL]);
        canvas.sync();
        assert!(matches!(canvas.present(&[ALL]), Err(Error::WindowGone)));
        assert!(matches!(canvas.scroll(ALL, -5), Err(Error::WindowGone)));
        assert!(matches!(canvas.resize(10, 10), Err(Error::WindowGone)));
        assert!(!canvas.scroll_pending());
        canvas.take_exposed();
        canvas.sync();
        drop(canvas);

        // Never noticed before dropping.
        let (window, canvas, _) = shown(&server, &owner, depth);
        owner.conn.destroy_window(window).unwrap();
        owner.sync();
        drop(canvas);
    }
}

#[test]
fn server_death_is_an_error() {
    let server = Server::start();
    let owner = Owner::new(&server);
    let (_, mut canvas, _) = shown(&server, &owner, 24);
    drop(server);
    let _ = canvas.present(&[ALL]);
    canvas.sync();
    assert!(canvas.present(&[ALL]).is_err());
}

/// With the server stopped, anything waiting for a reply would hang.
#[test]
fn present_and_scroll_do_not_wait() {
    let server = Server::start();
    let owner = Owner::new(&server);
    let (_, mut canvas, _) = shown(&server, &owner, 24);
    let pid = server.child.id();
    let done = Arc::new(AtomicBool::new(false));
    Server::signal(pid, "-STOP");
    let watchdog = thread::spawn({
        let done = done.clone();
        move || {
            let start = Instant::now();
            while !done.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(5) {
                thread::sleep(Duration::from_millis(10));
            }
            Server::signal(pid, "-CONT");
        }
    });

    let start = Instant::now();
    canvas.present(&[rect(1, 1, 8, 16)]).unwrap();
    canvas.scroll(ALL, -16).unwrap();
    canvas.take_exposed();
    canvas.resize(W, H).unwrap();
    let took = start.elapsed();
    done.store(true, Ordering::SeqCst);
    watchdog.join().unwrap();
    assert!(took < Duration::from_secs(4), "blocked for {took:?}");
}

#[test]
fn frame_marks_report_a_busy_server() {
    let server = Server::start();
    let owner = Owner::new(&server);
    let (_, mut canvas, _) = shown(&server, &owner, 24);
    assert_eq!(canvas.frames_pending(), 0);

    let pid = server.child.id();
    Server::signal(pid, "-STOP");
    canvas.present(&[ALL]).unwrap();
    canvas.mark_frame().unwrap();
    canvas.mark_frame().unwrap();
    let pending = canvas.frames_pending();
    Server::signal(pid, "-CONT");
    assert_eq!(pending, 2);

    let start = Instant::now();
    while canvas.frames_pending() > 0 {
        assert!(start.elapsed() < Duration::from_secs(5), "marks never confirmed");
        thread::sleep(Duration::from_millis(1));
    }
}

/// A TCP relay to the server that records each request's opcodes and length.
type Requests = Arc<Mutex<Vec<(u8, u8, usize)>>>;

fn relay(number: u32) -> (u16, Requests) {
    let (listener, port) = (7000..7400)
        .find_map(|port| Some((TcpListener::bind(("127.0.0.1", port)).ok()?, port)))
        .expect("free port");
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        let mut server = UnixStream::connect(format!("/tmp/.X11-unix/X{number}")).unwrap();
        let (mut from, mut to) = (server.try_clone().unwrap(), client.try_clone().unwrap());
        thread::spawn(move || std::io::copy(&mut from, &mut to));

        let mut read = |len: usize| {
            let mut data = vec![0; len];
            client.read_exact(&mut data).ok()?;
            server.write_all(&data).ok()?;
            Some(data)
        };
        let pad = |n: usize| n.div_ceil(4) * 4;
        let setup = read(12)?;
        let name = u16::from_le_bytes([setup[6], setup[7]]);
        let data = u16::from_le_bytes([setup[8], setup[9]]);
        read(pad(name.into()) + pad(data.into()))?;
        loop {
            let head = read(4)?;
            let mut len = usize::from(u16::from_le_bytes([head[2], head[3]])) * 4;
            let mut done = 4;
            if len == 0 {
                len = u32::from_le_bytes(read(4)?.try_into().unwrap()) as usize * 4;
                done = 8;
            }
            read(len - done)?;
            seen.lock().unwrap().push((head[0], head[1], len));
        }
        #[allow(unreachable_code)]
        Some(())
    });
    (port - 6000, log)
}

#[test]
fn text_stays_on_the_server() {
    let server = Server::start();
    let owner = Owner::new(&server);
    let opcode = |name: &'static str| {
        owner.conn.extension_information(name).unwrap().map(|e| e.major_opcode)
    };
    let render = opcode("RENDER").expect("RENDER");
    let shm = opcode("MIT-SHM");
    for depth in DEPTHS {
        let window = owner.window(0, depth, rect(50, 50, W, H));
        let (number, log) = relay(server.number);
        let display = CString::new(format!("127.0.0.1:{number}")).unwrap();
        let mut canvas = Canvas::new(Some(&display), window.into()).unwrap();
        let cr = canvas.cairo();
        unsafe {
            cairo::cairo_set_source_rgb(cr, 1., 1., 1.);
            cairo::cairo_set_font_size(cr, 14.);
            for line in 0..15 {
                cairo::cairo_move_to(cr, 3., 18. + 18. * f64::from(line));
                cairo::cairo_show_text(cr, c"The quick brown fox jumps over 0123456789".as_ptr());
            }
        }
        canvas.present(&[ALL]).unwrap();
        canvas.sync();
        let image = owner.read(window, W, H);
        assert!(image.pixels.iter().filter(|&&p| p != 0).count() > 500, "no text shown");

        let log = log.lock().unwrap();
        // CompositeGlyphs8, 16 and 32.
        assert!(log.iter().any(|r| r.0 == render && (23..=25).contains(&r.1)), "no glyphs");
        // PutImage, and MIT-SHM's PutImage and GetImage.
        let images: Vec<_> = log
            .iter()
            .filter(|r| r.0 == 72 || (Some(r.0) == shm && matches!(r.1, 3 | 4)))
            .collect();
        assert!(images.is_empty(), "image uploads: {images:?}");
        let total: usize = log.iter().map(|r| r.2).sum();
        println!("depth {depth}: {} requests, {total} bytes", log.len());
        owner.conn.destroy_window(window).unwrap();
    }
}
