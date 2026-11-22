// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! The window's graphics state and what goes to the screen: opening the surface and the
//! renderer, acquiring a frame, the egui pass over the scene, and reading a frame back for a
//! screenshot.

use std::sync::Arc;

use anyhow::{Context, Result};
use winit::dpi::LogicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

use crate::render::{Layouts, Renderer};
use crate::tunables;

use super::App;

pub(super) struct Gfx {
    pub(super) window: Arc<Window>,
    pub(super) surface: wgpu::Surface<'static>,
    pub(super) config: wgpu::SurfaceConfiguration,
    pub(super) gpu: Arc<lodforge_gpu::Gpu>,
    pub(super) renderer: Renderer,
    pub(super) egui_ctx: egui::Context,
    pub(super) egui_state: egui_winit::State,
    pub(super) egui_renderer: egui_wgpu::Renderer,
    pub(super) can_copy: bool,
}

/// Why no frame is drawn this time.
pub(super) enum NoFrame {
    /// The surface was lost or is not ready (reconfigured where that helps): try the next frame.
    Skip,
    OutOfMemory,
}

/// A frame copied into a buffer for a screenshot: the buffer and its bytes per row.
pub(super) struct FrameCopy {
    buf: wgpu::Buffer,
    bpr: u32,
}

impl Gfx {
    /// The surface texture of the next frame.
    pub(super) fn acquire(&mut self) -> Result<wgpu::SurfaceTexture, NoFrame> {
        let g = self;
        match g.surface.get_current_texture() {
            Ok(f) => Ok(f),
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                g.surface.configure(&g.gpu.device, &g.config);
                Err(NoFrame::Skip)
            }
            Err(wgpu::SurfaceError::OutOfMemory) => Err(NoFrame::OutOfMemory),
            Err(_) => Err(NoFrame::Skip),
        }
    }

    /// Draws the UI over the scene in `target`; returns egui's own command buffers, to submit
    /// before the frame's.
    pub(super) fn egui_pass(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        full: &egui::FullOutput,
        jobs: &[egui::ClippedPrimitive],
        screen: &egui_wgpu::ScreenDescriptor,
    ) -> Vec<wgpu::CommandBuffer> {
        let g = self;
        for (id, delta) in &full.textures_delta.set {
            g.egui_renderer
                .update_texture(&g.gpu.device, &g.gpu.queue, *id, delta);
        }
        let cmds = g.egui_renderer.update_buffers(
            &g.gpu.device,
            &g.gpu.queue,
            encoder,
            jobs,
            screen,
        );
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            let mut pass = pass.forget_lifetime();
            g.egui_renderer.render(&mut pass, jobs, screen);
        }
        for id in &full.textures_delta.free {
            g.egui_renderer.free_texture(id);
        }
        cmds
    }

    /// Copies the frame in `texture` (`w` x `h`) into a buffer, to be read after the submit.
    pub(super) fn copy_frame(&self, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture, w: u32, h: u32) -> FrameCopy {
        let g = self;
        let bpr = (w * 4).div_ceil(256) * 256;
        let buf = g.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screenshot"),
            size: u64::from(bpr) * u64::from(h),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bpr),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        FrameCopy { buf, bpr }
    }

    /// Waits for a copied frame and returns it as tightly packed RGBA8 rows (`None` when the
    /// buffer could not be read).
    pub(super) fn read_frame(&self, copy: FrameCopy, w: u32, h: u32) -> Option<Vec<u8>> {
        let g = self;
        let FrameCopy { buf, bpr } = copy;
        let (tx, rx) = std::sync::mpsc::channel();
        buf.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = g.gpu.device.poll(wgpu::PollType::Wait);
        if rx.recv().ok().and_then(Result::ok).is_none() {
            return None;
        }
        {
            let data = buf.slice(..).get_mapped_range();
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for row in 0..h as usize {
                rgba.extend_from_slice(
                    &data[row * bpr as usize..row * bpr as usize + w as usize * 4],
                );
            }
            drop(data);
            buf.unmap();
            if matches!(
                g.config.format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
            ) {
                crate::headless::bgra_to_rgba(&mut rgba);
            }
            Some(rgba)
        }
    }
}

impl App {
    pub(super) fn init_gfx(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let attrs = Window::default_attributes()
            .with_title(&self.cfg.title)
            .with_inner_size(LogicalSize::new(tunables::WINDOW_SIZE.0, tunables::WINDOW_SIZE.1));
        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .context("creating the window")?,
        );
        let instance = wgpu::Instance::new(&lodforge_gpu::instance_descriptor());
        let surface = instance
            .create_surface(window.clone())
            .context("creating the surface")?;
        let gpu = Arc::new(
            lodforge_gpu::Gpu::with_instance(
                &instance,
                Some(&surface),
                wgpu::Features::POLYGON_MODE_LINE,
            )
            .context("opening the GPU")?,
        );
        let caps = surface.get_capabilities(&gpu.adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let can_copy = caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | if can_copy {
                    wgpu::TextureUsages::COPY_SRC
                } else {
                    wgpu::TextureUsages::empty()
                },
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&gpu.device, &config);
        let layouts = Layouts::new(&gpu.device, &gpu.queue);
        let samples = crate::valid_samples(tunables::WINDOW_MSAA, gpu.max_msaa);
        let renderer = Renderer::new(&gpu.device, layouts, format, samples);
        let egui_ctx = egui::Context::default();
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(2048),
        );
        let egui_renderer = egui_wgpu::Renderer::new(&gpu.device, format, None, 1, false);
        self.status = format!("{} ({:?})", gpu.adapter_info.name, gpu.adapter_info.backend);
        self.gfx = Some(Gfx {
            window,
            surface,
            config,
            gpu,
            renderer,
            egui_ctx,
            egui_state,
            egui_renderer,
            can_copy,
        });
        self.start_load();
        Ok(())
    }

    /// Whether this frame is to be saved (`F12`); says so in the status line when the surface
    /// cannot be read back.
    pub(super) fn screenshot_wanted(&mut self, can_copy: bool) -> bool {
        let wanted = std::mem::take(&mut self.screenshot);
        if wanted && !can_copy {
            self.status = "screenshots are not supported on this surface".into();
        }
        wanted && can_copy
    }

    /// Writes a frame as a PNG into the screenshot folder and reports it in the status line.
    pub(super) fn save_screenshot(&mut self, rgba: &[u8], w: u32, h: u32) {
        let name = format!(
            "lodforge-view-{}-{}.png",
            self.world.world,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        );
        let p = self.cfg.screenshot_dir.join(name);
        match crate::headless::encode_png(rgba, w, h)
            .and_then(|png| std::fs::write(&p, png).map_err(|e| e.to_string()))
        {
            Ok(()) => self.status = format!("saved {}", p.display()),
            Err(e) => self.status = format!("screenshot failed: {e}"),
        }
    }
}
