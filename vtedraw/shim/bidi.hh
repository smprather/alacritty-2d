/* Stands in for VTE's bidi.hh, which pulls in the ring buffer. The terminal
 * above us does no bidi reordering, so no request asks to be mirrored. */
#pragma once

#include <glib.h>

/* The real header provides these transitively, and its includers rely on it. */
#include "vtedefines.hh"
#include "vtetypes.hh"
#include "vteunistr.h"

static inline gboolean
vte_bidi_get_mirror_char(gunichar, gboolean, gunichar *)
{
    return FALSE;
}
