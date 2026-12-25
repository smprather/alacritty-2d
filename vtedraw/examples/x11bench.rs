//! X11 requests, bytes and server CPU time of full 192x56 frames, on a private Xvfb.
//!
//! `cargo build --release -p vtedraw --examples`, then run `x11bench [kind...]`. A forwarding
//! proxy on TCP counts the requests, so there is no MIT-SHM, as with a remote X server.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use vtedraw::{Antialias, Cell, Color, Context, Font, Hint, Style, Underline};
use x11canvas::{Canvas, Rect};
use x11rb::connection::Connection;
use x11rb::protocol::res::ConnectionExt as _;
use x11rb::protocol::xproto::*;

const COLS: usize = 192;
const ROWS: usize = 56;
const WARM: u32 = 200;

struct Server {
    child: Child,
    number: u32,
}

impl Server {
    fn start() -> Self {
        // Limited, so that a leak fails the run and not the machine.
        let mut child = Command::new("prlimit")
            .args(["--as=1500000000", "Xvfb"])
            .args(["-displayfd", "1", "-screen", "0", "1920x1200x24", "-nolisten", "tcp"])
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

    /// Seconds of CPU the server has used.
    fn cpu(&self) -> f64 {
        let stat = std::fs::read_to_string(format!("/proc/{}/schedstat", self.child.id()));
        // Nanoseconds on the CPU; Xvfb does its drawing on one thread.
        let ns: f64 = stat.unwrap().split(' ').next().unwrap().parse().unwrap();
        ns * 1e-9
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default, Clone)]
struct Count {
    requests: u64,
    bytes: u64,
    opcodes: BTreeMap<(u8, u8), u64>,
}

/// Forward one client to the server, counting what it sends.
fn proxy(server: u32, count: Arc<Mutex<Count>>) -> (u32, thread::JoinHandle<()>) {
    let (listener, display) = (100..600)
        .find_map(|n| TcpListener::bind(("127.0.0.1", 6000 + n)).ok().map(|l| (l, u32::from(n))))
        .expect("free display port");
    let handle = thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        client.set_nodelay(true).unwrap();
        let mut server = UnixStream::connect(format!("/tmp/.X11-unix/X{server}")).unwrap();
        let (mut from, mut to) = (server.try_clone().unwrap(), client.try_clone().unwrap());
        thread::spawn(move || {
            let _ = std::io::copy(&mut from, &mut to);
        });
        forward(&mut client, &mut server, &count);
    });
    (display, handle)
}

fn forward(client: &mut TcpStream, server: &mut UnixStream, count: &Mutex<Count>) {
    let mut chunk = vec![0; 1 << 16];
    let mut pending = Vec::new();
    let mut setup = true;
    loop {
        let n = match client.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        pending.extend_from_slice(&chunk[..n]);
        let mut at = 0;
        {
            let mut count = count.lock().unwrap();
            loop {
                let rest = &pending[at..];
                if setup {
                    if rest.len() < 12 {
                        break;
                    }
                    let half = |i: usize| usize::from(u16::from_le_bytes([rest[i], rest[i + 1]]));
                    let len = 12 + half(6).next_multiple_of(4) + half(8).next_multiple_of(4);
                    if rest.len() < len {
                        break;
                    }
                    at += len;
                    setup = false;
                    continue;
                }
                if rest.len() < 8 {
                    break;
                }
                let mut len = usize::from(u16::from_le_bytes([rest[2], rest[3]])) * 4;
                if len == 0 {
                    len = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize * 4;
                }
                if rest.len() < len {
                    break;
                }
                count.requests += 1;
                count.bytes += len as u64;
                let minor = if rest[0] >= 128 { rest[1] } else { 0 };
                *count.opcodes.entry((rest[0], minor)).or_default() += 1;
                at += len;
            }
        }
        // Forward only whole requests, so the counts are complete when a reply arrives.
        if server.write_all(&chunk[..n]).is_err() {
            return;
        }
        pending.drain(..at);
    }
}

