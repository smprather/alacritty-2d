//! Cached and batched drawing gives the pixels of drawing everything as VTE does, on image
//! surfaces and on XCB ones (through a private Xvfb).

use std::collections::BTreeSet;
use std::ffi::CString;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use cairo_sys as cairo;
use vtedraw::{Antialias, Cell, Color, Context, Font, Hint, Style, Underline};
use x11canvas::Canvas;
use x11rb::connection::Connection;
use x11rb::protocol::res::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

const W: i32 = 1000;
const H: i32 = 700;

struct Xvfb {
    child: Child,
    name: CString,
    owner: RustConnection,
    window: u32,
}

impl Xvfb {
    fn start() -> Self {
        // Limited, so that a leak fails the run and not the machine.
        let mut child = Command::new("prlimit")
            .args(["--as=1500000000", "Xvfb"])
            .args(["-displayfd", "1", "-screen", "0", "1280x800x24", "-nolisten", "tcp"])
            .arg("-noreset")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start Xvfb");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let name = format!(":{}", line.trim());
        let (owner, screen) = x11rb::connect(Some(&name)).unwrap();
        let root = owner.setup().roots[screen].root;
        let window = owner.generate_id().unwrap();
        let (aux, class) = (CreateWindowAux::new(), WindowClass::INPUT_OUTPUT);
        owner.create_window(24, window, root, 0, 0, 64, 64, 0, class, 0, &aux).unwrap();
        owner.map_window(window).unwrap();
        owner.get_input_focus().unwrap().reply().unwrap();
        Self { child, name: CString::new(name).unwrap(), owner, window }
    }

    fn canvas(&self) -> Canvas {
        Canvas::new(Some(&self.name), self.window.into()).unwrap()
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Copy, Debug)]
enum Target {
    /// An image, or with a canvas a pixmap of the same kind.
    Opaque,
    Translucent,
}

/// What `paint` leaves on a fresh surface.
fn render(
    ctx: &mut Context,
    canvas: Option<&mut Canvas>,
    target: Target,
    paint: &dyn Fn(&mut Context),
) -> Vec<u32> {
    let (content, alpha) = match target {
        Target::Opaque => (cairo::CONTENT_COLOR, 1.0),
        Target::Translucent => (cairo::CONTENT_COLOR_ALPHA, 0.6),
    };
    // SAFETY: the surface and context are destroyed below, after being detached.
    unsafe {
        let surface = match canvas {
            Some(canvas) => cairo::cairo_surface_create_similar(
                cairo::cairo_get_target(canvas.cairo().cast()),
                content,
                W,
                H,
            ),
            None => {
                let format = match target {
                    Target::Opaque => cairo::FORMAT_RGB24,
                    Target::Translucent => cairo::FORMAT_A_RGB32,
                };
                cairo::cairo_image_surface_create(format, W, H)
            },
        };
        let cr = cairo::cairo_create(surface);
        ctx.set_target(cr);
        ctx.clear(0, 0, W, H, Color { r: 0x1000, g: 0x3000, b: 0x5000 }, alpha);
        paint(ctx);
        ctx.set_target(std::ptr::null_mut());
        assert_eq!(cairo::cairo_status(cr), cairo::STATUS_SUCCESS);
        cairo::cairo_destroy(cr);

        let image = cairo::cairo_surface_map_to_image(surface, std::ptr::null());
        cairo::cairo_surface_flush(image);
        let data = cairo::cairo_image_surface_get_data(image);
        assert!(!data.is_null());
        let stride = cairo::cairo_image_surface_get_stride(image) as usize;
        let mask = if matches!(target, Target::Opaque) { 0xff_ffff } else { u32::MAX };
        let pixels = (0..H as usize)
            .flat_map(|y| (0..W as usize).map(move |x| (x, y)))
            .map(|(x, y)| data.add(y * stride + x * 4).cast::<u32>().read() & mask)
            .collect();
        cairo::cairo_surface_unmap_image(surface, image);
        cairo::cairo_surface_destroy(surface);
        pixels
    }
}

fn font(size_px: f64, scale: (f64, f64)) -> Font {
    Font {
        family: "DejaVu Sans Mono".into(),
        size_px,
        weight: 0,
        cell_width_scale: scale.0,
        cell_height_scale: scale.1,
        scale_factor: 1,
        antialias: Antialias::Gray,
        hint: Hint::Default,
    }
}

