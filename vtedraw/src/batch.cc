#include "batch.hh"

#include <algorithm>
#include <cmath>
#include <iterator>

namespace vtd {

namespace {

constexpr int BIN_W = 32, BIN_H = 16;
/* Positions further out share the edge bins, which only costs time. */
constexpr int BINS_X = 256, BINS_Y = 512;
/* A glyph request composites a mask of its whole bounding box, so joining
 * far-apart glyphs costs the server more than another request would. */
constexpr int64_t MAX_WASTE = 600; /* pixels */
constexpr size_t MAX_GLYPHS = 4096;

size_t
mix(size_t h, uint64_t v)
{
    return (h ^ v) * 0x100000001b3ull;
}

int64_t
area(Box const &b)
{
    return int64_t(b.x1 - b.x0) * (b.y1 - b.y0);
}

Box
unite(Box const &a, Box const &b)
{
    return {std::min(a.x0, b.x0), std::min(a.y0, b.y0),
            std::max(a.x1, b.x1), std::max(a.y1, b.y1)};
}

bool
intersect(Box const &a, Box const &b)
{
    return a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1;
}

/* Call f with the index of every bin `box` touches. */
template<typename F>
void
for_bins(Box const &box, F &&f)
{
    auto const bin = [](int v, int size, int n) { return std::clamp(v / size, 0, n - 1); };
    int const x0 = bin(box.x0, BIN_W, BINS_X), x1 = bin(box.x1 - 1, BIN_W, BINS_X);
    int const y1 = bin(box.y1 - 1, BIN_H, BINS_Y);
    for (int by = bin(box.y0, BIN_H, BINS_Y); by <= y1; by++) {
        for (int bx = x0; bx <= x1; bx++)
            f(size_t(by) * BINS_X + bx);
    }
}

void
set_source(cairo_t *cr, Paint const &paint)
{
    cairo_set_operator(cr, paint.op);
    cairo_set_source_rgba(cr, paint.color.red / 65535., paint.color.green / 65535.,
                          paint.color.blue / 65535., paint.alpha);
}

uint64_t
pack(VtdColor const &c)
{
    return uint64_t(c.red) << 32 | uint64_t(c.green) << 16 | c.blue;
}

} // namespace

size_t
Batch::KeyHash::operator()(Key const &k) const
{
    return mix(mix(mix(mix(0xcbf29ce484222325ull, uintptr_t(k.font)), k.color),
                   uint64_t(k.alpha * 65535)), uint64_t(k.op));
}

bool
Batch::conflicts(Box const &box, int group, uint32_t join, bool may_overlap) const
{
    bool found = false;
    for_bins(box, [&](size_t id) {
        if (found || id >= m_bins.size() || m_bins[id].newest < group)
            return;
        for (auto const &e : m_bins[id].entries) {
            if (e.group < group || !intersect(e.box, box))
                continue;
            if (e.group > group || (!may_overlap && !(join && e.join == join))) {
                found = true;
                break;
            }
        }
    });
    return found;
}

void
Batch::cover(Box const &box, int group, uint32_t join)
{
    for_bins(box, [&](size_t id) {
        if (id >= m_bins.size())
            m_bins.resize((id / BINS_X + 1) * BINS_X);
        auto &bin = m_bins[id];
        if (bin.entries.empty())
            m_touched.push_back(uint32_t(id));
        bin.newest = std::max(bin.newest, group);
        bin.entries.push_back({box, group, join});
    });
}

Batch::Group &
Batch::append(Kind kind)
{
    if (size_t(m_used) == m_groups.size())
        m_groups.emplace_back();
    auto &g = m_groups[m_used++];
    g.kind = kind;
    g.font = nullptr;
    g.surface = nullptr;
    g.clip.reset();
    g.rects.clear();
    g.glyphs.clear();
    return g;
}

Batch::Group &
Batch::group_for(Kind kind, Key const &key, Paint const &paint, Box const &ink, uint32_t join)
{
    /* The union of rectangles is one blend, which only matters if a second
     * blend would have changed the result. */
    bool const may_overlap = kind == Kind::Rects &&
        (paint.op == CAIRO_OPERATOR_SOURCE || paint.alpha >= 1);
    bool added = false;
    if (!m_last || !(m_last->first == key)) {
        auto const [slot, is_new] = m_latest.try_emplace(key, Recent{-1, -1});
        m_last = &*slot;
        added = is_new;
    }
    auto &recent = m_last->second;
    auto const usable = [&](int i) {
        if (i < 0)
            return false;
        auto const &g = m_groups[i];
        bool const wasteful = kind == Kind::Glyphs &&
            (g.glyphs.size() >= MAX_GLYPHS ||
             area(unite(g.bounds, ink)) - area(g.bounds) - area(ink) > MAX_WASTE);
        return !wasteful && !conflicts(ink, i, join, may_overlap);
    };
    /* The one before the latest too: neighbours that overlap, like letters
     * with wide accents, then alternate between two requests. */
    int index = -1;
    if (!added) {
        if (usable(recent.previous))
            index = recent.previous;
        else if (usable(recent.latest))
            index = recent.latest;
    }
    if (index < 0) {
        index = m_used;
        recent = {index, recent.latest};
        auto &g = append(kind);
        g.paint = paint;
        g.bounds = ink;
        if (key.font)
            g.font = cairo_scaled_font_reference(key.font);
    }
    auto &g = m_groups[index];
    g.bounds = unite(g.bounds, ink);
    cover(ink, index, join);
    return g;
}

void
Batch::glyphs(cairo_scaled_font_t *font, Paint const &paint,
              cairo_glyph_t const *glyphs, int n, Box const &ink, uint32_t join)
{
    if (n <= 0 || ink.empty())
        return;
    if (cuts(ink)) {
        /* A request of its own: Cairo cuts glyphs at the extents of their run
         * when the clip cuts into those. */
        int const index = m_used;
        auto &g = append(Kind::Glyphs);
        g.paint = paint;
        g.bounds = ink;
        g.clip = m_clip;
        g.font = cairo_scaled_font_reference(font);
        g.glyphs.insert(g.glyphs.end(), glyphs, glyphs + n);
        cover(ink, index, 0);
        return;
    }
    Key const key{font, pack(paint.color), paint.alpha, int(paint.op)};
    auto &g = group_for(Kind::Glyphs, key, paint, ink, join);
    g.glyphs.insert(g.glyphs.end(), glyphs, glyphs + n);
}

void
Batch::rect(Paint const &paint, Box const &unclipped)
{
    /* Whole pixels, so clipping a rectangle is just making it smaller. */
    Box const box = m_clip ? m_clip->intersect(unclipped) : unclipped;
    if (box.empty())
        return;
    Key const key{nullptr, pack(paint.color), paint.alpha, int(paint.op)};
    auto &g = group_for(Kind::Rects, key, paint, box, 0);
    g.rects.push_back({box.x0, box.y0, box.x1 - box.x0, box.y1 - box.y0});
}

void
Batch::image(cairo_surface_t *image, int x, int y, Box const &ink)
{
    int const index = m_used;
    auto &g = append(Kind::Image);
    g.surface = cairo_surface_reference(image);
    g.x = x;
    g.y = y;
    g.bounds = ink;
    if (cuts(ink))
        g.clip = m_clip;
    cover(ink, index, 0);
}

void
Batch::flush(cairo_t *cr)
{
    if (m_used && cr) {
        cairo_save(cr);
        for (int i = 0; i < m_used; i++) {
            auto &g = m_groups[i];
            if (g.clip) {
                cairo_save(cr);
                cairo_new_path(cr);
                cairo_rectangle(cr, g.clip->x0, g.clip->y0,
                                g.clip->x1 - g.clip->x0, g.clip->y1 - g.clip->y0);
                cairo_clip(cr);
            }
            cairo_new_path(cr);
            switch (g.kind) {
            case Kind::Rects:
                set_source(cr, g.paint);
                for (auto const &r : g.rects)
                    cairo_rectangle(cr, r.x, r.y, r.width, r.height);
                cairo_fill(cr);
                break;
            case Kind::Glyphs:
                set_source(cr, g.paint);
                cairo_set_scaled_font(cr, g.font);
                cairo_show_glyphs(cr, g.glyphs.data(), int(g.glyphs.size()));
                break;
            case Kind::Image:
                cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
                cairo_set_source_surface(cr, g.surface, g.x, g.y);
                cairo_rectangle(cr, g.bounds.x0, g.bounds.y0,
                                g.bounds.x1 - g.bounds.x0, g.bounds.y1 - g.bounds.y0);
                cairo_fill(cr);
                break;
            }
            if (g.clip)
                cairo_restore(cr);
        }
        cairo_restore(cr);
    }
    discard();
}

void
Batch::discard()
{
    for (int i = 0; i < m_used; i++) {
        auto &g = m_groups[i];
        if (g.font)
            cairo_scaled_font_destroy(g.font);
        if (g.surface)
            cairo_surface_destroy(g.surface);
    }
    m_used = 0;
    m_latest.clear();
    m_last = nullptr;
    for (auto const id : m_touched) {
        m_bins[id].newest = -1;
        m_bins[id].entries.clear();
    }
    m_touched.clear();
}

/* Shapes */

namespace {

constexpr VtdColor WHITE{0xffff, 0xffff, 0xffff};

cairo_user_data_key_t s_masks_key;
cairo_user_data_key_t s_reach_key;

using Masks = std::vector<cairo_surface_t *>;

void
destroy_masks(void *data)
{
    auto masks = static_cast<Masks *>(data);
    for (auto mask : *masks)
        cairo_surface_destroy(mask);
    delete masks;
}

/* Cairo guesses from the font's extents where a run of glyphs can reach. By
 * default that is one unit, and 1.15.12 (EL8's) then draws nothing. */
cairo_status_t
init_shapes(cairo_scaled_font_t *font, cairo_t *, cairo_font_extents_t *extents)
{
    auto const reach = double(reinterpret_cast<intptr_t>(
        cairo_font_face_get_user_data(cairo_scaled_font_get_font_face(font), &s_reach_key)));
    *extents = {reach, reach, 2 * reach, reach, 0};
    return CAIRO_STATUS_SUCCESS;
}

/* Called by Cairo once per glyph, and again if it evicted it. The mask's
 * device offset places it relative to the cell's corner. */
cairo_status_t
render_shape(cairo_scaled_font_t *font, unsigned long glyph, cairo_t *cr,
             cairo_text_extents_t *)
{
    auto const masks = static_cast<Masks *>(
        cairo_font_face_get_user_data(cairo_scaled_font_get_font_face(font), &s_masks_key));
    if (!masks || glyph >= masks->size())
        return CAIRO_STATUS_USER_FONT_ERROR;
    cairo_mask_surface(cr, (*masks)[glyph], 0, 0);
    return cairo_status(cr);
}

/* Coverage of an image drawn by a painter, one byte a pixel. */
struct Coverage {
    int width, height;
    std::vector<uint8_t> a;
    bool pure{true}; /* drawn in the source colour only */
    uint8_t at(int x, int y) const { return a[size_t(y) * width + x]; }
};

Coverage
render(int width, int height, cairo_antialias_t antialias, Painter const &paint, int x, int y,
       double alpha = 1)
{
    auto surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, width, height);
    auto cr = cairo_create(surface);
    cairo_set_antialias(cr, antialias);
    cairo_set_source_rgba(cr, 1, 1, 1, alpha);
    paint(cr, x, y, WHITE);
    cairo_destroy(cr);
    cairo_surface_flush(surface);