fn name(major: u8, minor: u8, render: u8) -> String {
    if major == render {
        let names = [
            "Version",
            "QueryFormats",
            "QueryIndex",
            "",
            "CreatePicture",
            "ChangePicture",
            "SetClipRects",
            "FreePicture",
            "Composite",
            "",
            "Trapezoids",
            "Triangles",
            "TriStrip",
            "TriFan",
            "",
            "",
            "",
            "CreateGlyphSet",
            "RefGlyphSet",
            "FreeGlyphSet",
            "AddGlyphs",
            "",
            "FreeGlyphs",
            "Glyphs8",
            "Glyphs16",
            "Glyphs32",
            "FillRects",
            "CreateCursor",
            "SetTransform",
            "QueryFilters",
            "SetFilter",
            "AnimCursor",
            "AddTraps",
            "SolidFill",
        ];
        return format!("R.{}", names.get(usize::from(minor)).copied().unwrap_or("?"));
    }
    match major {
        53 => "CreatePixmap".into(),
        54 => "FreePixmap".into(),
        55 => "CreateGC".into(),
        56 => "ChangeGC".into(),
        59 => "SetClipRects".into(),
        60 => "FreeGC".into(),
        62 => "CopyArea".into(),
        70 => "PolyFillRect".into(),
        72 => "PutImage".into(),
        other => format!("op{other}.{minor}"),
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % u64::from(n)) as u32
    }

    fn pick(&mut self, from: &str) -> char {
        let n = from.chars().count() as u32;
        from.chars().nth(self.below(n) as usize).unwrap()
    }

    fn range(&mut self, first: u32, last: u32) -> char {
        char::from_u32(first + self.below(last - first + 1)).unwrap()
    }
}

#[derive(Clone)]
struct ScreenCell {
    chars: Vec<char>,
    columns: usize,
    fg: Color,
    bg: Option<Color>,
    bold: bool,
    italic: bool,
    underline: Underline,
}

fn rgb(r: u32, g: u32, b: u32) -> Color {
    Color { r: r as u16 * 257, g: g as u16 * 257, b: b as u16 * 257 }
}

const FG: Color = Color { r: 0xd0d0, g: 0xd0d0, b: 0xd0d0 };
const BG: Color = Color { r: 0x1818, g: 0x1818, b: 0x1818 };

fn cell(chars: Vec<char>, columns: usize) -> ScreenCell {
    let (bold, italic, underline) = (false, false, Underline::None);
    ScreenCell { chars, columns, fg: FG, bg: None, bold, italic, underline }
}

const KINDS: [&str; 11] = [
    "ascii",
    "sgr-color",
    "box-drawing",
    "graphics",
    "cjk",
    "combining",
    "underlines",
    "unicode",
    "full-bg",
    "nvim-like",
    "tmux",
];

/// Six panes of highlighted source, their borders, and a status line.
fn tmux_screen() -> Vec<Vec<ScreenCell>> {
    let mut rng = Rng(7);
    let palette = [(208, 208, 208), (255, 135, 0), (95, 175, 255), (135, 215, 95), (128, 128, 128)];
    let styled = |c: char, fg: Color| ScreenCell { fg, ..cell(vec![c], 1) };
    let mut screen = vec![vec![styled(' ', FG); COLS]; ROWS];
    // Columns and rows of the borders.
    let (splits, middle, lower) = ([64, 128], 27, 41);
    for (row, line) in screen.iter_mut().enumerate().take(ROWS - 1) {
        let mut col = 0;
        while col < COLS {
            // A word or a blank, then the next colour.
            let c = palette[rng.below(5) as usize];
            let indent = col % 64 == 0;
            let n = 1 + rng.below(if indent { 4 } else { 8 }) as usize;
            let blank = indent || rng.below(4) == 0 || rng.below(64) < (col % 64) as u32 / 2;
            for cell in line.iter_mut().skip(col).take(n) {
                let ch = if blank { ' ' } else { rng.range(97, 122) };
                *cell = styled(ch, rgb(c.0, c.1, c.2));
            }
            col += n;
        }
        for (i, &x) in splits.iter().enumerate() {
            let fg = if i == 0 { rgb(95, 215, 95) } else { rgb(88, 88, 88) };
            line[x] = styled('│', fg);
        }
        for (y, from, to) in [(middle, 0, 64), (lower, 129, COLS)] {
            if row == y {
                for (col, cell) in line.iter_mut().enumerate().take(to).skip(from) {
                    let fg = if col < 32 { rgb(95, 215, 95) } else { rgb(88, 88, 88) };
                    *cell = styled('─', fg);
                }
            }
        }
        if row == middle {
            line[64] = styled('┤', rgb(95, 215, 95));
        }
        if row == lower {
            line[128] = styled('├', rgb(88, 88, 88));
        }
    }
    for (col, cell) in screen[ROWS - 1].iter_mut().enumerate() {
        let text = "[0] 1:vim* 2:build- 3:logs";
        let ch = text.chars().nth(col).unwrap_or(' ');
        *cell = ScreenCell { bg: Some(rgb(0, 135, 0)), ..styled(ch, rgb(0, 0, 0)) };
    }
    // Blank cells draw no text.
    for cell in screen.iter_mut().flatten() {
        if cell.chars == [' '] {
            cell.chars.clear();
        }
    }
    screen
}

