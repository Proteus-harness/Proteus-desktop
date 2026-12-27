use std::{rc::Rc, time::Duration};

use gpui::{Bounds, DevicePixels, Scene, ScrollSurface, Size, Task};
use gpui_renderer_wgpu::{WgpuRenderer, WgpuSurfaceConfig, wgpu};
use wayland_client::protocol::wl_surface::WlSurface;

use super::{Composition, Globals, WaylandSubsurface, raw_window};

const UNMAPPED_TARGET_GRACE: Duration = Duration::from_secs(2);

/// The independently rendered history viewport. A synchronized commit keeps
/// it in the same transaction as the window, even when the window keeps its
/// existing buffer on scroll-only frames.
pub(super) struct WaylandScrollSurface {
    subsurface: WaylandSubsurface,
    target: Option<ScrollTarget>,
    visibility: ScrollVisibility,
    retire_after_hide: bool,
    retirement: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollVisibility {
    Hidden,
    Visible,
    Hiding,
}

struct ScrollTarget {
    renderer: WgpuRenderer,
    bounds: Bounds<DevicePixels>,
}

impl WaylandScrollSurface {
    fn new(globals: &Globals, parent: &WlSurface) -> anyhow::Result<Self> {
        let mut subsurface = WaylandSubsurface::new(globals, true)?;
        if let Err(error) = subsurface.attach(globals, parent) {
            subsurface.destroy();
            return Err(error);
        }
        // Continue delivering coordinates and input through the window.
        let region = globals.compositor.create_region(&globals.qh, ());
        subsurface.surface.set_input_region(Some(&region));
        region.destroy();
        Ok(Self {
            subsurface,
            target: None,
            visibility: ScrollVisibility::Hidden,
            retire_after_hide: false,
            retirement: None,
        })
    }

    fn configure(
        &mut self,
        globals: &Globals,
        parent_renderer: &WgpuRenderer,
        bounds: Bounds<DevicePixels>,
    ) -> anyhow::Result<()> {
        let role = self.subsurface.subsurface.as_ref().unwrap();
        role.set_position(bounds.origin.x.0, bounds.origin.y.0);
        self.subsurface.set_size(bounds.size, 1.);

        // The scene only offers viewports backed by an opaque quad.
        let region = globals.compositor.create_region(&globals.qh, ());
        region.add(0, 0, bounds.size.width.0, bounds.size.height.0);
        self.subsurface.surface.set_opaque_region(Some(&region));
        region.destroy();

        let renderer = parent_renderer.new_sharing_atlas(
            &raw_window(&self.subsurface.surface)?,
            WgpuSurfaceConfig {
                size: bounds.size,
                transparent: true,
                preferred_present_mode: Some(wgpu::PresentMode::Mailbox),
            },
        )?;
        self.target = Some(ScrollTarget { renderer, bounds });
        Ok(())
    }

    pub(super) fn hide(&mut self) {
        if self.visibility != ScrollVisibility::Visible {
            return;
        }
        self.visibility = ScrollVisibility::Hiding;
        self.subsurface.surface.attach(None, 0, 0);
        self.subsurface.surface.commit();
    }

    pub(super) fn invalidate(&mut self) {
        self.hide();
        if self.visibility == ScrollVisibility::Hiding {
            self.retire_after_hide = true;
        } else {
            self.release_target();
        }
    }

    /// Returns whether to start the retirement timer for a newly hidden target.
    fn finish_hide(&mut self, viewport: Option<Bounds<DevicePixels>>) -> bool {
        let just_hidden = self.visibility == ScrollVisibility::Hiding;
        if just_hidden {
            self.visibility = ScrollVisibility::Hidden;
        }
        if std::mem::take(&mut self.retire_after_hide)
            || self.target.as_ref().is_some_and(|target| {
                viewport.is_some_and(|bounds| bounds != target.bounds)
                    || target.renderer.device_lost()
            })
        {
            self.release_target();
        }
        just_hidden && self.target.is_some()
    }

    fn release_target(&mut self) {
        self.retirement = None;
        if let Some(mut target) = self.target.take() {
            target.renderer.destroy();
        }
    }
}

impl Drop for WaylandScrollSurface {
    fn drop(&mut self) {
        // Release the WGPU swapchain before destroying its native surface.
        self.release_target();
        self.subsurface.destroy();
    }
}

impl Composition {
    pub(crate) fn scroll_surface_supported(&self) -> bool {
        let composition = self.0.borrow();
        // Fractional scales require matching the parent buffer's sample
        // grid through viewporter. Stay with the window at those scales.
        composition.scale == 1.
            && !composition.scroll_surface_unavailable
            && composition.globals.fast_subcompositor.is_some()
            && composition.base_surface.is_none()
            && composition
                .native_surfaces
                .iter()
                .all(|surface| surface.strong_count() == 0)
    }

