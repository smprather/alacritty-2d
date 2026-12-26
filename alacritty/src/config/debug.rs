use log::LevelFilter;
use serde::Serialize;

use alacritty_config_derive::ConfigDeserialize;

/// Debugging options.
#[derive(ConfigDeserialize, Serialize, Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Debug {
    pub log_level: LevelFilter,

    pub print_events: bool,

    /// Keep the log file after quitting.
    pub persistent_logging: bool,

    /// Should show render timer.
    pub render_timer: bool,

    /// Highlight damage information produced by alacritty.
    pub highlight_damage: bool,

    /// The renderer alacritty should be using.
    pub renderer: Option<RendererPreference>,

    /// Use EGL as display API if the current platform allows it.
    pub prefer_egl: bool,

    /// Record ref test.
    #[config(skip)]
    #[serde(skip_serializing)]
    pub ref_test: bool,
}

impl Default for Debug {
    fn default() -> Self {
        Self {
            log_level: LevelFilter::Warn,
            print_events: Default::default(),
            persistent_logging: Default::default(),
            render_timer: Default::default(),
            highlight_damage: Default::default(),
            ref_test: Default::default(),
            renderer: RendererPreference::for_display(),
            prefer_egl: Default::default(),
        }
    }
}

/// The renderer configuration options.
#[derive(ConfigDeserialize, Serialize, Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RendererPreference {
    /// OpenGL 3.3 renderer.
    Glsl3,

    /// GLES 2 renderer, with optional extensions like dual source blending.
    Gles2,

    /// Pure GLES 2 renderer.
    Gles2Pure,

    /// Software renderer for X11 which does not load OpenGL at all.
    Cpu,
}

impl RendererPreference {
    /// The CPU renderer wherever there is an X11 display for it, or else what OpenGL has.
    fn for_display() -> Option<Self> {
        let x11 = cfg!(all(feature = "x11", not(any(target_os = "macos", windows))));
        let display = std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty());
        (x11 && display).then_some(Self::Cpu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use alacritty_config::SerdeReplace;

    #[test]
    fn configured_renderer_replaces_default() {
        for (value, renderer) in [
            ("'glsl3'", Some(RendererPreference::Glsl3)),
            ("'cpu'", Some(RendererPreference::Cpu)),
            ("'None'", None),
        ] {
            let mut debug = Debug { renderer: Some(RendererPreference::Cpu), ..Debug::default() };
            let config = format!("renderer = {value}").parse::<toml::Table>().unwrap();
            debug.replace(config.into()).unwrap();
            assert_eq!(debug.renderer, renderer, "{value}");
        }
    }
}