/// ROWS lines of cells filling COLS columns.
fn screen(kind: &str) -> Vec<Vec<ScreenCell>> {
    if kind == "tmux" {
        return tmux_screen();
    }
    let mut rng = Rng(1);
    let ascii = |rng: &mut Rng| rng.range(33, 126);
    let mut lines = Vec::new();
    let widths: Vec<usize> = (0..8).map(|_| 3 + rng.below(12) as usize).collect();
    let joints = ["┌┬┐├┼┤└┴┘─│", "┏┳┓┣╋┫┗┻┛━┃", "╔╦╗╠╬╣╚╩╝═║"];
    for row in 0..ROWS {
        let mut line: Vec<ScreenCell> = Vec::new();
        let mut used = 0;
        while used < COLS {
            let left = COLS - used;
            match kind {
                "ascii" => line.push(cell(vec![ascii(&mut rng)], 1)),
                "sgr-color" | "nvim-like" | "full-bg" => {
                    let n = 1 + rng.below(8) as usize;
                    let mut style = cell(vec![], 1);
                    if kind == "nvim-like" {
                        // A syntax-highlighting palette, not random colours.
                        let c = [(208, 208, 208), (255, 135, 0), (95, 175, 255), (135, 215, 95)]
                            [rng.below(4) as usize];
                        style.fg = rgb(c.0, c.1, c.2);
                    } else {
                        style.fg = rgb(rng.below(256), rng.below(256), rng.below(256));
                        style.bold = rng.below(5) == 0;
                        style.italic = rng.below(100) < 15;
                        if rng.below(100) < 15 {
                            style.underline = Underline::Single;
                        }
                        if kind == "full-bg" || rng.below(4) == 0 {
                            style.bg = Some(rgb(rng.below(6) * 51, rng.below(6) * 51, 0));
                        }
                    }
                    for _ in 0..n.min(left) {
                        line.push(ScreenCell { chars: vec![ascii(&mut rng)], ..style.clone() });
                    }
                },
                "box-drawing" => {
                    let set: Vec<char> = joints[row / 8 % 3].chars().collect();
                    let rule = match row % 4 {
                        0 => Some(if row % 8 == 0 { 0 } else { 3 }),
                        _ => None,
                    };
                    let width = widths[line.len() % 8];
                    let mut x = 0;
                    'table: for (i, &w) in widths.iter().cycle().enumerate() {
                        let joint = match rule {
                            Some(base) => set[base + usize::from(i > 0)],
                            None => set[10],
                        };
                        line.push(cell(vec![joint], 1));
                        x += 1;
                        for _ in 0..w.max(width.min(3)) {
                            if x == COLS {
                                break 'table;
                            }
                            let c = match rule {
                                Some(_) => set[9],
                                None => rng.pick("▀▄█▌▐░▒▓▖▗▘▙▚▛▜▝▞▟ "),
                            };
                            line.push(cell(vec![c], 1));
                            x += 1;
                        }
                        if x == COLS {
                            break;
                        }
                    }
                },
                "graphics" => {
                    let c = match rng.below(8) {
                        0 => rng.range(0x2500, 0x257f),
                        1 => rng.range(0x2580, 0x259f),
                        2 => rng.range(0xe0b0, 0xe0b3),
                        3 => rng.range(0x2800, 0x28ff),
                        4 => rng.range(0x1fb00, 0x1fbae),
                        5 => rng.range(0x1cd00, 0x1cde5),
                        6 => rng.range(0x23ba, 0x23bd),
                        _ => rng.range(0x1fbd0, 0x1fbdf),
                    };
                    line.push(cell(vec![c], 1));
                },
                "cjk" if left >= 2 => line.push(cell(vec![rng.range(0x4e00, 0x9fff)], 2)),
                "combining" => {
                    let mut chars = vec![rng.pick("aeiouxyz"), rng.range(0x300, 0x36f)];
                    if rng.below(2) == 0 {
                        chars.push(rng.range(0x300, 0x36f));
                    }
                    line.push(cell(chars, 1));
                },
                "underlines" => {
                    let all = [
                        Underline::Single,
                        Underline::Double,
                        Underline::Curly,
                        Underline::Dotted,
                        Underline::Dashed,
                    ];
                    let underline = std::env::var("UL")
                        .map_or(all[rng.below(5) as usize], |v| all[v.parse::<usize>().unwrap()]);
                    for _ in 0..(1 + rng.below(8) as usize).min(left) {
                        line.push(ScreenCell { underline, ..cell(vec![ascii(&mut rng)], 1) });
                    }
                },
                "unicode" if left >= 8 => match rng.below(100) {
                    0..30 => line.push(cell(vec![rng.range(0x4e00, 0x9fff)], 2)),
                    30..45 => {
                        let chars = vec![rng.pick("aeiouxyz"), rng.range(0x300, 0x36f)];
                        line.push(cell(chars, 1));
                    },
                    45..60 => line.push(cell(vec![rng.range(0x1f600, 0x1f64f)], 2)),
                    60..75 => line.push(cell(vec![rng.range(0xe0a0, 0xe0d4)], 1)),
                    _ => {
                        for _ in 0..1 + rng.below(6) {
                            line.push(cell(vec![rng.range(97, 122)], 1));
                        }
                        line.push(cell(vec![], 1));
                    },
                },
                _ => line.push(cell(vec![], 1)),
            }
            used = line.iter().map(|cell| cell.columns).sum();
        }
        lines.push(line);
    }
    lines
}

