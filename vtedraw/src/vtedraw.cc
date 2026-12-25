/* include/vtedraw.h on top of VTE's DrawingCairo. draw_cells() and the metric
 * arithmetic follow Terminal::draw_cells and Terminal::apply_font_metrics in
 * VTE's vte.cc, which cannot be vendored without the whole terminal. */

#include "config.h"

#include <algorithm>
#include <cmath>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "attr.hh"
#include "batch.hh"
#include "drawing-cairo.hh"
#include "fontmap.hh"
#include "fonts-pangocairo.hh"
#include "minifont.hh"
#include "vtedefines.hh"
#include "vteunistr.h"

#include "vtedraw.h"

using vte::view::DrawingCairo;
using Request = vte::view::DrawingContext::TextRequest;
using Rgb = vte::color::rgb;

namespace {

/* VTE's font cache and vteunistr table are globals without locks. */
std::mutex s_lock;

struct FontSpec {
    std::string family;
    double size_px{0};
    int weight{400};
    double width_scale{1};
    double height_scale{1};
    int scale_factor{1};
    VtdAntialias antialias{VTD_ANTIALIAS_DEFAULT};
    VtdHint hint{VTD_HINT_DEFAULT};
};

vte::Freeable<cairo_font_options_t>
make_font_options(FontSpec const &spec)
{
    if (spec.antialias == VTD_ANTIALIAS_DEFAULT && spec.hint == VTD_HINT_DEFAULT)
        return {};

    auto options = vte::take_freeable(cairo_font_options_create());
    switch (spec.antialias) {
    case VTD_ANTIALIAS_NONE:
        cairo_font_options_set_antialias(options.get(), CAIRO_ANTIALIAS_NONE);
        break;
    case VTD_ANTIALIAS_GRAY:
        cairo_font_options_set_antialias(options.get(), CAIRO_ANTIALIAS_GRAY);
        break;
    case VTD_ANTIALIAS_SUBPIXEL:
        cairo_font_options_set_antialias(options.get(), CAIRO_ANTIALIAS_SUBPIXEL);
        break;
    default:
        break;
    }
    switch (spec.hint) {
    case VTD_HINT_NONE:
        cairo_font_options_set_hint_style(options.get(), CAIRO_HINT_STYLE_NONE);
        break;
    case VTD_HINT_SLIGHT:
        cairo_font_options_set_hint_style(options.get(), CAIRO_HINT_STYLE_SLIGHT);
        break;
    case VTD_HINT_MEDIUM:
        cairo_font_options_set_hint_style(options.get(), CAIRO_HINT_STYLE_MEDIUM);
        break;
    case VTD_HINT_FULL:
        cairo_font_options_set_hint_style(options.get(), CAIRO_HINT_STYLE_FULL);
        break;
    default:
        break;
    }
    return options;
}

/* A new drawer with its four faces loaded. */
std::unique_ptr<DrawingCairo>
load(FontSpec const &spec)
{
    auto desc = vte::take_freeable(pango_font_description_new());
    pango_font_description_set_family(desc.get(), spec.family.c_str());
    pango_font_description_set_weight(desc.get(), PangoWeight(spec.weight));
    pango_font_description_set_absolute_size(desc.get(), spec.size_px * PANGO_SCALE);

    auto const options = make_font_options(spec);
    vtd_shim_set_font_map(vtd::font_map(spec.antialias, spec.hint));
    vtd::CurrentConfig const current{spec.antialias, spec.hint};
    auto draw = std::make_unique<DrawingCairo>();
    draw->set_scale_factor(spec.scale_factor);
    /* The shim ignores the widget. */
    draw->set_text_font(nullptr, desc.get(), options.get(),
                        spec.width_scale, spec.height_scale);
    return draw;
}

/* FontInfo frees unused fonts from a GLib timeout; nothing else here runs the
 * main loop. Bounded, in case the host has sources that are always ready. */
void
run_expired_timeouts()
{
    for (int i = 0; i < 16 && g_main_context_iteration(nullptr, FALSE); i++) {
    }
}

VtdMetrics
compute_metrics(DrawingCairo &draw)
{
    int cell_width = 0, cell_height = 0, char_ascent = 0, char_descent = 0;
    GtkBorder spacing{};
    draw.get_text_metrics(&cell_width, &cell_height, &char_ascent, &char_descent, &spacing);

    cell_width = std::max(cell_width, 1);
    cell_height = std::max(cell_height, 2);
    char_ascent = std::max(char_ascent, 1);
    char_descent = std::max(char_descent, 1);
    int const char_height = char_ascent + char_descent;
    int const line = std::max(std::min(char_descent / 2, char_height / 14), 1);

    VtdMetrics m{};
    m.cell_width = cell_width;
    m.cell_height = cell_height;
    m.ascent = char_ascent;
    m.descent = char_descent;
    m.underline_thickness = line;
    m.underline_position = std::min(spacing.top + char_ascent + line, cell_height - line);
    m.strikethrough_thickness = line;
    m.strikethrough_position = spacing.top + char_ascent - char_height / 4;
    int const overline_position = spacing.top;
    m.overflow_top = cell_height - m.underline_position;
    m.overflow_bottom = overline_position + line;
    return m;
}

Rgb
rgb(VtdColor const &c)
{
    return Rgb{c.red, c.green, c.blue};
}

uint32_t
sanitize(uint32_t c)
{
    /* Larger values would be read as interned vteunistr indices. */
    if (c > 0x10ffff || (c >= 0xd800 && c <= 0xdfff))
        return 0xfffd;
    return c;
}

/* One visual run of cells in a row, as VTE's decoration loops find them. */
struct Run {
    int left, right, y, columns;
};

size_t
next_run(VtdCell const *cells, size_t n, size_t i, int column_width, Run &run)
{
    run.left = cells[i].x;
    run.columns = cells[i].columns;
    run.right = cells[i].x + cells[i].columns * column_width;
    run.y = cells[i].y;
    for (i++; i < n && cells[i].y == run.y; i++) {
        if (cells[i].x == run.right) {
            run.right += cells[i].columns * column_width;
        } else if (cells[i].x + cells[i].columns * column_width == run.left) {
            run.left = cells[i].x;
        } else {
            break;
        }
        run.columns += cells[i].columns;
    }
    return i;
}

/* DrawingContext keeps the faces to itself; naming them through a derived class
 * is the way in that leaves the vendored files alone. */
struct Peek : vte::view::DrawingContext {
    static auto fonts() { return &Peek::m_fonts; }
    static auto spacing() { return &Peek::m_char_spacing; }
    static auto undercurl() { return &Peek::m_undercurl_surface; }
};

/* VTE's limit on the glyphs it gathers before drawing them. */
constexpr int RUN_LENGTH = 100;


} // namespace

