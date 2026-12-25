//! A specimen sheet: `cargo run --example sheet -- out.png [size_px [family]]`.

use std::ffi::{CString, c_char};

use cairo_sys as cairo;
use vtedraw::{Antialias, Cell, Color, Context, Font, Hint, Style, Underline};

// Not among cairo-sys-rs's bindings.
unsafe extern "C" {
    fn cairo_surface_write_to_png(
        surface: *mut cairo::cairo_surface_t,
        filename: *const c_char,
    ) -> cairo::cairo_status_t;
}

fn rgb(hex: u32) -> Color {
    let channel = |shift: u32| (((hex >> shift) & 0xff) * 0x101) as u16;
    Color { r: channel(16), g: channel(8), b: channel(0) }
}

struct Sheet {
    ctx: Context,
    y: i32,
}

impl Sheet {
    /// Draw `text` as cells from column `column` of the current row.
    fn text(&mut self, column: i32, text: &str, style: Style) -> i32 {
        let width = self.ctx.metrics().cell_width;
        let mut clusters: Vec<(Vec<char>, i32)> = Vec::new();
        for c in text.chars() {
            match c {
                '\u{300}'..='\u{36f}' => clusters.last_mut().expect("base").0.push(c),
                // Enough of East Asian Width for the sample text.
                '\u{1100}'..='\u{115f}'
                | '\u{3000}'..='\u{9fff}'
                | '\u{ac00}'..='\u{d7a3}'
                | '\u{ff00}'..='\u{ff60}' => clusters.push((vec![c], 2)),
                _ => clusters.push((vec![c], 1)),
            }
        }
        let mut column = column;
        let cells: Vec<Cell> = clusters
            .iter()
            .map(|(chars, columns)| {
                let cell = Cell { chars, x: 8 + column * width, y: self.y, columns: *columns };
                column += columns;
                cell
            })
            .collect();
        self.ctx.draw_cells(&cells, &style);
        column
    }

    fn line(&mut self, text: &str, style: Style) {
        self.text(0, text, style);
        self.newline();
    }

    fn newline(&mut self) {
        self.y += self.ctx.metrics().cell_height;
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().unwrap_or_else(|| "sheet.png".into());
    let size_px = args.next().map_or(16.0, |s| s.parse().expect("size in pixels"));
    let family = args.next().unwrap_or_else(|| "DejaVu Sans Mono".into());

    let mut ctx = Context::new().expect("context");
    let font = Font {
        family,
        size_px,
        weight: 0,
        cell_width_scale: 1.0,
        cell_height_scale: 1.0,
        scale_factor: 1,
        antialias: Antialias::Gray,
        hint: Hint::Default,
    };
    assert!(ctx.set_font(&font), "font not usable");
    let m = ctx.metrics();
    println!("{m:?}");

    let (width, height) = (m.cell_width * 64 + 16, m.cell_height * 22 + 16);
    // SAFETY: plain Cairo object creation; destroyed below.
    let (surface, cr) = unsafe {
        let surface = cairo::cairo_image_surface_create(cairo::FORMAT_A_RGB32, width, height);
        (surface, cairo::cairo_create(surface))
    };
    // SAFETY: cr outlives the drawing and is detached before it is destroyed.
    unsafe { ctx.set_target(cr) };
    ctx.clear(0, 0, width, height, rgb(0x1d1f21), 1.0);

    let plain = Style {
        fg: rgb(0xd0d0d0),
        bg: rgb(0x1d1f21),
        deco: rgb(0xff5555),
        bg_alpha: 1.0,
        draw_bg: false,
        bold: false,
        italic: false,
        strikethrough: false,
        overline: false,
        boxed: false,
        underline: Underline::None,
    };
    let mut sheet = Sheet { ctx, y: 8 };
    sheet.line("!\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ", plain);
    sheet.line("[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~ gjpqy ÅÉÎÕÜ", plain);
    sheet.line("Bold: The quick brown fox 0123", Style { bold: true, ..plain });
    sheet.line("Italic: The quick brown fox 0123", Style { italic: true, ..plain });
    sheet.line("Bold italic: The quick brown fox", Style { bold: true, italic: true, ..plain });
    sheet.line("Wide: 漢字テスト 한글 ｆｕｌｌ |", plain);
    sheet.line("Combining: e\u{301} a\u{308} n\u{303} o\u{302}\u{323} q\u{307}\u{323} |", plain);
    sheet.line("Fallback: αβγ Ελλ Жя ✓✗ → ⌘ ☃ \u{fffe}", plain);
    sheet.newline();
    for (name, underline) in [
        ("single gjpqy", Underline::Single),
        ("double gjpqy", Underline::Double),
        ("curly gjpqy", Underline::Curly),
        ("dotted gjpqy", Underline::Dotted),
        ("dashed gjpqy", Underline::Dashed),
    ] {
        let column = sheet.text(0, name, Style { underline, ..plain });
        sheet.text(column + 2, "漢字", Style { underline, ..plain });
        sheet.newline();
    }
    let column = sheet.text(0, "strikethrough", Style { strikethrough: true, ..plain });
    let column = sheet.text(column + 2, "overline", Style { overline: true, ..plain });
    let column = sheet.text(column + 2, "boxed", Style { boxed: true, ..plain });
    let inverse = Style { fg: rgb(0x1d1f21), bg: rgb(0x8abeb7), draw_bg: true, ..plain };
    let column = sheet.text(column + 2, " inverse ", inverse);
    sheet.text(column + 1, " half ", Style { bg_alpha: 0.5, ..inverse });
    sheet.newline();
    for row in [
        "┌──────┬──────┐ ╔══════╦══════╗ ╭──────╮ ┏━━━━┓ █▉▊▋▌▍▎▏",
        "│      │      │ ║      ║      ║ │ ╲  ╱ │ ┃    ┃ ▁▂▃▄▅▆▇█",
        "├──────┼──────┤ ╠══════╬══════╣ │ ╱  ╲ │ ┗━━━━┛ ░░▒▒▓▓██",
        "└──────┴──────┘ ╚══════╩══════╝ ╰──────╯ ┄┄┈┈╌╌ ▖▗▘▙▚▛▜▝▞▟",
        "Braille: ⠁⠃⠇⡇⣇⣧⣷⣿  Sextants: 🬀🬁🬂🬻",
    ] {
        sheet.line(row, plain);
    }

    let path = CString::new(out).expect("path");
    // SAFETY: the context is detached before its target goes away.
    unsafe {
        sheet.ctx.set_target(std::ptr::null_mut());
        let status = cairo_surface_write_to_png(surface, path.as_ptr());
        assert_eq!(status, cairo::STATUS_SUCCESS, "writing the PNG");
        cairo::cairo_destroy(cr);
        cairo::cairo_surface_destroy(surface);
    }
}