    Coverage c{width, height, std::vector<uint8_t>(size_t(width) * height)};
    auto const data = cairo_image_surface_get_data(surface);
    auto const stride = cairo_image_surface_get_stride(surface);
    for (int row = 0; data && row < height; row++) {
        auto const pixels = reinterpret_cast<uint32_t const *>(data + size_t(row) * stride);
        for (int col = 0; col < width; col++) {
            uint32_t const a = pixels[col] >> 24;
            c.a[size_t(row) * width + col] = uint8_t(a);
            c.pure &= pixels[col] == a * 0x01010101u;
        }
    }
    cairo_surface_destroy(surface);
    return c;
}

/* The same as the server rasterises it, which for slopes and curves is not
 * what Cairo does in an image. */
bool
render_on_server(cairo_t *target, Coverage &c, Painter const &paint, int x, int y)
{
    auto surface = cairo_surface_create_similar(cairo_get_target(target), CAIRO_CONTENT_ALPHA,
                                                c.width, c.height);
    auto cr = cairo_create(surface);
    cairo_set_antialias(cr, cairo_get_antialias(target));
    cairo_set_source_rgba(cr, 1, 1, 1, 1);
    paint(cr, x, y, WHITE);
    cairo_destroy(cr);

    auto image = cairo_surface_map_to_image(surface, nullptr);
    bool const ok = cairo_surface_status(image) == CAIRO_STATUS_SUCCESS &&
                    cairo_image_surface_get_format(image) == CAIRO_FORMAT_A8;
    if (ok) {
        cairo_surface_flush(image);
        auto const data = cairo_image_surface_get_data(image);
        auto const stride = cairo_image_surface_get_stride(image);
        for (int row = 0; row < c.height; row++)
            std::copy_n(data + size_t(row) * stride, c.width, &c.a[size_t(row) * c.width]);
    }
    cairo_surface_unmap_image(surface, image);
    cairo_surface_destroy(surface);
    return ok;
}

bool
server_surface(cairo_t *cr)
{
    auto const type = cairo_surface_get_type(cairo_get_target(cr));
    return type == CAIRO_SURFACE_TYPE_XCB || type == CAIRO_SURFACE_TYPE_XLIB;
}

/* A shape painted in one go, in the caller's source, has at half the alpha half
 * the coverage everywhere. Overlapping or abutting parts blend twice and do
 * not, and a mask of them would round differently than drawing them does. */
bool
single_operation(Coverage const &c, cairo_antialias_t antialias, Painter const &paint,
                 int x, int y)
{
    auto const half = render(c.width, c.height, antialias, paint, x, y, 0.5);
    for (size_t i = 0; i < c.a.size(); i++) {
        if (c.a[i] != 0 && c.a[i] != 255 && std::abs(2 * half.a[i] - c.a[i]) > 1)
            return false;
    }
    return true;
}

cairo_surface_t *
mask_of(Coverage const &c, Box const &ink, int ox, int oy)
{
    auto mask = cairo_image_surface_create(CAIRO_FORMAT_A8, ink.x1 - ink.x0, ink.y1 - ink.y0);
    auto const data = cairo_image_surface_get_data(mask);
    auto const stride = cairo_image_surface_get_stride(mask);
    if (!data) {
        cairo_surface_destroy(mask);
        return nullptr;
    }
    for (int row = ink.y0; row < ink.y1; row++) {
        std::copy_n(&c.a[size_t(row) * c.width + ink.x0], ink.x1 - ink.x0,
                    data + size_t(row - ink.y0) * stride);
    }
    cairo_surface_mark_dirty(mask);
    cairo_surface_set_device_offset(mask, ox - ink.x0, oy - ink.y0);
    return mask;
}

/* Whether the server gets the same pixels from the mask as from the painter,
 * over a few colours: Cairo does not send every shape the way it renders it into
 * a mask, and blending twice can round differently for only some of them. */
bool
same_on_server(cairo_t *target, Coverage const &c, cairo_surface_t *mask, Painter const &paint,
               int x, int y)
{
    /* Background and foreground, as 0xRRGGBB. */
    static constexpr uint32_t COLOURS[][2] = {
        {0x1c96ba, 0xd44f2b}, {0x000000, 0xffffff}, {0xffffff, 0x000000},
        {0x103050, 0x20c040}, {0x103050, 0xeeddcc}, {0xe63366, 0x4db3e6},
    };
    int const n = int(std::size(COLOURS));
    auto surface = cairo_surface_create_similar(cairo_get_target(target), CAIRO_CONTENT_COLOR,
                                                2 * c.width, n * c.height);
    auto cr = cairo_create(surface);
    cairo_set_antialias(cr, cairo_get_antialias(target));
    auto const source = [cr](uint32_t rgb) {
        cairo_set_source_rgb(cr, (rgb >> 16) / 255., ((rgb >> 8) & 255) / 255.,
                             (rgb & 255) / 255.);
    };
    for (int i = 0; i < n; i++) {
        source(COLOURS[i][0]);
        cairo_rectangle(cr, 0, i * c.height, 2 * c.width, c.height);
        cairo_fill(cr);
        auto const rgb = COLOURS[i][1];
        VtdColor const fg{uint16_t((rgb >> 16) * 0x101), uint16_t(((rgb >> 8) & 255) * 0x101),
                          uint16_t((rgb & 255) * 0x101)};
        source(rgb);
        paint(cr, x, i * c.height + y, fg);
        source(COLOURS[i][1]);
        cairo_mask_surface(cr, mask, c.width + x, i * c.height + y);
    }
    cairo_destroy(cr);

    auto image = cairo_surface_map_to_image(surface, nullptr);
    bool same = cairo_surface_status(image) == CAIRO_STATUS_SUCCESS;
    if (same) {
        cairo_surface_flush(image);
        auto const data = cairo_image_surface_get_data(image);
        auto const stride = cairo_image_surface_get_stride(image);
        for (int row = 0; same && row < n * c.height; row++) {
            auto const p = reinterpret_cast<uint32_t const *>(data + size_t(row) * stride);
            for (int col = 0; col < c.width; col++)
                same &= (p[col] & 0xffffff) == (p[c.width + col] & 0xffffff);
        }
    }
    cairo_surface_unmap_image(surface, image);
    cairo_surface_destroy(surface);
    return same;
}

/* The alpha a shade paints with, if that is all `c` holds besides full and no
 * coverage: the painter's own alpha, whatever the source's, and never an
 * antialiased edge. Zero otherwise. */
double
shade_of(Coverage const &c, cairo_antialias_t antialias, Painter const &paint, int x, int y)
{
    uint8_t shade = 0;
    for (auto const a : c.a) {
        if (a == 0 || a == 255 || a == shade)
            continue;
        if (shade)
            return 0;
        shade = a;
    }
    double const alpha = shade == 63 || shade == 64     ? 0.25
                         : shade == 127 || shade == 128 ? 0.5
                         : shade == 191 || shade == 192 ? 0.75
                                                        : 0;
    if (alpha == 0)
        return 0;
    auto const half = render(c.width, c.height, antialias, paint, x, y, 0.5);
    for (size_t i = 0; i < c.a.size(); i++) {
        if (c.a[i] == shade && half.a[i] != shade)
            return 0;
    }
    return alpha;
}

/* The coverage as a few rectangles, if it is that simple. */
bool
to_rects(Coverage const &c, double shade, Box const &ink, int ox, int oy,
         std::vector<Shape::Fill> &fills)
{
    constexpr size_t LIMIT = 24;
    std::vector<uint8_t> left = c.a;
    for (int y = ink.y0; y < ink.y1; y++) {
        for (int x = ink.x0; x < ink.x1; x++) {
            uint8_t const a = left[size_t(y) * c.width + x];
            if (!a)
                continue;
            double const alpha = a == 255 ? 1 : shade;
            if (alpha == 0 || fills.size() == LIMIT)
                return false;
            int x1 = x + 1;
            while (x1 < ink.x1 && left[size_t(y) * c.width + x1] == a)
                x1++;
            int y1 = y + 1;
            auto const whole = [&](int row) {
                auto const p = &left[size_t(row) * c.width];
                return std::all_of(p + x, p + x1, [a](uint8_t v) { return v == a; });
            };
            while (y1 < ink.y1 && whole(y1))
                y1++;
            for (int row = y; row < y1; row++)
                std::fill_n(&left[size_t(row) * c.width + x], x1 - x, 0);
            fills.push_back({{x - ox, y - oy, x1 - ox, y1 - oy}, alpha});
        }
    }
    return true;
}

Box
bounds(Coverage const &c)
{
    Box b{c.width, c.height, 0, 0};
    for (int y = 0; y < c.height; y++) {
        for (int x = 0; x < c.width; x++) {
            if (c.at(x, y)) {
                b = {std::min(b.x0, x), std::min(b.y0, y),
                     std::max(b.x1, x + 1), std::max(b.y1, y + 1)};
            }
        }
    }
    return b;
}

/* Whether drawing one pixel further right or down gives another picture. */
bool
depends_on_position(Coverage const &c, int dx, int dy, cairo_antialias_t antialias,
                    Painter const &paint, int x, int y)
{
    auto const moved = render(c.width, c.height, antialias, paint, x + dx, y + dy);
    for (int row = 0; row + dy < c.height; row++) {
        for (int col = 0; col + dx < c.width; col++) {
            if (c.at(col, row) != moved.at(col + dx, row + dy))
                return true;
        }
    }
    return false;
}

int
positive_mod(int a, int b)
{
    return ((a % b) + b) % b;
}

/* The least common multiple with 8. Not std::lcm: EL8's gcc-toolset-14
 * (14.2.1) miscompiles it here, at -O2, into a negative number. */
int
with_eight(int size)
{
    int multiple = size;
    while (multiple % 8)
        multiple += size;
    return multiple;
}

} // namespace