/// One full frame, the way the terminal's CPU renderer draws it.
fn frame(ctx: &mut Context, screen: &[Vec<ScreenCell>], width: i32, height: i32) {
    let m = ctx.metrics();
    ctx.begin_batch();
    ctx.clear(0, 0, width, height, BG, 1.0);
    for (row, line) in screen.iter().enumerate() {
        let y = row as i32 * m.cell_height;
        let mut x = 0;
        for run in line.chunk_by(|a, b| a.bg == b.bg) {
            let columns: usize = run.iter().map(|c| c.columns).sum();
            let w = columns as i32 * m.cell_width;
            if let Some(bg) = run[0].bg {
                ctx.clear(x, y, w, m.cell_height, bg, 1.0);
            }
            x += w;
        }
    }
    for (row, line) in screen.iter().enumerate() {
        let y = row as i32 * m.cell_height;
        let mut x = 0;
        let same = |a: &ScreenCell, b: &ScreenCell| {
            (a.fg, a.bold, a.italic, a.underline) == (b.fg, b.bold, b.italic, b.underline)
        };
        for run in line.chunk_by(same) {
            let mut cells = Vec::with_capacity(run.len());
            for c in run {
                if !c.chars.is_empty() || c.underline != Underline::None {
                    cells.push(Cell { chars: &c.chars, x, y, columns: c.columns as i32 });
                }
                x += c.columns as i32 * m.cell_width;
            }
            let style = Style {
                fg: run[0].fg,
                bg: BG,
                deco: run[0].fg,
                bg_alpha: 0.0,
                draw_bg: false,
                bold: run[0].bold,
                italic: run[0].italic,
                strikethrough: false,
                overline: false,
                boxed: false,
                underline: run[0].underline,
            };
            ctx.draw_cells(&cells, &style);
        }
    }
    ctx.end_batch();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let detail = args.iter().any(|a| a == "-v");
    // `--soak=N`: N synced frames, watching the server's memory and resources.
    let soak: Option<u32> =
        args.iter().find_map(|a| a.strip_prefix("--soak=")).map(|n| n.parse().unwrap());
    let kinds: Vec<&str> = KINDS
        .into_iter()
        .filter(|k| args.iter().all(|a| a.starts_with('-')) || args.iter().any(|a| a == k))
        .collect();

    println!(
        "{:12} {:>9} {:>10} {:>9} {:>10} {:>11} {:>11}",
        "kind", "cold req", "cold bytes", "warm req", "warm bytes", "server ms/f", "client ms/f"
    );
    for kind in kinds {
        // A new server each time, so that every kind starts with an empty glyph cache.
        let server = Server::start();
        let count = Arc::new(Mutex::new(Count::default()));
        let (display, _proxy) = proxy(server.number, count.clone());
        let display = format!("127.0.0.1:{display}");

        let (owner, screen_number) = x11rb::connect(Some(&format!(":{}", server.number))).unwrap();
        let root = owner.setup().roots[screen_number].root;

        let mut ctx = Context::new().unwrap();
        assert!(ctx.set_font(&Font {
            family: "DejaVu Sans Mono".into(),
            size_px: 16.0,
            weight: 0,
            cell_width_scale: 1.0,
            cell_height_scale: 1.0,
            scale_factor: 1,
            antialias: Antialias::Gray,
            hint: Hint::Default,
        }));
        let m = ctx.metrics();
        let (width, height) = (COLS as i32 * m.cell_width, ROWS as i32 * m.cell_height);

        let window = owner.generate_id().unwrap();
        let aux = CreateWindowAux::new();
        let (w, h) = (width as u16, height as u16);
        let class = WindowClass::INPUT_OUTPUT;
        owner.create_window(24, window, root, 0, 0, w, h, 0, class, 0, &aux).unwrap();
        owner.map_window(window).unwrap();
        owner.get_input_focus().unwrap().reply().unwrap();

        let name_c = CString::new(display).unwrap();
        let mut canvas = Canvas::new(Some(&name_c), window.into()).unwrap();
        // SAFETY: the canvas outlives the context's use of its surface.
        unsafe { ctx.set_target(canvas.cairo().cast()) };
        ctx.set_caching(!args.iter().any(|a| a == "--direct"));
        let content = screen(kind);
        let mut draw = |canvas: &mut Canvas| {
            frame(&mut ctx, &content, width, height);
            canvas.present(&[Rect { x: 0, y: 0, width, height }]).unwrap();
            canvas.sync();
        };
        let measure = |draw: &mut dyn FnMut(&mut Canvas), canvas: &mut Canvas| {
            canvas.sync();
            let before = count.lock().unwrap().clone();
            draw(canvas);
            let after = count.lock().unwrap().clone();
            let mut opcodes = after.opcodes;
            for (key, n) in &before.opcodes {
                *opcodes.get_mut(key).unwrap() -= n;
            }
            Count {
                requests: after.requests - before.requests,
                bytes: after.bytes - before.bytes,
                opcodes,
            }
        };

        if let Some(frames) = soak {
            run_soak(kind, frames, &server, &owner, &mut || draw(&mut canvas));
            // SAFETY: detaching is always valid.
            unsafe { ctx.set_target(std::ptr::null_mut()) };
            continue;
        }

        let cold = measure(&mut draw, &mut canvas);
        draw(&mut canvas);
        let warm = measure(&mut draw, &mut canvas);
        let (cpu, client) = (server.cpu(), thread_cpu());
        for _ in 0..WARM {
            draw(&mut canvas);
        }
        let cpu = (server.cpu() - cpu) * 1e3 / f64::from(WARM);
        let client = (thread_cpu() - client) * 1e3 / f64::from(WARM);
        println!(
            "{kind:12} {:>9} {:>10} {:>9} {:>10} {cpu:>11.2} {client:>11.2}",
            cold.requests, cold.bytes, warm.requests, warm.bytes
        );
        if detail {
            let render = owner_render(&owner);
            for (what, count) in [("cold", cold), ("warm", warm)] {
                let list: Vec<String> = count
                    .opcodes
                    .iter()
                    .filter(|(_, n)| **n > 0)
                    .map(|(&(a, b), n)| format!("{} {n}", name(a, b, render)))
                    .collect();
                println!("    {what}: {}", list.join(", "));
            }
        }
        // SAFETY: detaching is always valid.
        unsafe { ctx.set_target(std::ptr::null_mut()) };
    }
}