struct VtdContext {
    std::unique_ptr<DrawingCairo> draw{};
    FontSpec spec{};
    VtdMetrics metrics{};
    cairo_t *cr{nullptr};
    int clips{0};
    /* Clips pushed inside a batch, each within the one before. Cairo doesn't
     * have them; they travel with what is drawn. */
    std::vector<vtd::Box> batch_clips{};
    std::vector<Request> requests{};

    /* The surface VTE's cached undercurl was made for. The cache lives on that
     * surface's server, so it must not outlive a move to another one. */
    bool has_undercurl{false};
    cairo_surface_type_t surface_type{};
    cairo_device_t *device{nullptr};

    bool caching{true};
    int batch_depth{0};
    vtd::Batch batch{};
    vtd::ShapeCache shapes{};
    vte::view::Minifont minifont{};
    /* What the cached shapes were rasterised for. */
    cairo_surface_type_t shapes_type{};
    cairo_device_t *shapes_device{nullptr};
    cairo_antialias_t shapes_antialias{};

    ~VtdContext()
    {
        cairo_device_destroy(device);
        cairo_device_destroy(shapes_device);
    }

    void flush() { batch.flush(cr); }

    void clip_changed()
    {
        batch.set_clip(batch_clips.empty() ? std::nullopt
                                           : std::optional<vtd::Box>{batch_clips.back()});
    }

    void clip(vtd::Box const &box)
    {
        cairo_save(cr);
        cairo_new_path(cr);
        cairo_rectangle(cr, box.x0, box.y0, std::max(box.x1 - box.x0, 0),
                        std::max(box.y1 - box.y0, 0));
        cairo_clip(cr);
    }

    /* Draw without the batch, after what is in it and within its clip. */
    template<typename F>
    void direct(F &&f)
    {
        flush();
        if (batch_clips.empty()) {
            f();
            return;
        }
        clip(batch_clips.back());
        f();
        cairo_restore(cr);
    }

    /* Make the batch's clips Cairo's, for when batching ends inside them. */
    void materialize_clips()
    {
        flush();
        for (auto const &box : batch_clips) {
            clip(box);
            clips++;
        }
        batch_clips.clear();
        clip_changed();
    }

    bool prepare_cache() { return caching && prepare_shapes(); }