size_t
ShapeKeyHash::operator()(ShapeKey const &k) const
{
    size_t h = mix(0xcbf29ce484222325ull, k.what);
    for (int v : {k.columns, k.font_width, k.font_height, k.phase_x, k.phase_y})
        h = mix(h, uint32_t(v));
    return h;
}

size_t
ShapeCache::GlyphKeyHash::operator()(GlyphKey const &k) const
{
    return mix(mix(0xcbf29ce484222325ull, uintptr_t(k.font)), k.glyph);
}

void
ShapeCache::clear()
{
    if (m_font)
        cairo_scaled_font_destroy(m_font);
    m_font = nullptr;
    m_masks = nullptr;
    for (auto &[key, info] : m_glyphs) {
        if (info.image)
            cairo_surface_destroy(info.image);
        cairo_scaled_font_destroy(key.font);
    }
    m_glyphs.clear();
    m_shapes.clear();
    m_patterned.clear();
}

unsigned long
ShapeCache::add_glyph(cairo_surface_t *mask, int reach)
{
    if (!m_font) {
        auto face = cairo_user_font_face_create();
        cairo_user_font_face_set_render_glyph_func(face, render_shape);
        cairo_user_font_face_set_init_func(face, init_shapes);
        cairo_font_face_set_user_data(face, &s_reach_key,
                                      reinterpret_cast<void *>(intptr_t(reach)), nullptr);
        auto masks = new Masks;
        if (cairo_font_face_set_user_data(face, &s_masks_key, masks, destroy_masks) !=
            CAIRO_STATUS_SUCCESS) {
            delete masks;
            masks = nullptr;
        }
        /* One unit a pixel; grey, or Cairo makes 1-bit or colour glyphs. */
        cairo_matrix_t identity;
        cairo_matrix_init_identity(&identity);
        auto options = cairo_font_options_create();
        cairo_font_options_set_antialias(options, CAIRO_ANTIALIAS_GRAY);
        cairo_font_options_set_hint_metrics(options, CAIRO_HINT_METRICS_OFF);
        m_font = cairo_scaled_font_create(face, &identity, &identity, options);
        cairo_font_options_destroy(options);
        cairo_font_face_destroy(face);
        m_masks = masks;
    }
    if (!m_masks) {
        cairo_surface_destroy(mask);
        return 0;
    }
    m_masks->push_back(mask);
    return m_masks->size() - 1;
}

