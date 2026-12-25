//! Draws to image surfaces and checks where the ink landed. No X server needed.

use std::ffi::CStr;

use cairo_sys as cairo;
use vtedraw::{Antialias, Cell, Color, Context, Font, Hint, Style, Underline};

const BLACK: Color = Color { r: 0, g: 0, b: 0 };
const WHITE: Color = Color { r: 0xffff, g: 0xffff, b: 0xffff };
const RED: Color = Color { r: 0xffff, g: 0, b: 0 };
const BLUE: Color = Color { r: 0, g: 0, b: 0xffff };

const W: i32 = 200;
const H: i32 = 80;
/// Where test cells go: room on every side to notice ink that strays.
const X: i32 = 40;
const Y: i32 = 20;

struct Image {
    surface: *mut cairo::cairo_surface_t,
    cr: *mut cairo::cairo_t,
}

impl Image {
    fn new() -> Self {
        // SAFETY: plain Cairo object creation; freed in Drop.
        unsafe {
            let surface = cairo::cairo_image_surface_create(cairo::FORMAT_A_RGB32, W, H);
            let cr = cairo::cairo_create(surface);
            assert_eq!(cairo::cairo_status(cr), cairo::STATUS_SUCCESS);
            Self { surface, cr }
        }
    }

    /// Premultiplied 0xAARRGGBB.
    fn pixel(&self, x: i32, y: i32) -> u32 {
        assert!((0..W).contains(&x) && (0..H).contains(&y));
        // SAFETY: the surface is flushed and the offset is inside it.
        unsafe {
            cairo::cairo_surface_flush(self.surface);
            let data = cairo::cairo_image_surface_get_data(self.surface);
            let stride = cairo::cairo_image_surface_get_stride(self.surface) as isize;
            data.offset(y as isize * stride + x as isize * 4).cast::<u32>().read()
        }
    }

    /// Every pixel that is not fully transparent.
    fn ink(&self) -> Vec<(i32, i32)> {
        (0..H)
            .flat_map(|y| (0..W).map(move |x| (x, y)))
            .filter(|&(x, y)| self.pixel(x, y) != 0)
            .collect()
    }

    fn all(&self) -> Vec<u32> {
        (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).map(|(x, y)| self.pixel(x, y)).collect()
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: created in new().
        unsafe {
            cairo::cairo_destroy(self.cr);
            cairo::cairo_surface_destroy(self.surface);
        }
    }
}

fn font(size_px: f64) -> Font {
    Font {
        family: "DejaVu Sans Mono".into(),
        size_px,
        weight: 0,
        cell_width_scale: 1.0,
        cell_height_scale: 1.0,
        scale_factor: 1,
        antialias: Antialias::Gray,
        hint: Hint::Default,
    }
}

