/* vtedraw: VTE's cell drawing layer behind a C interface, with no GTK widget.
 *
 * Coordinates are integer pixels from the target's top-left corner. (x, y) of
 * a cell is the cell's top-left corner, not the baseline. Colours are 16 bits
 * per channel, not premultiplied. A context belongs to one thread.
 *
 * This header is the contract between VTE's code and the terminal. Changing
 * the VTE sources underneath must not change it. */
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include <cairo.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct VtdContext VtdContext;

typedef struct {
    uint16_t red, green, blue;
} VtdColor;

/* One displayed cell: a character plus any combining marks. */
typedef struct {
    const uint32_t *chars; /* Unicode scalar values, base character first */
    uint32_t n_chars;      /* 0 draws only the background and decorations */
    int32_t x, y;
    int32_t columns;       /* 1, or 2 for a wide character */
} VtdCell;

/* VtdStyle.underline */
enum {
    VTD_UNDERLINE_NONE = 0,
    VTD_UNDERLINE_SINGLE = 1,
    VTD_UNDERLINE_DOUBLE = 2,
    VTD_UNDERLINE_CURLY = 3,
    VTD_UNDERLINE_DOTTED = 4,
    VTD_UNDERLINE_DASHED = 5,
};

/* Everything the cells of one run share. */
typedef struct {
    VtdColor fg, bg, deco; /* deco colours the underline only */
    double bg_alpha;       /* used when draw_bg is set */
    bool draw_bg;
    bool bold, italic;
    bool strikethrough, overline, boxed;
    uint8_t underline;     /* VTD_UNDERLINE_* */
} VtdStyle;

typedef enum { VTD_ANTIALIAS_DEFAULT, VTD_ANTIALIAS_NONE, VTD_ANTIALIAS_GRAY, VTD_ANTIALIAS_SUBPIXEL } VtdAntialias;
typedef enum { VTD_HINT_DEFAULT, VTD_HINT_NONE, VTD_HINT_SLIGHT, VTD_HINT_MEDIUM, VTD_HINT_FULL } VtdHint;

typedef struct {
    const char *family;       /* fontconfig family; NULL means "monospace" */
    double size_px;           /* pixels per em, after any display scaling */
    int weight;               /* Pango/CSS weight; 0 means normal (400) */
    double cell_width_scale;  /* 1.0 is the font's own cell */
    double cell_height_scale;
    int scale_factor;         /* integer UI scale, for line widths; usually 1 */
    VtdAntialias antialias;   /* DEFAULT follows fontconfig */
    VtdHint hint;             /* DEFAULT follows fontconfig */
} VtdFont;

typedef struct {
    int cell_width, cell_height;
    int ascent, descent;            /* of the normal font, without spacing */
    int overflow_top, overflow_bottom; /* pixels a row may paint into its neighbours */
    int underline_position, underline_thickness;
    int strikethrough_position, strikethrough_thickness;
} VtdMetrics;

/* Returns NULL on failure. */
VtdContext *vtd_context_new(void);
void vtd_context_free(VtdContext *ctx);

/* The commit or version of the VTE sources this library was built from. */
const char *vtd_vte_version(void);

/* Load the four faces and compute metrics. False (context unchanged) on error. */
bool vtd_set_font(VtdContext *ctx, const VtdFont *font);
void vtd_get_metrics(const VtdContext *ctx, VtdMetrics *metrics);

/* All drawing goes to `cr`, which the caller owns and keeps alive until it is
 * replaced. NULL detaches. Works with any Cairo surface; Xlib surfaces must
 * keep glyphs in the server's XRender glyph cache, never upload them as images. */
void vtd_set_target(VtdContext *ctx, cairo_t *cr);

/* Clips nest; every push needs a pop. */
void vtd_push_clip(VtdContext *ctx, int x, int y, int width, int height);
void vtd_pop_clip(VtdContext *ctx);

/* SOURCE operator: replaces what is there, alpha included. */
void vtd_clear(VtdContext *ctx, int x, int y, int width, int height, VtdColor color, double alpha);
/* OVER operator. */
void vtd_fill_rect(VtdContext *ctx, int x, int y, int width, int height, VtdColor color, double alpha);
/* A one-line outline drawn inside the rectangle. */
void vtd_stroke_rect(VtdContext *ctx, int x, int y, int width, int height, VtdColor color);

/* Background, then decorations, then text, exactly as VTE's
 * Terminal::draw_cells does it. Cells are in one row or several. */
void vtd_draw_cells(VtdContext *ctx, const VtdCell *cells, size_t n_cells, const VtdStyle *style);

/* Between these, drawing calls are collected and sent grouped by colour and
 * font, with the pixels they would have drawn one by one. Nothing reaches the
 * target before the last end or a target change, so the caller must not draw
 * on it or read it in between. Clips pushed inside don't send anything yet.
 * They nest. */
void vtd_begin_batch(VtdContext *ctx);
void vtd_end_batch(VtdContext *ctx);

/* On by default: VTE's box drawing and similar graphics are rasterised once and
 * then reused. Off draws everything as VTE does, for comparison. */
void vtd_set_caching(VtdContext *ctx, bool caching);

#ifdef __cplusplus
}
#endif