Shape const &
ShapeCache::get(cairo_t *cr, ShapeKey key, int x, int y, int width, int height, int margin,
                Painter const &paint)
{
    /* VTE's fill patterns are anchored at the target's origin, with periods of
     * 4, 8 or the glyph's own size. */
    int const lx = with_eight(width), ly = with_eight(height);
    key.phase_x = key.phase_y = -1;
    auto patterned = m_patterned.find(key);
    if (patterned != m_patterned.end()) {
        if (patterned->second) {
            key.phase_x = positive_mod(x, lx);
            key.phase_y = positive_mod(y, ly);
        }
        auto const found = m_shapes.find(key);
        if (found != m_shapes.end())
            return found->second;
    }

    auto const antialias = cairo_get_antialias(cr);
    int const mx = positive_mod(x, lx), my = positive_mod(y, ly);
    bool is_patterned = patterned != m_patterned.end() && patterned->second;

    /* Room for the margin on the left, keeping the phase. */
    int const ox = (margin / lx + 1) * lx + (is_patterned ? mx : 0);
    int const oy = (margin / ly + 1) * ly + (is_patterned ? my : 0);
    auto c = render(ox + width + margin + 1, oy + height + margin + 1, antialias, paint, ox, oy);

    if (patterned == m_patterned.end()) {
        is_patterned = depends_on_position(c, 1, 0, antialias, paint, ox, oy) ||
                       depends_on_position(c, 0, 1, antialias, paint, ox, oy);
        m_patterned.emplace(key, is_patterned);
        if (is_patterned) {
            /* Again at the right phase. */
            key.phase_x = -1;
            return get(cr, key, x, y, width, height, margin, paint);
        }
    }

    /* VTE draws the undercurl on a surface of its own, always antialiased. */
    if ((key.what & UNDERCURL) && antialias == CAIRO_ANTIALIAS_NONE) {
        for (auto &a : c.a)
            a = a >= 96 ? 255 : 0;
    }

    Shape shape;
    if (c.pure) {
        auto ink = bounds(c);
        if (ink.empty()) {
            shape.kind = Shape::Kind::Rects;
        } else if (to_rects(c, shade_of(c, antialias, paint, ox, oy), ink, ox, oy,
                            shape.fills)) {
            shape.kind = Shape::Kind::Rects;
        } else {
            shape.fills.clear();
            bool const antialiased = std::any_of(c.a.begin(), c.a.end(), [](uint8_t a) {
                return a != 0 && a != 255;
            });
            /* Antialiased edges only reproduce exactly where the server
             * composites both ways, from one operation. */
            bool ok = !antialiased ||
                      (server_surface(cr) &&
                       ((key.what & UNDERCURL) ||
                        single_operation(c, antialias, paint, ox, oy)) &&
                       render_on_server(cr, c, paint, ox, oy));
            if (antialiased && ok)
                ink = bounds(c);
            if (ok && !ink.empty()) {
                if (auto mask = mask_of(c, ink, ox, oy)) {
                    if (antialiased && !same_on_server(cr, c, mask, paint, ox, oy)) {
                        cairo_surface_destroy(mask);
                    } else {
                        /* No shape is further from its cell's corner than this,
                         * in any cell of this font. */
                        shape.glyph = add_glyph(mask, 2 * (width + height + margin));
                        shape.kind = Shape::Kind::Glyph;
                    }
                }
            }
        }
        shape.ink = {ink.x0 - ox, ink.y0 - oy, ink.x1 - ox, ink.y1 - oy};
    }
    return m_shapes.insert_or_assign(key, std::move(shape)).first->second;
}