    /* Caching assumes whole pixels. */
    bool prepare_shapes()
    {
        cairo_matrix_t m;
        cairo_get_matrix(cr, &m);
        double sx = 1, sy = 1;
        cairo_surface_get_device_scale(cairo_get_target(cr), &sx, &sy);
        if (m.xx != 1 || m.yy != 1 || m.xy != 0 || m.yx != 0 || m.x0 != std::floor(m.x0) ||
            m.y0 != std::floor(m.y0) || sx != 1 || sy != 1)
            return false;
        auto const surface = cairo_get_target(cr);
        auto const type = cairo_surface_get_type(surface);
        auto const dev = cairo_surface_get_device(surface);
        auto const antialias = cairo_get_antialias(cr);
        if (type != shapes_type || dev != shapes_device || antialias != shapes_antialias) {
            flush();
            shapes.clear();
            cairo_device_destroy(shapes_device);
            shapes_device = cairo_device_reference(dev);
            shapes_type = type;
            shapes_antialias = antialias;
        }
        return true;
    }

    void rect(int x, int y, int width, int height, Rgb const &color, double alpha,
              cairo_operator_t op = CAIRO_OPERATOR_OVER)
    {
        batch.rect({{color.red, color.green, color.blue}, alpha, op},
                   {x, y, x + width, y + height});
    }

    /* Draw a shape through the batch; false if it has to be drawn directly. */
    bool draw_shape(vtd::Shape const &shape, int x, int y, Rgb const &color);
    void draw_glyph_string(PangoFont *font, PangoGlyphString const *glyphs, double x, double y,
                           vtd::Paint const &paint);
    bool can_batch(PangoFont *font, PangoGlyphString const *glyphs) const;
    void draw_text(Request const *requests, size_t n, uint32_t attr, Rgb const &color);

    DrawingCairo *ready()
    {
        return draw && cr ? draw.get() : nullptr;
    }

    void note_undercurl()
    {
        auto const surface = cairo_get_target(cr);
        cairo_device_destroy(device);
        device = cairo_device_reference(cairo_surface_get_device(surface));
        surface_type = cairo_surface_get_type(surface);
        has_undercurl = true;
    }

    void set_target(cairo_t *target)
    {
        cr = target;
        if (has_undercurl) {
            auto const surface = target ? cairo_get_target(target) : nullptr;
            if (!surface || cairo_surface_get_type(surface) != surface_type ||
                cairo_surface_get_device(surface) != device) {
                /* If reloading throws, draw nothing rather than use it. */
                set_drawer(nullptr);
                has_undercurl = false;
                draw = load(spec);
            }
        }
        if (draw)
            draw->set_cairo(target);
    }

    void set_drawer(std::unique_ptr<DrawingCairo> next)
    {
        flush();
        shapes.clear();
        draw = std::move(next);
    }

    void draw_cells(VtdCell const *cells, size_t n, VtdStyle const &style);
};

bool
VtdContext::draw_shape(vtd::Shape const &shape, int x, int y, Rgb const &color)
{
    VtdColor const c{color.red, color.green, color.blue};
    switch (shape.kind) {
    case vtd::Shape::Kind::Rects:
        for (auto const &f : shape.fills) {
            batch.rect({c, f.alpha, CAIRO_OPERATOR_OVER},
                       {x + f.box.x0, y + f.box.y0, x + f.box.x1, y + f.box.y1});
        }
        return true;
    case vtd::Shape::Kind::Glyph: {
        cairo_glyph_t const glyph{shape.glyph, double(x), double(y)};
        batch.glyphs(shapes.font(), {c, 1, CAIRO_OPERATOR_OVER}, &glyph, 1,
                     {x + shape.ink.x0, y + shape.ink.y0, x + shape.ink.x1, y + shape.ink.y1}, 0);
        return true;
    }
    default:
        return false;
    }
}

/* Hex boxes for unknown characters are Pango's own drawing. */
bool
VtdContext::can_batch(PangoFont *font, PangoGlyphString const *glyphs) const
{
    if (!font || !PANGO_IS_CAIRO_FONT(font) ||
        !pango_cairo_font_get_scaled_font(PANGO_CAIRO_FONT(font)))
        return false;
    for (int i = 0; i < glyphs->num_glyphs; i++) {
        auto const g = glyphs->glyphs[i].glyph;
        if (g != PANGO_GLYPH_EMPTY && (g & PANGO_GLYPH_UNKNOWN_FLAG))
            return false;
    }
    return true;
}

