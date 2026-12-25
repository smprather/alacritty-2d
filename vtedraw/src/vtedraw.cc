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
#include "drawing-cairo.hh"
#include "fonts-pangocairo.hh"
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

} // namespace

struct VtdContext {
    std::unique_ptr<DrawingCairo> draw{};
    FontSpec spec{};
    VtdMetrics metrics{};
    cairo_t *cr{nullptr};
    int clips{0};
    std::vector<Request> requests{};

    /* The surface VTE's cached undercurl was made for. The cache lives on that
     * surface's server, so it must not outlive a move to another one. */
    bool has_undercurl{false};
    cairo_surface_type_t surface_type{};
    cairo_device_t *device{nullptr};

    ~VtdContext() { cairo_device_destroy(device); }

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
                draw.reset();
                has_undercurl = false;
                draw = load(spec);
            }
        }
        if (draw)
            draw->set_cairo(target);
    }

    void draw_cells(VtdCell const *cells, size_t n, VtdStyle const &style);
};

void
VtdContext::draw_cells(VtdCell const *cells, size_t n, VtdStyle const &style)
{
    auto &d = *draw;
    int const column_width = metrics.cell_width;
    int const row_height = metrics.cell_height;
    auto const fg = rgb(style.fg);
    auto const bg = rgb(style.bg);
    auto const dc = rgb(style.deco);

    if (style.draw_bg) {
        for (size_t i = 0; i < n;) {
            Run run;
            i = next_run(cells, n, i, column_width, run);
            d.fill_rectangle(run.left, run.y, run.right - run.left, row_height,
                             &bg, style.bg_alpha);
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
            d.draw_line(x, y, xp, yp, VTE_LINE_WIDTH, &color);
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
                note_undercurl();
                d.draw_undercurl(xl, y + undercurl_position, thickness, run.columns,
                                 spec.scale_factor, &dc);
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
            if (style.boxed)
                d.draw_rectangle(xl, y, xr - xl, row_height, &fg);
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
    d.draw_text(requests.data(), requests.size(), attr, &fg);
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
        try {
            f(*d);
        } catch (...) {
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
        auto const metrics = compute_metrics(*draw);
        draw->set_cairo(ctx->cr);
        ctx->draw = std::move(draw);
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
        /* Not through DrawingCairo: clipping must work before set_font. */
        cairo_save(ctx->cr);
        cairo_new_path(ctx->cr);
        cairo_rectangle(ctx->cr, x, y, std::max(width, 0), std::max(height, 0));
        cairo_clip(ctx->cr);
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
        if (!ctx->cr || ctx->clips == 0)
            return;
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
        d.draw_rectangle(x, y, width, height, &c);
    });
}

void
vtd_draw_cells(VtdContext *ctx, const VtdCell *cells, size_t n_cells, const VtdStyle *style)
{
    if (!cells || !style || n_cells == 0)
        return;
    drawing(ctx, [&](DrawingCairo &) {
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
