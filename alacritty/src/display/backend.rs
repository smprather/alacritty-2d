//! The renderer behind a window, either OpenGL or the CPU.

use std::mem::ManuallyDrop;

use glutin::context::PossiblyCurrentContext;
use glutin::surface::{Surface, WindowSurface};

use alacritty_terminal::index::Point;

use crate::config::UiConfig;
use crate::config::debug::RendererPreference;
use crate::config::font::Font;
use crate::display::color::Rgb;
use crate::display::{SizeInfo, compute_cell_size};
use crate::renderer::cpu::CpuRenderer;
use crate::renderer::rects::RenderRect;
use crate::renderer::{self, GlyphCache, Renderer};

/// Everything needed to draw one window.
///
/// The CPU variant must never involve OpenGL, so all GL state lives in the other one.
pub enum Backend {
    Gl(Box<GlState>),
    Cpu(Box<CpuRenderer>),
}

pub struct GlState {
    pub renderer: ManuallyDrop<Renderer>,
    pub renderer_preference: Option<RendererPreference>,
    pub context: ManuallyDrop<PossiblyCurrentContext>,
    pub surface: ManuallyDrop<Surface<WindowSurface>>,
    pub glyph_cache: GlyphCache,
}

impl GlState {
    pub fn new(
        renderer: Renderer,
        renderer_preference: Option<RendererPreference>,
        context: PossiblyCurrentContext,
        surface: Surface<WindowSurface>,
        glyph_cache: GlyphCache,
    ) -> Box<Self> {
        Box::new(Self {
            renderer: ManuallyDrop::new(renderer),
            renderer_preference,
            context: ManuallyDrop::new(context),
            surface: ManuallyDrop::new(surface),
            glyph_cache,
        })
    }

    pub fn reset_glyph_cache(&mut self) {
        let cache = &mut self.glyph_cache;
        self.renderer.with_loader(|mut api| {
            cache.reset_glyph_cache(&mut api);
        });
    }
}

impl Drop for GlState {
    fn drop(&mut self) {
        // The context must be current, see `Display::drop`.
        unsafe {
            ManuallyDrop::drop(&mut self.renderer);
            ManuallyDrop::drop(&mut self.context);
            ManuallyDrop::drop(&mut self.surface);
        }
    }
}

impl Backend {
    pub fn font_metrics(&self) -> crossfont::Metrics {
        match self {
            Backend::Gl(gl) => gl.glyph_cache.font_metrics(),
            Backend::Cpu(cpu) => cpu.font_metrics(),
        }
    }

    /// Load a new font, returning the new cell width and height.
    pub fn update_font_size(
        &mut self,
        config: &UiConfig,
        font: &Font,
        scale_factor: f64,
    ) -> (f32, f32) {
        match self {
            Backend::Gl(gl) => {
                font.warn_unused_by_gl();
                let _ = gl.glyph_cache.update_font_size(font);
                compute_cell_size(config, &gl.glyph_cache.font_metrics())
            },
            // The configured offset is already part of the CPU metrics.
            Backend::Cpu(cpu) => {
                cpu.set_font(font, scale_factor);
                cpu.cell_size()
            },
        }
    }

    pub fn draw_string(
        &mut self,
        point: Point<usize>,
        fg: Rgb,
        bg: Rgb,
        string_chars: impl Iterator<Item = char>,
        size_info: &SizeInfo,
    ) {
        match self {
            Backend::Gl(gl) => {
                gl.renderer.draw_string(point, fg, bg, string_chars, size_info, &mut gl.glyph_cache)
            },
            Backend::Cpu(cpu) => {
                let cells: Vec<_> = renderer::string_cells(point, fg, bg, string_chars).collect();
                cpu.draw_overlay(cells);
            },
        }
    }

    pub fn draw_rects(
        &mut self,
        size_info: &SizeInfo,
        metrics: &crossfont::Metrics,
        rects: Vec<RenderRect>,
    ) {
        match self {
            Backend::Gl(gl) => gl.renderer.draw_rects(size_info, metrics, rects),
            Backend::Cpu(cpu) => cpu.draw_rects(rects),
        }
    }
}
