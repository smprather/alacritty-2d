/* Font maps for a chosen antialiasing or hinting. */
#pragma once

#include <fontconfig/fontconfig.h>
#include <pango/pangocairo.h>

#include "vtedraw.h"

namespace vtd {

/* A font map whose fontconfig rules end with the choice, so that it wins over
 * the system's and the user's: cairo takes "no antialiasing" or "no hinting"
 * from fontconfig whatever its own font options say. Null when both are
 * DEFAULT, or on failure. Kept for the life of the process. Not thread safe. */
PangoFontMap *font_map(VtdAntialias antialias, VtdHint hint);

/* Pango before 1.48 (EL8's is 1.42) prepares fallback fonts with fontconfig's
 * current configuration instead of the font map's. While one of these lives,
 * the two are the same. Needed around anything that may load a font. */
class CurrentConfig {
public:
    CurrentConfig(VtdAntialias antialias, VtdHint hint);
    ~CurrentConfig();
    CurrentConfig(CurrentConfig const &) = delete;
    CurrentConfig &operator=(CurrentConfig const &) = delete;

private:
    FcConfig *m_saved{nullptr};
};

} // namespace vtd

/* The font map for contexts which the shim creates from now on; null is Pango's
 * default. */
void vtd_shim_set_font_map(PangoFontMap *map);