/* As pango_cairo_show_glyph_string(), with the baseline starting at (x, y). */
void
VtdContext::draw_glyph_string(PangoFont *font, PangoGlyphString const *string, double x, double y,
                              vtd::Paint const &paint)
{
    auto const scaled = pango_cairo_font_get_scaled_font(PANGO_CAIRO_FONT(font));
    std::vector<cairo_glyph_t> out;
    vtd::Box ink{INT32_MAX, INT32_MAX, INT32_MIN, INT32_MIN};
    auto const emit = [&] {
        if (!out.empty())
            batch.glyphs(scaled, paint, out.data(), int(out.size()), ink, 0);
        out.clear();
        ink = {INT32_MAX, INT32_MAX, INT32_MIN, INT32_MIN};
    };

    int advance = 0;
    for (int i = 0; i < string->num_glyphs; i++) {
        auto const &info = string->glyphs[i];
        double const gx = x + double(advance + info.geometry.x_offset) / PANGO_SCALE;
        double const gy = y + double(info.geometry.y_offset) / PANGO_SCALE;
        advance += info.geometry.width;
        if (info.glyph == PANGO_GLYPH_EMPTY)
            continue;

        auto const &known = shapes.glyph(cr, scaled, info.glyph);
        auto const box = known.ink;
        if (box.empty())
            continue;
        /* Cairo rounds glyph positions to pixels. */
        int const px = int(std::floor(gx + 0.5)), py = int(std::floor(gy + 0.5));
        if (known.image) {
            emit();
            batch.image(known.image, px + box.x0, py + box.y0,
                        {px + box.x0, py + box.y0, px + box.x1, py + box.y1});
            continue;
        }
        out.push_back({info.glyph, gx, gy});
        ink = {std::min(ink.x0, px + box.x0), std::min(ink.y0, py + box.y0),
               std::max(ink.x1, px + box.x1), std::max(ink.y1, py + box.y1)};
    }
    emit();
}