fn style(fg: Color) -> Style {
    let black = Color::default();
    Style {
        fg,
        bg: black,
        deco: Color { r: 0xffff, g: 0x4000, b: 0 },
        bg_alpha: 1.0,
        draw_bg: false,
        bold: false,
        italic: false,
        strikethrough: false,
        overline: false,
        boxed: false,
        underline: Underline::None,
    }
}

const WHITE: Color = Color { r: 0xeeee, g: 0xdddd, b: 0xcccc };
const GREEN: Color = Color { r: 0x2000, g: 0xc000, b: 0x4000 };

fn graphics() -> Vec<char> {
    [0x2380..0x23c0, 0x2500..0x25a0, 0x25c0..0x2600, 0x1cc00..0x1cec0, 0x1fb00..0x1fc00]
        .into_iter()
        .flatten()
        .filter_map(char::from_u32)
        .collect()
}

/// Differing pixels of the cached drawing, for both kinds of target, cold and warm.
fn compare(
    ctx: &mut Context,
    mut canvas: Option<&mut Canvas>,
    what: &str,
    paint: &dyn Fn(&mut Context),
    bad: &mut dyn FnMut(i32, i32, String),
) {
    for target in [Target::Opaque, Target::Translucent] {
        ctx.set_caching(false);
        let direct = render(ctx, canvas.as_deref_mut(), target, paint);
        ctx.set_caching(true);
        for (round, batched) in [("cold", false), ("warm", true)] {
            let cached = render(ctx, canvas.as_deref_mut(), target, &|ctx| {
                if batched {
                    ctx.begin_batch();
                }
                paint(ctx);
                if batched {
                    ctx.end_batch();
                }
            });
            for (i, (a, b)) in direct.iter().zip(&cached).enumerate() {
                if a != b {
                    let (x, y) = (i as i32 % W, i as i32 / W);
                    bad(x, y, format!("{what} {target:?} {round}: {a:08x} != {b:08x} at {x},{y}"));
                }
            }
        }
    }
}

/// Every graphic on a grid, `gap` pixels apart, `columns` wide.
fn graphics_match(canvas: Option<&mut Canvas>, sizes: &[(f64, (f64, f64))]) {
    let mut canvas = canvas;
    let chars = graphics();
    let mut wrong = BTreeSet::new();
    let mut pixels = 0;
    let mut first = String::new();
    for &(size, scale) in sizes {
        let mut ctx = Context::new().unwrap();
        assert!(ctx.set_font(&font(size, scale)));
        let m = ctx.metrics();
        for columns in [1, 2] {
            // Apart, to name the culprit; and touching, where neighbours overlap.
            for gap in [3, 0] {
                let pitch = (columns * m.cell_width + gap, m.cell_height + gap);
                let (across, down) = ((W - 20) / pitch.0, (H - 20) / pitch.1);
                for page in chars.chunks((across * down) as usize) {
                    let paint = |ctx: &mut Context| {
                        for (row, line) in page.chunks(across as usize).enumerate() {
                            let cells: Vec<Cell> = line
                                .iter()
                                .enumerate()
                                .map(|(i, c)| Cell {
                                    chars: std::slice::from_ref(c),
                                    x: 9 + i as i32 * pitch.0,
                                    y: 7 + row as i32 * pitch.1,
                                    columns,
                                })
                                .collect();
                            ctx.draw_cells(
                                &cells,
                                &style(if row % 2 == 0 { WHITE } else { GREEN }),
                            );
                        }
                    };
                    let what = format!("size {size} {scale:?} columns {columns} gap {gap}");
                    compare(&mut ctx, canvas.as_deref_mut(), &what, &paint, &mut |x, y, text| {
                        let at = ((y - 7) / pitch.1) * across + (x - 9) / pitch.0;
                        if std::env::var_os("DIFF").is_some() {
                            eprintln!(
                                "DIFF {:04x} {text}",
                                page.get(at as usize).map_or(0, |&c| c as u32)
                            );
                        }
                        wrong.insert(page.get(at as usize).map_or(0, |&c| c as u32));
                        pixels += 1;
                        if first.is_empty() {
                            first = text;
                        }
                    });
                }
            }
        }
    }
    let wrong: Vec<String> = wrong.iter().map(|c| format!("{c:04x}")).collect();
    assert!(pixels == 0, "{pixels} pixels differ, near {wrong:?}\nfirst: {first}");
}

