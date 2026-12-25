#include "fontmap.hh"

#include <map>
#include <string>
#include <utility>

#include <fontconfig/fontconfig.h>
#include <pango/pangofc-fontmap.h>

namespace vtd {

namespace {

std::string
assign(char const *name, char const *type, char const *value)
{
    return std::string{"<edit name=\""} + name + "\" mode=\"assign\"><" + type + ">" + value +
           "</" + type + "></edit>";
}

/* Rules for target="font" come last of all, so nothing can undo them. */
std::string
rules(VtdAntialias antialias, VtdHint hint)
{
    std::string edits;
    if (antialias != VTD_ANTIALIAS_DEFAULT) {
        edits += assign("antialias", "bool",
                        antialias == VTD_ANTIALIAS_NONE ? "false" : "true");
    }
    if (antialias == VTD_ANTIALIAS_GRAY)
        edits += assign("rgba", "const", "none");
    if (hint != VTD_HINT_DEFAULT) {
        char const *const style = hint == VTD_HINT_NONE     ? "hintnone"
                                  : hint == VTD_HINT_SLIGHT ? "hintslight"
                                  : hint == VTD_HINT_MEDIUM ? "hintmedium"
                                                            : "hintfull";
        edits += assign("hinting", "bool", hint == VTD_HINT_NONE ? "false" : "true");
        edits += assign("hintstyle", "const", style);
    }

    std::string const match = "<match target=\"font\">";
    std::string xml = "<fontconfig>" + match + edits + "</match>";
    if (antialias == VTD_ANTIALIAS_SUBPIXEL) {
        /* fontconfig's subpixel order, or rgb where it has none. "all" also
         * holds when the property is missing. */
        for (char const *unset : {"unknown", "none"}) {
            xml += match + "<test qual=\"all\" name=\"rgba\"><const>" + unset +
                   "</const></test>" + assign("rgba", "const", "rgb") + "</match>";
        }
    }
    return xml + "</fontconfig>";
}

struct Loaded {
    PangoFontMap *map{nullptr};
    FcConfig *config{nullptr};
};

Loaded
create(VtdAntialias antialias, VtdHint hint)
{
    /* The same files as the default configuration, then our rules. */
    auto const config = FcInitLoadConfig();
    if (!config)
        return {};
    auto const xml = rules(antialias, hint);
    PangoFontMap *map = nullptr;
    if (FcConfigParseAndLoadFromMemory(config, reinterpret_cast<FcChar8 const *>(xml.c_str()),
                                       FcTrue) &&
        FcConfigBuildFonts(config)) {
        map = pango_cairo_font_map_new();
        if (PANGO_IS_FC_FONT_MAP(map))
            pango_fc_font_map_set_config(PANGO_FC_FONT_MAP(map), config);
        else
            g_clear_object(&map);
    }
    if (!map) {
        FcConfigDestroy(config);
        return {};
    }
    return {map, config};
}

Loaded const &
loaded(VtdAntialias antialias, VtdHint hint)
{
    static std::map<std::pair<int, int>, Loaded> all;
    auto &entry = all[{antialias, hint}];
    if (!entry.map && (antialias != VTD_ANTIALIAS_DEFAULT || hint != VTD_HINT_DEFAULT))
        entry = create(antialias, hint);
    return entry;
}

} // namespace

PangoFontMap *
font_map(VtdAntialias antialias, VtdHint hint)
{
    return loaded(antialias, hint).map;
}

CurrentConfig::CurrentConfig(VtdAntialias antialias, VtdHint hint)
{
    if (pango_version() >= PANGO_VERSION_ENCODE(1, 48, 0))
        return;
    auto const config = loaded(antialias, hint).config;
    if (!config)
        return;
    /* FcConfigSetCurrent() releases what was current and, up to fontconfig
     * 2.13, takes over the caller's reference to what becomes current. */
    m_saved = FcConfigReference(FcConfigGetCurrent());
    FcConfigSetCurrent(FcConfigReference(config));
}

CurrentConfig::~CurrentConfig()
{
    if (m_saved)
        FcConfigSetCurrent(m_saved);
}

} // namespace vtd
