/* The GDK types the drawing code and vtetypes.hh name, so GDK is not linked. */
#pragma once

#include <glib-object.h>
#include <cairo.h>
#include <pango/pangocairo.h>

typedef struct _GdkScreen GdkScreen;

typedef struct _GdkRGBA {
    double red;
    double green;
    double blue;
    double alpha;
} GdkRGBA;

G_BEGIN_DECLS

PangoContext *gdk_pango_context_get_for_screen(GdkScreen *screen);

G_END_DECLS