const SIZES: [(f64, (f64, f64)); 6] = [
    (6.0, (1.0, 1.0)),
    (11.0, (1.0, 1.0)),
    (16.0, (1.0, 1.0)),
    (16.0, (1.3, 1.2)),
    (23.0, (1.0, 1.0)),
    (40.0, (1.0, 1.0)),
];

#[test]
fn graphics_on_images() {
    graphics_match(None, &SIZES);
}

#[test]
fn graphics_on_xcb() {
    let server = Xvfb::start();
    graphics_match(Some(&mut server.canvas()), &SIZES);
}

/// Text of every sort, decorations, overlaps and rectangles, in many runs.
fn mixed(ctx: &mut Context) {
    let m = ctx.metrics();
    let words: [&[(&str, i32)]; 8] = [
        &[("H", 1), ("e", 1), ("y", 1), (" ", 1), ("W", 1), ("@", 1)],
        &[("漢", 2), ("字", 2), ("한", 2)],
        &[("e\u{301}", 1), ("a\u{36f}\u{323}", 1), ("o\u{35d}", 1), ("x\u{338}", 1)],
        &[("😀", 2), ("🚀", 2), ("\u{e0b0}", 1), ("\u{f07c}", 1)],
        &[("─", 1), ("╳", 1), ("╱", 1), ("╲", 1), ("░", 1), ("▚", 1), ("╭", 1), ("🮘", 1)],
        &[("f", 1), ("j", 1), ("/", 1), ("_", 1), ("|", 1)],
        &[("क्षि", 1), ("\u{10ffff}", 1), ("\u{378}", 1), ("ﷺ", 1)],
        &[("", 1), ("", 1), ("", 1)],
    ];
    let underlines = [
        Underline::None,
        Underline::Single,
        Underline::Double,
        Underline::Curly,
        Underline::Dotted,
        Underline::Dashed,
    ];
    let colors = [WHITE, GREEN, Color { r: 0xf000, g: 0x2000, b: 0x8000 }];
    for row in 0..24 {
        let y = 4 + row * m.cell_height;
        let mut x = 4;
        for run in 0..14 {
            let n = (row * 5 + run * 3 + run / 3) as usize;
            let word = words[(n + run as usize) % words.len()];
            let chars: Vec<Vec<char>> = word.iter().map(|w| w.0.chars().collect()).collect();
            let cells: Vec<Cell> = chars
                .iter()
                .zip(word)
                .map(|(chars, &(_, columns))| {
                    let cell = Cell { chars, x, y, columns };
                    x += columns * m.cell_width;
                    cell
                })
                .collect();
            if x >= W - 4 {
                break;
            }
            let mut style = style(colors[n % 3]);
            style.bold = n % 7 < 2;
            style.italic = n % 5 < 2;
            style.underline = underlines[n % 11 % 6];
            style.strikethrough = n % 13 == 0;
            style.overline = n % 17 == 0;
            style.boxed = n % 19 == 0;
            style.draw_bg = n % 9 == 0;
            style.bg = colors[(n + 1) % 3];
            style.bg_alpha = 0.5;
            if n % 6 == 0 {
                let width = x - cells[0].x;
                ctx.clear(cells[0].x, y, width, m.cell_height, colors[2], 0.4);
            }
            // Clips which cut into the glyphs, and clips which leave them whole, also nested.
            let width = x - cells[0].x;
            let clips = n % 4;
            if clips > 0 {
                ctx.push_clip(cells[0].x - m.cell_width, y - 2, width + m.cell_width * 2, m.cell_height + 4);
            }
            if clips > 1 {
                ctx.push_clip(cells[0].x + 3, y + clips as i32 * 2, width - 7, m.cell_height - 6);
            }
            ctx.draw_cells(&cells, &style);
            for _ in 0..clips.min(2) {
                ctx.pop_clip();
            }
            if n % 8 == 0 {
                ctx.fill_rect(cells[0].x + 3, y + 5, 25, 7, colors[1], 0.5);
            }
        }
    }
    ctx.push_clip(30, 30, 200, 100);
    ctx.clear(0, 40, W, 20, GREEN, 0.3);
    ctx.fill_rect(20, 45, 300, 50, WHITE, 0.25);
    ctx.pop_clip();
    ctx.stroke_rect(100, 100, 30, 30, WHITE);
}

