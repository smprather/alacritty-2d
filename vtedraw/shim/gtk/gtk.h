/* The few GTK types and calls the drawing code uses, so GTK is not linked.
 * The "widget" only ever serves to ask for a Pango context. */
#pragma once

#include <glib-object.h>
#include <gdk/gdk.h>

typedef struct _GtkWidget GtkWidget;
typedef struct _GtkSettings GtkSettings;

typedef struct _GtkBorder {
    gint16 left;
    gint16 right;
    gint16 top;
    gint16 bottom;
} GtkBorder;

G_BEGIN_DECLS

GdkScreen *gtk_widget_get_screen(GtkWidget *widget);

/* A real GObject, because the caller reads a property with g_object_get(). */
GtkSettings *gtk_settings_get_for_screen(GdkScreen *screen);

G_END_DECLS
