/* Bodies for the GTK and GDK calls declared by the shim headers. */
#include <gtk/gtk.h>

#include "../src/fontmap.hh"

namespace {

PangoFontMap *s_font_map;

struct VtdSettings {
    GObject parent;
};

struct VtdSettingsClass {
    GObjectClass parent;
};

void
get_property(GObject *, guint, GValue *value, GParamSpec *)
{
    /* Fonts installed while we run are not picked up, so this never changes. */
    g_value_set_uint(value, 0);
}

void
vtd_settings_class_init(gpointer klass, gpointer)
{
    auto object_class = G_OBJECT_CLASS(klass);
    object_class->get_property = get_property;
    g_object_class_install_property(
        object_class, 1,
        g_param_spec_uint("gtk-fontconfig-timestamp", nullptr, nullptr,
                          0, G_MAXUINT, 0, G_PARAM_READABLE));
}

GType
vtd_settings_get_type()
{
    static GType const type = g_type_register_static_simple(
        G_TYPE_OBJECT, "VtdShimSettings",
        sizeof(VtdSettingsClass), vtd_settings_class_init,
        sizeof(VtdSettings), nullptr, GTypeFlags(0));
    return type;
}

} // namespace

void
vtd_shim_set_font_map(PangoFontMap *map)
{
    s_font_map = map;
}

GdkScreen *
gtk_widget_get_screen(GtkWidget *)
{
    return nullptr;
}

GtkSettings *
gtk_settings_get_for_screen(GdkScreen *)
{
    static auto const settings = g_object_new(vtd_settings_get_type(), nullptr);
    return reinterpret_cast<GtkSettings *>(settings);
}

PangoContext *
gdk_pango_context_get_for_screen(GdkScreen *)
{
    return pango_font_map_create_context(s_font_map ? s_font_map
                                                    : pango_cairo_font_map_get_default());
}