fn plain() -> Style {
    Style {
        fg: WHITE,
        bg: BLACK,
        deco: WHITE,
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

fn context() -> Context {
    let mut ctx = Context::new().expect("context");
    assert!(ctx.set_font(&font(16.0)));
    ctx
}

/// Draw one row of cells starting at (X, Y); `(text, columns)` per cell.
fn render(style: &Style, cells: &[(&str, i32)]) -> Image {
    let mut ctx = context();
    let width = ctx.metrics().cell_width;
    let chars: Vec<Vec<char>> = cells.iter().map(|(s, _)| s.chars().collect()).collect();
    let mut x = X;
    let row: Vec<Cell> = chars
        .iter()
        .zip(cells)
        .map(|(chars, &(_, columns))| {
            let cell = Cell { chars, x, y: Y, columns };
            x += columns * width;
            cell
        })
        .collect();
    let image = Image::new();
    // SAFETY: the image outlives the context's use of it.
    unsafe { ctx.set_target(image.cr) };
    ctx.draw_cells(&row, style);
    image
}

fn rows(ink: &[(i32, i32)]) -> Vec<i32> {
    let mut rows: Vec<i32> = ink.iter().map(|&(_, y)| y).collect();
    rows.sort();
    rows.dedup();
    rows
}

#[test]
fn metrics_are_sane() {
    let ctx = context();
    let m = ctx.metrics();
    assert!((9..=11).contains(&m.cell_width), "{m:?}");
    assert!((17..=21).contains(&m.cell_height), "{m:?}");
    assert!(m.ascent > m.descent && m.descent > 0, "{m:?}");
    assert!(m.ascent + m.descent <= m.cell_height, "{m:?}");
    assert!(m.underline_thickness >= 1 && m.strikethrough_thickness >= 1, "{m:?}");
    assert!(m.underline_position > m.strikethrough_position, "{m:?}");
    assert!(m.underline_position + m.underline_thickness <= m.cell_height, "{m:?}");
    assert_eq!(m.overflow_top, m.cell_height - m.underline_position, "{m:?}");
    assert!(m.overflow_bottom >= 1, "{m:?}");
    assert!(vtedraw::vte_version().starts_with("0."));
}

#[test]
fn font_sizes_and_rejected_fonts() {
    let mut ctx = Context::new().expect("context");
    assert_eq!(ctx.metrics(), Default::default());
    let mut last = 0;
    for size in [8.0, 12.0, 16.0, 24.0, 48.0, 13.5, 16.0] {
        assert!(ctx.set_font(&font(size)), "{size}");
        let m = ctx.metrics();
        if size != 13.5 && size > 8.0 && last < m.cell_height {
            assert!(m.cell_height > last);
        }
        last = m.cell_height;
    }
    let good = ctx.metrics();
    for size in [0.0, -3.0, f64::NAN, f64::INFINITY, 1e9] {
        assert!(!ctx.set_font(&font(size)), "{size}");
    }
    let nul = Font { family: "a\0b".into(), ..font(16.0) };
    assert!(!ctx.set_font(&nul));
    assert_eq!(ctx.metrics(), good);

    let spaced = Font { cell_width_scale: 1.5, cell_height_scale: 1.5, ..font(16.0) };
    assert!(ctx.set_font(&spaced));
    assert!(ctx.metrics().cell_width > good.cell_width);
    assert!(ctx.metrics().cell_height > good.cell_height);
}

#[test]
fn text_lands_in_its_cell() {
    let m = context().metrics();
    let ink = render(&plain(), &[("A", 1)]).ink();
    assert!(ink.len() > 10);
    assert!(
        ink.iter()
            .all(|&(x, y)| x >= X - 1 && x <= X + m.cell_width && y >= Y && y < Y + m.cell_height)
    );
    assert!(render(&plain(), &[(" ", 1)]).ink().is_empty());
    assert!(render(&plain(), &[("", 1)]).ink().is_empty());
}

#[test]
fn wide_characters_use_two_cells() {
    let m = context().metrics();
    let ink = render(&plain(), &[("漢", 2)]).ink();
    let right = ink.iter().map(|p| p.0).max().expect("ink");
    assert!(right >= X + m.cell_width, "only one cell used");
    assert!(right <= X + 2 * m.cell_width);
}

#[test]
fn combining_marks_are_drawn() {
    let base = render(&plain(), &[("e", 1)]).ink();
    let marked = render(&plain(), &[("e\u{301}", 1)]).ink();
    let top = |ink: &[(i32, i32)]| rows(ink)[0];
    assert!(top(&marked) < top(&base), "no accent above the e");
    // Two marks stack on one base.
    let twice = render(&plain(), &[("e\u{301}\u{323}", 1)]).ink();
    assert!(rows(&twice).last() > rows(&marked).last(), "no dot below");
}

#[test]
fn horizontal_box_lines_join() {
    let m = context().metrics();
    let image = render(&plain(), &[("─", 1), ("─", 1)]);
    let line = rows(&image.ink());
    assert!(!line.is_empty());
    for y in line {
        for x in X..X + 2 * m.cell_width {
            assert_eq!(image.pixel(x, y), 0xffffffff, "gap at {x},{y}");
        }
    }
}

#[test]
fn full_block_fills_the_cell_exactly() {
    let m = context().metrics();
    let image = render(&plain(), &[("█", 1)]);
    for y in 0..H {
        for x in 0..W {
            let inside = (X..X + m.cell_width).contains(&x) && (Y..Y + m.cell_height).contains(&y);
            assert_eq!(image.pixel(x, y), if inside { 0xffffffff } else { 0 }, "{x},{y}");
        }
    }
}

#[test]
fn bold_and_italic_change_the_glyph() {
    let weight = |image: &Image| image.all().iter().map(|p| u64::from(p >> 24)).sum::<u64>();
    let regular = render(&plain(), &[("H", 1)]);
    let bold = render(&Style { bold: true, ..plain() }, &[("H", 1)]);
    let italic = render(&Style { italic: true, ..plain() }, &[("H", 1)]);
    let both = render(&Style { bold: true, italic: true, ..plain() }, &[("H", 1)]);
    assert!(weight(&bold) > weight(&regular));
    assert!(italic.all() != regular.all());
    assert!(both.all() != bold.all() && both.all() != italic.all());
}

#[test]
fn underline_styles() {
    let m = context().metrics();
    let draw = |underline| {
        let style = Style { underline, deco: RED, ..plain() };
        render(&style, &[("", 1), ("", 1)])
    };
    assert!(draw(Underline::None).ink().is_empty());

    let styles = [
        Underline::Single,
        Underline::Double,
        Underline::Curly,
        Underline::Dotted,
        Underline::Dashed,
    ];
    let images: Vec<Image> = styles.iter().map(|&u| draw(u)).collect();
    for (i, image) in images.iter().enumerate() {
        let ink = image.ink();
        assert!(!ink.is_empty(), "{:?}", styles[i]);
        assert!(ink.iter().all(|&(_, y)| y > Y + m.ascent / 2 && y <= Y + m.cell_height));
        // Only the decoration colour: red channel carries the coverage.
        assert!(ink.iter().all(|&(x, y)| image.pixel(x, y) & 0x00ffff == 0));
        for other in &images[..i] {
            assert!(image.all() != other.all(), "{:?} repeats a style", styles[i]);
        }
    }

    let width = 2 * m.cell_width;
    let on_line = |image: &Image| {
        (X..X + width).filter(|&x| image.pixel(x, Y + m.underline_position) != 0).count() as i32
    };
    assert_eq!(on_line(&images[0]), width);
    assert!(on_line(&images[3]) < width, "dotted line has no gaps");
    assert!(on_line(&images[4]) < width, "dashed line has no gaps");

    let double = rows(&images[1].ink());
    assert!(double.windows(2).any(|w| w[1] - w[0] > 1), "double has no gap: {double:?}");
    assert!(rows(&images[2].ink()).len() > m.underline_thickness as usize, "curl is flat");
}

#[test]
fn strikethrough_overline_boxed() {
    let m = context().metrics();
    let strike = render(&Style { strikethrough: true, deco: RED, ..plain() }, &[("", 1)]);
    let expect: Vec<i32> =
        (0..m.strikethrough_thickness).map(|i| Y + m.strikethrough_position + i).collect();
    assert_eq!(rows(&strike.ink()), expect);
    // In the foreground colour, not the underline colour.
    assert_eq!(strike.pixel(X, expect[0]), 0xffffffff);

    let over = render(&Style { overline: true, ..plain() }, &[("", 1)]);
    assert_eq!(rows(&over.ink())[0], Y);

    let boxed = render(&Style { boxed: true, ..plain() }, &[("", 1), ("", 1)]);
    let right = X + 2 * m.cell_width - 1;
    let bottom = Y + m.cell_height - 1;
    for (x, y) in [(X, Y), (right, Y), (X, bottom), (right, bottom)] {
        assert_eq!(boxed.pixel(x, y), 0xffffffff, "{x},{y}");
    }
    assert_eq!(boxed.pixel(X + 2, Y + 2), 0);
    assert_eq!(boxed.pixel(X + m.cell_width, Y + 2), 0, "one box per run");
}

#[test]
fn colours_and_alpha() {
    let m = context().metrics();
    let style = Style { fg: RED, bg: BLUE, draw_bg: true, ..plain() };
    let image = render(&style, &[("█", 1), (" ", 1)]);
    assert_eq!(image.pixel(X, Y), 0xffff0000);
    assert_eq!(image.pixel(X + m.cell_width, Y), 0xff0000ff);
    assert_eq!(image.pixel(X + 2 * m.cell_width, Y), 0);

    let half = Style { bg_alpha: 0.5, ..style };
    let pixel = render(&half, &[(" ", 1)]).pixel(X, Y);
    assert!((127..=128).contains(&(pixel >> 24)), "{pixel:08x}");
    assert_eq!(pixel & 0xffff00, 0);
}

#[test]
fn clear_replaces_fill_blends_and_clips_nest() {
    let mut ctx = context();
    let image = Image::new();
    // SAFETY: the image outlives the context's use of it.
    unsafe { ctx.set_target(image.cr) };
    ctx.clear(0, 0, W, H, RED, 1.0);
    ctx.clear(0, 0, W, H, BLUE, 0.5);
    assert_eq!(image.pixel(0, 0) >> 16, 0x8000, "clear must not blend");
    ctx.fill_rect(0, 0, W, H, RED, 0.5);
    assert!(image.pixel(0, 0) & 0x00ff0000 != 0 && image.pixel(0, 0) & 0xff != 0);

    ctx.clear(0, 0, W, H, BLACK, 0.0);
    ctx.push_clip(10, 10, 20, 20);
    ctx.push_clip(0, 0, 15, 15);
    ctx.fill_rect(0, 0, W, H, WHITE, 1.0);
    assert_eq!(image.ink().len(), 25);
    ctx.pop_clip();
    ctx.fill_rect(0, 0, W, H, WHITE, 1.0);
    assert_eq!(image.ink().len(), 400);
    ctx.pop_clip();
    ctx.pop_clip(); // one too many is ignored
    ctx.stroke_rect(100, 40, 10, 10, WHITE);
    assert_eq!(image.ink().len(), 400 + 36);
}

#[test]
fn hostile_input_is_harmless() {
    let mut ctx = context();
    let image = Image::new();
    let many = ['\u{301}'; 64];
    let cells = [
        Cell { chars: &many, x: X, y: Y, columns: 1 },
        Cell { chars: &['a'], x: i32::MAX, y: Y, columns: 1 },
        Cell { chars: &['a'], x: X, y: i32::MIN, columns: i32::MAX },
        Cell { chars: &['\0', '\u{10ffff}'], x: X, y: Y, columns: 0 },
    ];
    // No target yet: nothing to do.
    ctx.draw_cells(&cells, &plain());
    // SAFETY: the image outlives the context's use of it.
    unsafe { ctx.set_target(image.cr) };
    ctx.draw_cells(&cells, &plain());
    ctx.draw_cells(&[], &plain());
}

#[test]
fn retargeting_and_drop() {
    let mut ctx = context();
    let curly = Style { underline: Underline::Curly, draw_bg: true, ..plain() };
    let cells = [Cell { chars: &['x'], x: X, y: Y, columns: 1 }];
    let first = Image::new();
    // SAFETY: each image is detached or replaced before it is dropped.
    unsafe { ctx.set_target(first.cr) };
    ctx.push_clip(0, 0, 5, 5);
    let second = Image::new();
    unsafe { ctx.set_target(second.cr) };
    ctx.draw_cells(&cells, &curly);
    assert!(!second.ink().is_empty(), "the old target's clip followed");
    unsafe { ctx.set_target(std::ptr::null_mut()) };
    drop(first);
    drop(second);
    ctx.draw_cells(&cells, &curly);
    let third = Image::new();
    unsafe { ctx.set_target(third.cr) };
    ctx.draw_cells(&cells, &curly);
    assert!(!third.ink().is_empty());
    // SAFETY: the status query only reads the context.
    let status =
        unsafe { CStr::from_ptr(cairo::cairo_status_to_string(cairo::cairo_status(third.cr))) };
    assert_eq!(status.to_str(), Ok("no error has occurred"));
    drop(ctx);
}

/// White text on black: ASCII in all four faces, then box corners, diagonals,
/// an undercurl and CJK from a fallback font.
fn sample(antialias: Antialias, hint: Hint, caching: bool) -> (Vec<u32>, Vec<u32>) {
    let mut ctx = Context::new().expect("context");
    assert!(ctx.set_font(&Font { antialias, hint, ..font(16.0) }));
    ctx.set_caching(caching);
    let width = ctx.metrics().cell_width;
    let draw = |ctx: &mut Context, text: &str, columns: i32, style: &Style| {
        let chars: Vec<[char; 1]> = text.chars().map(|c| [c]).collect();
        let cells: Vec<Cell> = chars
            .iter()
            .enumerate()
            .map(|(i, c)| Cell { chars: c, x: i as i32 * columns * width, y: Y, columns })
            .collect();
        let image = Image::new();
        // SAFETY: the image is detached before it is dropped.
        unsafe { ctx.set_target(image.cr) };
        ctx.clear(0, 0, W, H, BLACK, 1.0);
        ctx.draw_cells(&cells, style);
        let pixels = image.all();
        // SAFETY: detaching is always valid.
        unsafe { ctx.set_target(std::ptr::null_mut()) };
        pixels
    };

    let mut ascii = Vec::new();
    for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
        let style = Style { bold, italic, ..plain() };
        ascii.extend(draw(&mut ctx, "Wag@%&4/?", 1, &style));
    }
    let mut other = draw(&mut ctx, "╭╮╯╰╱╲╳", 1, &plain());
    let curly = Style { underline: Underline::Curly, ..plain() };
    other.extend(draw(&mut ctx, "      ", 1, &curly));
    other.extend(draw(&mut ctx, "漢字한", 2, &plain()));
    (ascii, other)
}

fn colours(pixels: &[u32]) -> std::collections::BTreeSet<u32> {
    pixels.iter().copied().collect()
}

fn grey(pixel: u32) -> bool {
    let [_, r, g, b] = pixel.to_be_bytes();
    r == g && g == b
}

#[test]
fn antialiasing_choice() {
    let two = [0xff000000, 0xffffffff].into();
    // The order matters: a later choice must not get an earlier one's glyphs.
    for caching in [true, false] {
        for hint in [Hint::Default, Hint::None, Hint::Full] {
            let (ascii, other) = sample(Antialias::None, hint, caching);
            assert_eq!(colours(&ascii), two, "{hint:?} {caching}");
            assert_eq!(colours(&other), two, "{hint:?} {caching}");

            let (ascii, other) = sample(Antialias::Gray, hint, caching);
            assert!(colours(&ascii).len() > 16, "{hint:?} {caching}");
            assert!(ascii.iter().chain(&other).all(|&p| grey(p)), "{hint:?} {caching}");

            let (ascii, _) = sample(Antialias::Subpixel, hint, caching);
            assert!(ascii.iter().any(|&p| !grey(p)), "{hint:?} {caching}");
        }
    }
}

#[test]
fn hinting_choice() {
    let draw = |hint| sample(Antialias::Gray, hint, true).0;
    assert!(draw(Hint::None) != draw(Hint::Full));
}

/// The two tests above again, under a user configuration which says the
/// opposite in the way that is hardest to beat.
#[test]
fn fontconfig_does_not_win() {
    if std::env::var_os("VTD_HOSTILE").is_some() {
        // "default" follows it.
        let (ascii, _) = sample(Antialias::Default, Hint::Default, true);
        assert_eq!(colours(&ascii).len(), 2);
        return;
    }
    let path = std::env::temp_dir().join(format!("vtedraw-fonts-{}.conf", std::process::id()));
    std::fs::write(
        &path,
        r#"<fontconfig><include>/etc/fonts/fonts.conf</include><match target="font">
<edit name="antialias" mode="assign"><bool>false</bool></edit>
<edit name="hinting" mode="assign"><bool>false</bool></edit>
<edit name="hintstyle" mode="assign"><const>hintnone</const></edit>
<edit name="rgba" mode="assign"><const>none</const></edit>
</match></fontconfig>"#,
    )
    .unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "antialiasing_choice", "hinting_choice", "fontconfig_does_not_win"])
        .env("FONTCONFIG_FILE", &path)
        .env("VTD_HOSTILE", "1")
        .status()
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(status.success());
}