/// The count of differing pixels, for mixed content at several sizes.
fn mixed_match(mut canvas: Option<&mut Canvas>) {
    let mut pixels = 0;
    let mut first = String::new();
    for (size, scale, antialias) in [
        (11.0, (1.0, 1.0), Antialias::Gray),
        (16.0, (1.0, 1.0), Antialias::Gray),
        (16.0, (1.0, 1.0), Antialias::Subpixel),
        (16.0, (1.0, 1.0), Antialias::Default),
        (19.0, (1.2, 1.1), Antialias::None),
        (27.0, (1.0, 1.0), Antialias::Gray),
    ] {
        let mut ctx = Context::new().unwrap();
        assert!(ctx.set_font(&Font { antialias, ..font(size, scale) }));
        let what = format!("size {size} {antialias:?}");
        compare(&mut ctx, canvas.as_deref_mut(), &what, &mixed, &mut |_, _, text| {
            pixels += 1;
            if first.is_empty() {
                first = text;
            }
        });
    }
    assert!(pixels == 0, "{pixels} pixels differ\nfirst: {first}");
}

#[test]
fn mixed_on_images() {
    mixed_match(None);
}

#[test]
fn mixed_on_xcb() {
    let server = Xvfb::start();
    mixed_match(Some(&mut server.canvas()));
}

/// Server-side resources of every client: (pixmap bytes, resources).
fn server_resources(server: &Xvfb) -> (u64, u32) {
    let conn = &server.owner;
    let (mut bytes, mut count) = (0, 0);
    for client in conn.res_query_clients().unwrap().reply().unwrap().clients {
        let id = client.resource_base;
        let pixmaps = conn.res_query_client_pixmap_bytes(id).unwrap().reply().unwrap();
        bytes += u64::from(pixmaps.bytes) + (u64::from(pixmaps.bytes_overflow) << 32);
        let resources = conn.res_query_client_resources(id).unwrap().reply().unwrap();
        count += resources.types.iter().map(|t| t.count).sum::<u32>();
    }
    (bytes, count)
}

/// Fonts come and go, and frames keep being drawn: the server must not fill up.
#[test]
fn server_resources_stay_bounded() {
    let server = Xvfb::start();
    let mut canvas = server.canvas();
    let mut ctx = Context::new().unwrap();
    let chars = graphics();
    let round = |ctx: &mut Context, canvas: &mut Canvas, i: usize| {
        assert!(ctx.set_font(&font([11.0, 16.0, 23.0][i % 3], (1.0, 1.0))));
        for _ in 0..4 {
            render(ctx, Some(canvas), Target::Opaque, &|ctx| {
                ctx.begin_batch();
                mixed(ctx);
                let cells: Vec<Cell> = chars
                    .iter()
                    .skip(i * 37 % 800)
                    .take(60)
                    .enumerate()
                    .map(|(n, c)| Cell {
                        chars: std::slice::from_ref(c),
                        x: 10 + n as i32 * 15,
                        y: 600,
                        columns: 1,
                    })
                    .collect();
                ctx.draw_cells(&cells, &style(WHITE));
                ctx.end_batch();
            });
        }
        canvas.sync();
    };
    for i in 0..30 {
        round(&mut ctx, &mut canvas, i);
    }
    let early = server_resources(&server);
    for i in 30..150 {
        round(&mut ctx, &mut canvas, i);
    }
    let late = server_resources(&server);
    // Room for Cairo's own caches of fonts, pictures and pixmaps to settle.
    assert!(late.0 <= early.0 + (4 << 20), "pixmap bytes {early:?} -> {late:?}");
    assert!(late.1 <= early.1 + 100, "resources {early:?} -> {late:?}");
    eprintln!("pixmap bytes and resources: {early:?} -> {late:?}");
}