fn run_soak(
    kind: &str,
    frames: u32,
    server: &Server,
    owner: &impl Connection,
    draw: &mut dyn FnMut(),
) {
    let report = |done: u32| {
        let status = std::fs::read_to_string(format!("/proc/{}/status", server.child.id()));
        let rss: u64 = status
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))
            .and_then(|l| l.split_whitespace().next()?.parse().ok())
            .unwrap();
        let mut resources = BTreeMap::new();
        let mut pixmap_bytes = 0;
        for client in owner.res_query_clients().unwrap().reply().unwrap().clients {
            let id = client.resource_base;
            let bytes = owner.res_query_client_pixmap_bytes(id).unwrap().reply().unwrap();
            pixmap_bytes += u64::from(bytes.bytes) + (u64::from(bytes.bytes_overflow) << 32);
            for t in owner.res_query_client_resources(id).unwrap().reply().unwrap().types {
                *resources.entry(t.resource_type).or_insert(0) += t.count;
            }
        }
        let list: Vec<String> = resources
            .iter()
            .map(|(&atom, n)| {
                let name = owner.get_atom_name(atom).unwrap().reply().unwrap().name;
                format!("{} {n}", String::from_utf8_lossy(&name))
            })
            .collect();
        println!(
            "{kind} frame {done}: rss {rss} kB, pixmaps {pixmap_bytes} B; {}",
            list.join(", ")
        );
    };
    for i in 0..=frames {
        draw();
        if i % (frames / 4).max(1) == 0 {
            report(i);
        }
    }
}

fn owner_render(conn: &impl Connection) -> u8 {
    conn.query_extension(b"RENDER").unwrap().reply().unwrap().major_opcode
}

fn thread_cpu() -> f64 {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
    stat.split(' ').next().unwrap().parse::<f64>().unwrap() * 1e-9
}
