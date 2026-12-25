/* Fewer X requests for the same pixels: drawing is collected and sent grouped
 * by colour and font, and the graphics VTE draws as paths are kept as
 * rectangles or as glyphs the server holds. */
#pragma once

#include <cstdint>
#include <functional>
#include <optional>
#include <unordered_map>
#include <vector>

#include <cairo.h>

#include "vtedraw.h"

namespace vtd {

struct Box {
    int x0, y0, x1, y1;
    bool empty() const { return x0 >= x1 || y0 >= y1; }
    bool contains(Box const &b) const
    {
        return b.x0 >= x0 && b.y0 >= y0 && b.x1 <= x1 && b.y1 <= y1;
    }
    Box intersect(Box const &b) const
    {
        return {b.x0 > x0 ? b.x0 : x0, b.y0 > y0 ? b.y0 : y0,
                b.x1 < x1 ? b.x1 : x1, b.y1 < y1 ? b.y1 : y1};
    }
};

struct Paint {
    VtdColor color;
    double alpha;
    cairo_operator_t op;
};

/* Pending drawing. Items are reordered only past items they do not overlap, so
 * the result is that of drawing them one by one. */
class Batch {
public:
    ~Batch() { discard(); }

    /* Glyphs with the same non-zero join may share a request though they
     * overlap, which adds their coverage: VTE does that within its runs. */
    void glyphs(cairo_scaled_font_t *font, Paint const &paint,
                cairo_glyph_t const *glyphs, int n, Box const &ink, uint32_t join);
    void rect(Paint const &paint, Box const &box);
    /* `image` painted with its top-left corner at (x, y). */
    void image(cairo_surface_t *image, int x, int y, Box const &ink);

    /* Clip what is added from now on. It is part of the items, so that a
     * change of clip doesn't have to flush. */
    void set_clip(std::optional<Box> const &clip) { m_clip = clip; }

    bool empty() const { return m_used == 0; }
    void flush(cairo_t *cr);
    void discard();
    uint32_t new_join() { return ++m_join; }

private:
    enum class Kind { Rects, Glyphs, Image };

    struct Group {
        Kind kind;
        Paint paint;
        cairo_scaled_font_t *font;
        cairo_surface_t *surface;
        int x, y;
        Box bounds;
        std::optional<Box> clip;
        std::vector<cairo_rectangle_int_t> rects;
        std::vector<cairo_glyph_t> glyphs;
    };

    struct Key {
        cairo_scaled_font_t *font; /* null for rectangles */
        uint64_t color;
        double alpha;
        int op;
        bool operator==(Key const &) const = default;
    };
    struct KeyHash {
        size_t operator()(Key const &k) const;
    };

    struct Entry {
        Box box;
        int group;
        uint32_t join;
    };
    struct Bin {
        int newest{-1};
        std::vector<Entry> entries;
    };

    struct Recent {
        int latest, previous; /* groups of one key, -1 for none */
    };

    Group &group_for(Kind kind, Key const &key, Paint const &paint, Box const &ink,
                     uint32_t join);
    bool conflicts(Box const &box, int group, uint32_t join, bool may_overlap) const;
    void cover(Box const &box, int group, uint32_t join);
    Group &append(Kind kind);
    /* Whether the clip changes how an item with this ink comes out. Cairo
     * drops a clip that contains the ink, and so can we. */
    bool cuts(Box const &ink) const { return m_clip && !m_clip->contains(ink); }

    std::vector<Group> m_groups; /* the first m_used are live; capacity is kept */
    int m_used{0};
    uint32_t m_join{0};
    std::optional<Box> m_clip;
    std::unordered_map<Key, Recent, KeyHash> m_latest;
    std::pair<Key const, Recent> *m_last{nullptr}; /* in m_latest */
    std::vector<Bin> m_bins;
    std::vector<uint32_t> m_touched;
};

/* One of VTE's shapes, ready to draw at any cell. */
struct Shape {
    struct Fill {
        Box box; /* relative to the cell */
        double alpha;
    };
    enum class Kind { Direct, Rects, Glyph } kind{Kind::Direct};
    std::vector<Fill> fills;
    Box ink{};
    unsigned long glyph{0};
};

struct ShapeKey {
    uint32_t what; /* code point, or UNDERCURL | columns */
    int columns, font_width, font_height, phase_x, phase_y;
    bool operator==(ShapeKey const &) const = default;
};

struct ShapeKeyHash {
    size_t operator()(ShapeKey const &k) const;
};

constexpr uint32_t UNDERCURL = 0x80000000u;

/* Draws one shape with the cell's corner at (x, y). The current source is
 * `fg`, which is also passed for VTE to make its own sources from. */
using Painter = std::function<void(cairo_t *cr, int x, int y, VtdColor const &fg)>;

class ShapeCache {
public:
    ~ShapeCache() { clear(); }
    void clear();

    /* The shape for `key`, as it looks at cell corner (x, y) of the target
     * `cr`. `width` and `height` are the cell's, `margin` how far outside it
     * the painter may reach. */
    Shape const &get(cairo_t *cr, ShapeKey key, int x, int y, int width, int height,
                     int margin, Painter const &paint);
    /* The font whose glyphs are the shapes of kind Glyph, at size 1. */
    cairo_scaled_font_t *font() const { return m_font; }

    struct Glyph {
        Box ink{}; /* relative to its origin, rounded outwards */
        /* For a glyph with colours of its own (emoji), which Cairo would send
         * anew every time: a copy kept with the server, at ink's corner. */
        cairo_surface_t *image{nullptr};
    };
    Glyph const &glyph(cairo_t *cr, cairo_scaled_font_t *font, unsigned long index);

private:
    struct GlyphKey {
        cairo_scaled_font_t *font;
        unsigned long glyph;
        bool operator==(GlyphKey const &) const = default;
    };
    struct GlyphKeyHash {
        size_t operator()(GlyphKey const &k) const;
    };

    /* Shapes without a phase are stored at phase -1. */
    std::unordered_map<ShapeKey, Shape, ShapeKeyHash> m_shapes;
    std::unordered_map<ShapeKey, bool, ShapeKeyHash> m_patterned;
    std::unordered_map<GlyphKey, Glyph, GlyphKeyHash> m_glyphs;
    cairo_scaled_font_t *m_font{nullptr};
    std::vector<cairo_surface_t *> *m_masks{nullptr}; /* owned by the font face */

    unsigned long add_glyph(cairo_surface_t *mask, int reach);
};

} // namespace vtd