/* DrawingCairo::draw_text, feeding the batch. */
void
VtdContext::draw_text(Request const *requests, size_t n, uint32_t attr, Rgb const &color)
{
    auto &d = *draw;
    auto const fonts = d.*Peek::fonts();
    auto const font = fonts[attr_to_style(attr)];
    if (!font || n == 0)
        return;

    vtd::Paint const paint{{color.red, color.green, color.blue}, 1, CAIRO_OPERATOR_OVER};
    int const baseline = (d.*Peek::spacing()).top + fonts[VTE_DRAW_NORMAL]->ascent();
    int const margin = font->width() / 2 + 2 * spec.scale_factor + 2;

    /* Plain glyphs, gathered as VTE gathers them so that they stay behind the
     * graphics that VTE would draw first. */
    cairo_glyph_t pending[RUN_LENGTH];
    vtd::Box boxes[RUN_LENGTH];
    int n_pending = 0;
    cairo_scaled_font_t *pending_font = nullptr;
    auto const emit_pending = [&] {
        /* Neighbours go in together, which spares a test for each of them. */
        auto const join = batch.new_join();
        for (int first = 0; first < n_pending;) {
            auto box = boxes[first];
            int i = first + 1;
            for (; i < n_pending && boxes[i].x0 >= box.x0 &&
                   boxes[i].x0 <= box.x1 + metrics.cell_width &&
                   boxes[i].y0 < box.y1 && boxes[i].y1 > box.y0; i++) {
                box = {box.x0, std::min(box.y0, boxes[i].y0),
                       std::max(box.x1, boxes[i].x1), std::max(box.y1, boxes[i].y1)};
            }
            batch.glyphs(pending_font, paint, pending + first, i - first, box, join);
            first = i;
        }
        n_pending = 0;
    };

    auto const source = [&] {
        cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
        cairo_set_source_rgba(cr, color.red / 65535., color.green / 65535.,
                              color.blue / 65535., 1.0);
    };

    for (size_t i = 0; i < n; i++) {
        vteunistr const c = requests[i].c;
        int const cx = requests[i].x, cy = requests[i].y, columns = requests[i].columns;

        if (vte::view::Minifont::unistr_is_local_graphic(c)) {
            auto const fw = font->width(), fh = font->height();
            auto const paint_shape = [&](cairo_t *target, int x, int y, VtdColor const &tint) {
                auto const fg = rgb(tint);
                minifont.draw_graphic(target, c, &fg, metrics.cell_width, metrics.cell_height,
                                      x, y, fw, columns, fh, spec.scale_factor);
            };
            auto const &shape = shapes.get(cr, {uint32_t(c), columns, fw, fh, 0, 0}, cx, cy,
                                           metrics.cell_width * columns, metrics.cell_height,
                                           margin, paint_shape);
            if (!draw_shape(shape, cx, cy, color)) {
                direct([&] {
                    source();
                    paint_shape(cr, cx, cy, paint.color);
                });
            }
            continue;
        }

        auto const uinfo = font->get_unistr_info(c);
        auto const ufi = &uinfo->m_ufi;
        int x, right;
        d.get_char_edges(c, columns, attr, x, right);
        x += cx;
        int const y = cy + baseline;
        using Coverage = vte::view::FontInfo::UnistrInfo::Coverage;

        switch (uinfo->coverage()) {
        default:
        case Coverage::UNKNOWN:
            break;
        case Coverage::USE_PANGO_LAYOUT_LINE: {
            auto const line = ufi->using_pango_layout_line.line;
            bool plain = true;
            for (auto l = line->runs; l; l = l->next) {
                auto const run = static_cast<PangoGlyphItem *>(l->data);
                plain &= !run->item->analysis.extra_attrs &&
                         can_batch(run->item->analysis.font, run->glyphs);
#if PANGO_VERSION_CHECK(1, 50, 0)
                /* Older Pango (EL8 has 1.42) cannot shift runs like this. */
                plain &= run->y_offset == 0 && run->start_x_offset == 0 &&
                         run->end_x_offset == 0;
#endif
            }
            if (!plain) {
                direct([&] {
                    source();
                    cairo_move_to(cr, x, y);
                    pango_cairo_show_layout_line(cr, line);
                });
                break;
            }
            int advance = 0;
            for (auto l = line->runs; l; l = l->next) {
                auto const run = static_cast<PangoGlyphItem *>(l->data);
                draw_glyph_string(run->item->analysis.font, run->glyphs,
                                  x + double(advance) / PANGO_SCALE, y, paint);
                for (int k = 0; k < run->glyphs->num_glyphs; k++)
                    advance += run->glyphs->glyphs[k].geometry.width;
            }
            break;
        }
        case Coverage::USE_PANGO_GLYPH_STRING: {
            auto const pango_font = ufi->using_pango_glyph_string.font;
            auto const string = ufi->using_pango_glyph_string.glyph_string;
            if (can_batch(pango_font, string)) {
                draw_glyph_string(pango_font, string, x, y, paint);
            } else {
                direct([&] {
                    source();
                    cairo_move_to(cr, x, y);
                    pango_cairo_show_glyph_string(cr, pango_font, string);
                });
            }
            break;
        }
        case Coverage::USE_CAIRO_GLYPH: {
            auto const scaled = ufi->using_cairo_glyph.scaled_font;
            auto const glyph = ufi->using_cairo_glyph.glyph_index;
            auto const &known = shapes.glyph(cr, scaled, glyph);
            auto const box = known.ink;
            if (box.empty())
                break;
            vtd::Box const ink{x + box.x0, y + box.y0, x + box.x1, y + box.y1};
            if (known.image) {
                batch.image(known.image, ink.x0, ink.y0, ink);
                break;
            }
            if (pending_font != scaled || n_pending == RUN_LENGTH) {
                emit_pending();
                pending_font = scaled;
            }
            boxes[n_pending] = ink;
            pending[n_pending++] = {glyph, double(x), double(y)};
            break;
        }
        }
    }
    emit_pending();
}