    pub(crate) fn draw_scroll_surface(
        &self,
        scene: &Scene,
        renderer: &WgpuRenderer,
        scroll: ScrollSurface,
    ) -> bool {
        if !self.scroll_surface_supported() {
            return false;
        }
        let composition = &mut *self.0.borrow_mut();
        let bounds = scroll.bounds;
        let max_texture_size = renderer.max_texture_size();
        if !inside_window(bounds, composition.size)
            || bounds.size.width.0 as u32 > max_texture_size
            || bounds.size.height.0 as u32 > max_texture_size
        {
            return false;
        }
        if composition.scroll_surface.is_none() {
            match WaylandScrollSurface::new(&composition.globals, &composition.window_surface) {
                Ok(surface) => composition.scroll_surface = Some(surface),
                Err(error) => {
                    log::debug!("Wayland history surface unavailable: {error:#}");
                    composition.scroll_surface_unavailable = true;
                    return false;
                }
            }
        }
        let surface = composition.scroll_surface.as_mut().unwrap();
        if surface.visibility == ScrollVisibility::Hiding {
            return false;
        }
        if surface.target.as_ref().is_some_and(|target| {
            target.bounds != bounds
                || target.renderer.device_lost()
                || target.renderer.viewport_size() != bounds.size
        }) {
            surface.invalidate();
            return false;
        }
        if surface.target.is_none()
            && let Err(error) = surface.configure(&composition.globals, renderer, bounds)
        {
            log::debug!("Wayland history renderer unavailable: {error:#}");
            // Keep the full-window renderer if this device cannot create a
            // compatible child. A GPU recovery clears this.
            composition.scroll_surface_unavailable = true;
            return false;
        }
        let target = surface.target.as_mut().unwrap();
        if target.renderer.viewport_size() != bounds.size
            || !target.renderer.draw(&scene.cropped_scroll_surface(bounds))
        {
            surface.invalidate();
            return false;
        }
        surface.visibility = ScrollVisibility::Visible;
        surface.retirement = None;
        true
    }

    /// Queue unmapping for the same parent commit that restores the normal
    /// frame. Destroying an already mapped role here could expose old pixels.
    pub(crate) fn hide_scroll_surface(&self) {
        if let Some(surface) = &mut self.0.borrow_mut().scroll_surface {
            surface.hide();
        }
    }

    /// Call after the parent has committed the full frame.
    pub(crate) fn finish_scroll_surface_hide(&self, viewport: Option<Bounds<DevicePixels>>) {
        let composition = &mut *self.0.borrow_mut();
        let Some(surface) = &mut composition.scroll_surface else {
            return;
        };
        // The server applies the synchronized null buffer with the parent.
        // Keep one compatible swapchain through brief fallbacks so the next
        // scroll frame does not pay to configure it again.
        if surface.finish_hide(viewport) {
            let owner = Rc::downgrade(&self.0);
            let delay = composition
                .globals
                .executor
                .background_executor()
                .timer(UNMAPPED_TARGET_GRACE);
            surface.retirement = Some(composition.globals.executor.spawn(async move {
                delay.await;
                let Some(owner) = owner.upgrade() else {
                    return;
                };
                if let Some(surface) = &mut owner.borrow_mut().scroll_surface
                    && surface.visibility == ScrollVisibility::Hidden
                {
                    if let Some(task) = surface.retirement.take() {
                        task.detach();
                    }
                    surface.release_target();
                }
            }));
        }
    }
}

fn inside_window(bounds: Bounds<DevicePixels>, window: Size<DevicePixels>) -> bool {
    let fits = |origin: DevicePixels, length: DevicePixels, extent: DevicePixels| {
        origin.0 >= 0 && length.0 > 0 && length.0 <= extent.0 && origin.0 <= extent.0 - length.0
    };
    fits(bounds.origin.x, bounds.size.width, window.width)
        && fits(bounds.origin.y, bounds.size.height, window.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn scroll_surface_must_fit_the_parent_buffer() {
        let rect = |x, y, w, h| Bounds {
            origin: point(DevicePixels(x), DevicePixels(y)),
            size: size(DevicePixels(w), DevicePixels(h)),
        };
        let window = size(DevicePixels(1200), DevicePixels(800));
        assert!(inside_window(rect(320, 100, 880, 700), window));
        assert!(!inside_window(rect(320, 100, 881, 700), window));
        assert!(!inside_window(rect(-1, 100, 880, 700), window));
        assert!(!inside_window(rect(320, 100, 880, 0), window));
        assert!(!inside_window(rect(i32::MAX, 100, 880, 700), window));
    }
}