ShapeCache::Glyph const &
ShapeCache::glyph(cairo_t *cr, cairo_scaled_font_t *font, unsigned long index)
{
    auto const [slot, added] = m_glyphs.try_emplace(GlyphKey{font, index});
    auto &info = slot->second;
    if (!added)
        return info;
    cairo_scaled_font_reference(font);

    cairo_glyph_t const g{index, 0, 0};
    cairo_text_extents_t e{};
    cairo_scaled_font_glyph_extents(font, &g, 1, &e);
    if (!(e.width > 0 && e.height > 0))
        return info;

    /* Subpixel filtering can reach a pixel further than the outline. */
    auto options = cairo_font_options_create();
    cairo_scaled_font_get_font_options(font, options);
    auto const antialias = cairo_font_options_get_antialias(options);
    cairo_font_options_destroy(options);
    int const slack = antialias == CAIRO_ANTIALIAS_GRAY || antialias == CAIRO_ANTIALIAS_NONE
                          ? 0 : 1;
    info.ink = {int(std::floor(e.x_bearing)) - slack, int(std::floor(e.y_bearing)) - slack,
                int(std::ceil(e.x_bearing + e.width)) + slack,
                int(std::ceil(e.y_bearing + e.height)) + slack};

    auto const box = info.ink;
    int const width = box.x1 - box.x0, height = box.y1 - box.y0;
    if (width > 512 || height > 512)
        return info;

    auto const draw = [&](cairo_surface_t *surface) {
        auto c = cairo_create(surface);
        cairo_set_source_rgba(c, 0, 0, 0, 1);
        cairo_set_scaled_font(c, font);
        cairo_glyph_t const at{index, double(-box.x0), double(-box.y0)};
        cairo_show_glyphs(c, &at, 1);
        cairo_destroy(c);
    };

    /* Drawn in black, only a glyph with its own colours has any. */
    auto image = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, width, height);
    draw(image);
    cairo_surface_flush(image);
    auto const data = cairo_image_surface_get_data(image);
    auto const stride = cairo_image_surface_get_stride(image);
    bool colours = false;
    for (int row = 0; data && row < height && !colours; row++) {
        auto const pixels = reinterpret_cast<uint32_t const *>(data + size_t(row) * stride);
        colours = std::any_of(pixels, pixels + width,
                              [](uint32_t p) { return (p & 0xffffff) != 0; });
    }
    cairo_surface_destroy(image);
    if (!colours)
        return info;

    info.image = cairo_surface_create_similar(cairo_get_target(cr), CAIRO_CONTENT_COLOR_ALPHA,
                                              width, height);
    draw(info.image);
    return info;
}

} // namespace vtd