void
VtdContext::draw_cells(VtdCell const *cells, size_t n, VtdStyle const &style)
{
    auto &d = *draw;
    int const column_width = metrics.cell_width;
    int const row_height = metrics.cell_height;
    auto const fg = rgb(style.fg);
    auto const bg = rgb(style.bg);
    auto const dc = rgb(style.deco);
    bool const cached = prepare_cache();

    if (style.draw_bg) {
        for (size_t i = 0; i < n;) {
            Run run;
            i = next_run(cells, n, i, column_width, run);
            if (cached) {
                rect(run.left, run.y, run.right - run.left, row_height, bg, style.bg_alpha);
            } else {
                d.fill_rectangle(run.left, run.y, run.right - run.left, row_height,
                                 &bg, style.bg_alpha);
            }
        }
    }

    if (style.underline != VTD_UNDERLINE_NONE || style.strikethrough ||
        style.overline || style.boxed) {
        /* apply_font_metrics; only the names VtdMetrics lacks. */
        int const thickness = metrics.underline_thickness;
        int const position = metrics.underline_position;
        int const top = metrics.overflow_bottom - thickness; /* char_spacing.top */
        int const double_position =
            std::min(top + metrics.ascent + thickness, row_height - 3 * thickness);
        double const undercurl_position =
            std::min(double(top + metrics.ascent + thickness),
                     row_height - _vte_draw_get_undercurl_height(column_width, thickness));

        auto line = [&](int x, int y, int xp, int yp, Rgb const &color) {
            if (cached) {
                /* As DrawingContext::draw_line. */
                rect(x, y, std::max(VTE_LINE_WIDTH, xp - x + 1),
                     std::max(VTE_LINE_WIDTH, yp - y + 1), color, 1.0);
            } else {
                d.draw_line(x, y, xp, yp, VTE_LINE_WIDTH, &color);
            }
        };

        auto const curl = [&](int x, double y, int columns) {
            note_undercurl();
            /* VTE antialiases the curl whatever the target says; only its
             * cached shape can be cut to two levels, so that is used even
             * without caching. */
            bool const two_level =
                spec.antialias == VTD_ANTIALIAS_NONE && (cached || prepare_shapes());
            if (!cached && !two_level) {
                d.draw_undercurl(x, y, thickness, columns, spec.scale_factor, &dc);
                return;
            }
            /* The curl starts at a fraction of a pixel that the font fixes. */
            int const top = int(std::floor(y));
            double const fraction = y - top;
            int const height = int(std::ceil(_vte_draw_get_undercurl_height(column_width,
                                                                            thickness))) + 1;
            auto &surface = d.*Peek::undercurl();
            /* VTE composites each column on its own, so cache one. */
            for (int i = 0; i < columns; i++) {
                int const left = x + i * column_width;
                auto const paint = [&](cairo_t *target, int px, int py, VtdColor const &tint) {
                    auto const fg = rgb(tint);
                    /* VTE keeps one undercurl image, made for where it draws. */
                    surface.reset();
                    d.set_cairo(target);
                    d.draw_undercurl(px, py + fraction, thickness, 1, spec.scale_factor, &fg);
                    d.set_cairo(cr);
                    surface.reset();
                };
                auto const &shape = shapes.get(
                    cr, {vtd::UNDERCURL, 1, thickness, int(fraction * 1024), 0, 0},
                    left, top, column_width, height, 2 * thickness + 4, paint);
                if (!draw_shape(shape, left, top, dc)) {
                    direct([&] {
                        d.draw_undercurl(left, y, thickness, 1, spec.scale_factor, &dc);
                    });
                }
            }
            if (!cached)
                flush();
        };

        for (size_t i = 0; i < n;) {
            Run run;
            i = next_run(cells, n, i, column_width, run);
            int const xl = run.left, xr = run.right, y = run.y;

            switch (style.underline) {
            case VTD_UNDERLINE_SINGLE:
                line(xl, y + position, xr - 1, y + position + thickness - 1, dc);
                break;
            case VTD_UNDERLINE_DOUBLE:
                line(xl, y + double_position,
                     xr - 1, y + double_position + thickness - 1, dc);
                line(xl, y + double_position + 2 * thickness,
                     xr - 1, y + double_position + 3 * thickness - 1, dc);
                break;
            case VTD_UNDERLINE_CURLY:
                curl(xl, y + undercurl_position, run.columns);
                break;
            case VTD_UNDERLINE_DOTTED:
                for (int j = 0; j < run.columns; j++) {
                    for (int k = 0; k < column_width - thickness; k += 2 * thickness) {
                        line(xl + j * column_width + k,
                             y + position,
                             xl + j * column_width + k + thickness - 1,
                             y + position + thickness - 1, dc);
                    }
                }
                break;
            case VTD_UNDERLINE_DASHED:
                for (int j = 0; j < run.columns; j++) {
                    /* left quarter */
                    line(xl + j * column_width,
                         y + position,
                         xl + j * column_width + std::max(column_width / 4, 1) - 1,
                         y + position + thickness - 1, dc);
                    /* right quarter */
                    line(xl + j * column_width + std::max(column_width * 3 / 4, 1) - 1,
                         y + position,
                         xl + (j + 1) * column_width - 1,
                         y + position + thickness - 1, dc);
                }
                break;
            default:
                break;
            }
            if (style.strikethrough) {
                line(xl, y + metrics.strikethrough_position,
                     xr - 1, y + metrics.strikethrough_position +
                     metrics.strikethrough_thickness - 1, fg);
            }
            if (style.overline)
                line(xl, y + top, xr - 1, y + top + thickness - 1, fg);
            if (style.boxed) {
                direct([&] { d.draw_rectangle(xl, y, xr - xl, row_height, &fg); });
            }
        }
    }

    requests.clear();
    for (size_t i = 0; i < n; i++) {
        auto const &cell = cells[i];
        if (cell.n_chars == 0 || !cell.chars || cell.chars[0] == 0)
            continue;

        vteunistr c = sanitize(cell.chars[0]);
        for (uint32_t k = 1; k < cell.n_chars; k++) {
            if (cell.chars[k] != 0)
                c = _vte_unistr_append_unichar(c, sanitize(cell.chars[k]));
        }

        Request request{};
        request.c = c;
        request.x = int16_t(cell.x);
        request.y = int16_t(cell.y);
        request.columns = int16_t(cell.columns);
        requests.push_back(request);
    }

    uint32_t attr = 0;
    if (style.bold)
        attr |= VTE_ATTR_BOLD;
    if (style.italic)
        attr |= VTE_ATTR_ITALIC;
    if (cached) {
        draw_text(requests.data(), requests.size(), attr, fg);
        if (batch_depth == 0)
            flush();
    } else {
        d.draw_text(requests.data(), requests.size(), attr, &fg);
    }
}

namespace {

/* Run a drawing call with the lock held, the caller's Cairo state preserved
 * (VTE leaves its source and operator behind) and no exception escaping. */
template<typename F>
void
drawing(VtdContext *ctx, F &&f) noexcept
{
    if (!ctx)
        return;
    try {
        std::lock_guard<std::mutex> guard{s_lock};
        auto d = ctx->ready();
        if (!d)
            return;
        cairo_save(ctx->cr);
        cairo_new_path(ctx->cr);
        /* For what VTE draws as paths: box corners, diagonals and the like. */
        if (ctx->spec.antialias == VTD_ANTIALIAS_NONE)
            cairo_set_antialias(ctx->cr, CAIRO_ANTIALIAS_NONE);
        try {
            f(*d);
        } catch (...) {
            ctx->batch.discard();
        }
        cairo_restore(ctx->cr);
    } catch (...) {
    }
}

/* Coordinates VTE can hold: TextRequest stores them in 16 bits. */
bool
in_range(VtdCell const &c)
{
    return c.x >= INT16_MIN && c.x <= INT16_MAX &&
           c.y >= INT16_MIN && c.y <= INT16_MAX &&
           c.columns >= 1 && c.columns <= 16;
}

} // namespace

extern "C" {

VtdContext *
vtd_context_new(void)
{
    try {
        return new VtdContext{};
    } catch (...) {
        return nullptr;
    }
}

void
vtd_context_free(VtdContext *ctx)
{
    if (!ctx)
        return;
    try {
        std::lock_guard<std::mutex> guard{s_lock};
        ctx->batch.discard();
        delete ctx;
        run_expired_timeouts();
    } catch (...) {
    }
}

const char *
vtd_vte_version(void)
{
    return VTD_VTE_VERSION;
}

bool
vtd_set_font(VtdContext *ctx, const VtdFont *font)
{
    /* The negated comparisons also reject NaN. */
    if (!ctx || !font ||
        !(font->size_px >= 1 && font->size_px <= 1000) ||
        !(font->cell_width_scale > 0) || !std::isfinite(font->cell_width_scale) ||
        !(font->cell_height_scale > 0) || !std::isfinite(font->cell_height_scale))
        return false;

    try {
        std::lock_guard<std::mutex> guard{s_lock};

        FontSpec spec;
        spec.family = font->family && *font->family ? font->family : "monospace";
        spec.size_px = font->size_px;
        /* As update_font_desc(): leave room to embolden. */
        auto const max_weight = 1000 - VTE_FONT_WEIGHT_BOLDENING;
        spec.weight = font->weight > 0 ? std::clamp(font->weight, 100, max_weight) : 400;
        spec.width_scale = std::clamp(font->cell_width_scale, 0.5, 4.0);
        spec.height_scale = std::clamp(font->cell_height_scale, 0.5, 4.0);
        spec.scale_factor = std::clamp(font->scale_factor, 1, 16);
        spec.antialias = font->antialias;
        spec.hint = font->hint;

        /* Build aside, so a failure leaves the context as it was. */
        auto draw = load(spec);
        vtd::CurrentConfig const current{spec.antialias, spec.hint};
        auto const metrics = compute_metrics(*draw);
        draw->set_cairo(ctx->cr);
        ctx->set_drawer(std::move(draw));
        ctx->spec = std::move(spec);
        ctx->metrics = metrics;
        ctx->has_undercurl = false;
        run_expired_timeouts();
        return true;
    } catch (...) {
        return false;
    }
}

void
vtd_get_metrics(const VtdContext *ctx, VtdMetrics *metrics)
{
    if (!metrics)
        return;
    *metrics = ctx ? ctx->metrics : VtdMetrics{};
}

void
vtd_set_target(VtdContext *ctx, cairo_t *cr)
{
    if (!ctx)
        return;
    try {
        std::lock_guard<std::mutex> guard{s_lock};
        if (cr == ctx->cr && !ctx->has_undercurl)
            return;
        if (cr != ctx->cr) {
            ctx->flush();
            ctx->batch_depth = 0;
            ctx->batch_clips.clear();
            ctx->clip_changed();
        }
        /* Clips belong to the target they were pushed on. */
        for (; ctx->clips > 0 && cr != ctx->cr; ctx->clips--)
            cairo_restore(ctx->cr);
        ctx->set_target(cr);
    } catch (...) {
    }
}

void
vtd_push_clip(VtdContext *ctx, int x, int y, int width, int height)
{
    if (!ctx)
        return;
    try {
        std::lock_guard<std::mutex> guard{s_lock};
        if (!ctx->cr)
            return;
        vtd::Box box{x, y, x + std::max(width, 0), y + std::max(height, 0)};
        if (ctx->batch_depth && ctx->prepare_cache()) {
            if (!ctx->batch_clips.empty())
                box = ctx->batch_clips.back().intersect(box);
            ctx->batch_clips.push_back(box);
            ctx->clip_changed();
            return;
        }
        ctx->materialize_clips();
        /* Not through DrawingCairo: clipping must work before set_font. */
        ctx->clip(box);
        ctx->clips++;
    } catch (...) {
    }
}

void
vtd_pop_clip(VtdContext *ctx)
{
    if (!ctx)
        return;
    try {
        std::lock_guard<std::mutex> guard{s_lock};
        if (ctx->cr && !ctx->batch_clips.empty()) {
            ctx->batch_clips.pop_back();
            ctx->clip_changed();
            return;
        }
        if (!ctx->cr || ctx->clips == 0)
            return;
        ctx->flush();
        cairo_restore(ctx->cr);
        ctx->clips--;
    } catch (...) {
    }
}

void
vtd_clear(VtdContext *ctx, int x, int y, int width, int height, VtdColor color, double alpha)
{
    if (width <= 0 || height <= 0)
        return;
    drawing(ctx, [&](DrawingCairo &d) {
        auto const c = rgb(color);
        if (ctx->batch_depth && ctx->prepare_cache())
            ctx->rect(x, y, width, height, c, alpha, CAIRO_OPERATOR_SOURCE);
        else
            d.clear(x, y, width, height, &c, alpha);
    });
}

void
vtd_fill_rect(VtdContext *ctx, int x, int y, int width, int height, VtdColor color, double alpha)
{
    if (width <= 0 || height <= 0)
        return;
    drawing(ctx, [&](DrawingCairo &d) {
        auto const c = rgb(color);
        if (ctx->batch_depth && ctx->prepare_cache())
            ctx->rect(x, y, width, height, c, alpha);
        else
            d.fill_rectangle(x, y, width, height, &c, alpha);
    });
}

void
vtd_stroke_rect(VtdContext *ctx, int x, int y, int width, int height, VtdColor color)
{
    if (width <= 0 || height <= 0)
        return;
    drawing(ctx, [&](DrawingCairo &d) {
        auto const c = rgb(color);
        ctx->direct([&] { d.draw_rectangle(x, y, width, height, &c); });
    });
}

void
vtd_begin_batch(VtdContext *ctx)
{
    if (ctx && ctx->cr)
        ctx->batch_depth++;
}

void
vtd_end_batch(VtdContext *ctx)
{
    if (!ctx || ctx->batch_depth == 0 || --ctx->batch_depth)
        return;
    try {
        std::lock_guard<std::mutex> guard{s_lock};
        ctx->materialize_clips();
    } catch (...) {
        ctx->batch.discard();
    }
}

void
vtd_set_caching(VtdContext *ctx, bool caching)
{
    if (!ctx)
        return;
    try {
        std::lock_guard<std::mutex> guard{s_lock};
        if (ctx->cr)
            ctx->materialize_clips();
        ctx->caching = caching;
    } catch (...) {
    }
}

void
vtd_draw_cells(VtdContext *ctx, const VtdCell *cells, size_t n_cells, const VtdStyle *style)
{
    if (!cells || !style || n_cells == 0)
        return;
    drawing(ctx, [&](DrawingCairo &) {
        /* Characters are looked up as they are first drawn. */
        vtd::CurrentConfig const current{ctx->spec.antialias, ctx->spec.hint};
        if (std::all_of(cells, cells + n_cells, in_range)) {
            ctx->draw_cells(cells, n_cells, *style);
        } else {
            std::vector<VtdCell> kept;
            std::copy_if(cells, cells + n_cells, std::back_inserter(kept), in_range);
            if (!kept.empty())
                ctx->draw_cells(kept.data(), kept.size(), *style);
        }
    });
}

} // extern "C"
