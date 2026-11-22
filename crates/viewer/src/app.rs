// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! The interactive window: winit event loop, wgpu surface, egui panels (world and season,
//! levels, layers, shading, camera, checks, selection, issues) over the rendered LOD.
//!
//! Controls: hold the right mouse button to look around, `W A S D` to move, `Q`/`E` down/up,
//! Shift fast, Ctrl slow, mouse wheel changes the speed; left click picks a shape; `M` toggles
//! the top-down overview (drag to pan, wheel to zoom, double-click to drop the camera there);
//! `1`-`4` show one level, `G` the game's arrangement; `F` flies to the selection; `C` runs the
//! checks; `F12` saves a screenshot next to the working directory; `Esc` clears the selection.

//!
//! The parts: [`input`] (keys, mouse, camera movement), [`panels`] (the egui panels) and
//! [`present`] (the surface, the egui pass, screenshots); this file holds the state, the loading
//! and the frame's order of work.

mod input;
mod panels;
mod present;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalPosition;
use winit::event::{DeviceEvent, DeviceId, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::KeyCode;
use winit::window::WindowId;

use crate::camera::{FreeCam, Overview, ViewParams};
use crate::checks::{self, Report, Severity, Tolerances};
use crate::files::Files;
use crate::frameplan::FramePlan;
use crate::pick::{self, Hit};
use crate::render::textures::TexCache;
use crate::scene::{self, LoadEvent, LoadOptions, Loader, Scene};
use crate::tunables;
use crate::viewstate::{FrameStats, ViewSettings};
use crate::world::{self, WorldFiles};

use panels::UiAction;
use present::{Gfx, NoFrame};

/// What the window shows.
pub struct ViewerConfig {
    pub files: Arc<dyn Files>,
    /// Where the LOD files are listed from (the output, or the output merged with the load order).
    pub lister: Arc<dyn Files>,
    pub world: String,
    pub season: Option<String>,
    /// Worlds the user can switch to.
    pub worlds: Vec<String>,
    pub load: LoadOptions,
    pub settings: ViewSettings,
    pub camera: Option<FreeCam>,
    pub title: String,
    /// Where `F12` screenshots go.
    pub screenshot_dir: std::path::PathBuf,
    /// The load order is attached behind the output (missing textures are then real).
    pub load_order: bool,
    /// Weather and water looks of a worldspace (its LOD water type), asked again on a world
    /// switch; `None` keeps the looks in `settings`.
    pub atmosphere_for: Option<Box<dyn Fn(&str) -> crate::atmosphere::Atmosphere>>,
}

struct App {
    cfg: ViewerConfig,
    gfx: Option<Gfx>,
    world: Arc<WorldFiles>,
    scene: Scene,
    /// What the last frames drew, as far as it carries over to the next one.
    plan: FramePlan,
    cache: Option<Arc<TexCache>>,
    rx: Option<Receiver<LoadEvent>>,
    cancel: Arc<AtomicBool>,
    cam: FreeCam,
    cam_set: bool,
    overview: Overview,
    /// The overview frames the whole loaded world (`false`: not fitted yet, or fitted while
    /// files were still arriving).
    overview_fitted: bool,
    in_overview: bool,
    settings: ViewSettings,
    selection: Option<Hit>,
    report: Option<Report>,
    report_secs: f32,
    /// A checks run on its own thread: the report and the seconds it took.
    checks: Option<Receiver<(Report, f32)>>,
    /// The window has the focus and is not covered: it redraws continuously.
    focused: bool,
    occluded: bool,
    issue_min: Severity,
    issue_kind: String,
    keys: HashSet<KeyCode>,
    mouse_look: bool,
    dragging: bool,
    cursor: PhysicalPosition<f64>,
    last_click: Option<Instant>,
    pending_pick: Option<PhysicalPosition<f64>>,
    last_frame: Instant,
    speed: f32,
    fps: f32,
    stats: FrameStats,
    status: String,
    goto: String,
    world_pick: usize,
    season_pick: usize,
    screenshot: bool,
    show_help: bool,
    fatal: Option<anyhow::Error>,
}

/// Opens the viewer window and runs until it is closed.
pub fn run(cfg: ViewerConfig) -> Result<()> {
    let event_loop = EventLoop::new().context("creating the event loop")?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App::new(cfg);
    event_loop.run_app(&mut app).context("running the window")?;
    match app.fatal.take() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

impl App {
    fn new(cfg: ViewerConfig) -> App {
        let world = Arc::new(world::discover(
            cfg.files.as_ref(),
            cfg.lister.as_ref(),
            &cfg.world,
            cfg.season.as_deref(),
        ));
        let world_pick = cfg
            .worlds
            .iter()
            .position(|w| w.eq_ignore_ascii_case(&cfg.world))
            .unwrap_or(0);
        let season_pick = cfg
            .season
            .as_ref()
            .and_then(|s| {
                world
                    .seasons
                    .iter()
                    .position(|x| x.eq_ignore_ascii_case(s))
                    .map(|i| i + 1)
            })
            .unwrap_or(0);
        let cam = cfg.camera.unwrap_or_default();
        let settings = cfg.settings.clone();
        App {
            cam,
            cam_set: cfg.camera.is_some(),
            settings,
            world,
            scene: Scene::new(0),
            plan: FramePlan::new(),
            cache: None,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            gfx: None,
            overview: Overview::default(),
            overview_fitted: false,
            in_overview: false,
            selection: None,
            report: None,
            report_secs: 0.0,
            checks: None,
            focused: true,
            occluded: false,
            issue_min: Severity::Info,
            issue_kind: String::new(),
            keys: HashSet::new(),
            mouse_look: false,
            dragging: false,
            cursor: PhysicalPosition::new(0.0, 0.0),
            last_click: None,
            pending_pick: None,
            last_frame: Instant::now(),
            speed: tunables::START_SPEED,
            fps: 0.0,
            stats: FrameStats::default(),
            status: String::new(),
            goto: String::new(),
            world_pick,
            season_pick,
            screenshot: false,
            show_help: true,
            fatal: None,
            cfg,
        }
    }

    fn start_load(&mut self) {
        let Some(g) = &self.gfx else { return };
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        let cache = Arc::new(TexCache::new(
            g.gpu.device.clone(),
            g.gpu.queue.clone(),
            g.gpu
                .device
                .features()
                .contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
        ));
        let mut options = self.cfg.load.clone();
        options.start = if self.cam_set {
            [self.cam.pos[0], self.cam.pos[1]]
        } else {
            [0.0, 0.0]
        };
        let total = scene::total_items(&self.world, &options);
        self.scene = Scene::new(total);
        // Nothing of the previous world's frames carries over.
        self.plan = FramePlan::new();
        self.selection = None;
        self.report = None;
        // A run over the previous world reports into a closed channel.
        self.checks = None;
        self.overview_fitted = false;
        self.rx = Some(scene::start(Loader {
            files: self.cfg.files.clone(),
            world: self.world.clone(),
            device: g.gpu.device.clone(),
            queue: g.gpu.queue.clone(),
            layouts: g.renderer.layouts.clone(),
            cache: cache.clone(),
            options,
            cancel: self.cancel.clone(),
        }));
        if let Some(g) = self.gfx.as_mut() {
            g.renderer.set_projected(&g.gpu.device, &cache, self.cfg.files.as_ref());
        }
        self.cache = Some(cache);
        self.status = format!("loading {} ({} files)", self.world.world, total);
    }

    fn switch_world(&mut self, world: String, season: Option<String>) {
        self.world = Arc::new(world::discover(
            self.cfg.files.as_ref(),
            self.cfg.lister.as_ref(),
            &world,
            season.as_deref(),
        ));
        // The LOD water type belongs to the worldspace; the weather stays.
        if let Some(looks) = &self.cfg.atmosphere_for {
            self.settings.atmosphere_data = looks(&world);
        }
        self.cfg.world = world;
        self.cfg.season = season;
        self.cam_set = false;
        self.start_load();
    }

    fn drain_loader(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut stopped = false;
        for _ in 0..=tunables::LOADER_EVENTS_PER_FRAME {
            match rx.try_recv() {
                Ok(ev) => {
                    if let LoadEvent::Message(m) = &ev {
                        self.status = m.clone();
                    }
                    self.scene.apply(ev);
                }
                Err(TryRecvError::Empty) => break,
                // The loader thread ended without `Done` (it panicked): what arrived stays usable.
                Err(TryRecvError::Disconnected) => {
                    stopped = !self.scene.done;
                    break;
                }
            }
        }
        if stopped {
            self.rx = None;
            self.scene.done = true;
            let m = format!("loading {} stopped unexpectedly: {} of {} files loaded", self.world.world, self.scene.loaded(), self.scene.total);
            self.scene.messages.push(m.clone());
            self.status = m;
        }
        if self.scene.done && self.rx.is_some() {
            self.rx = None;
            self.status = format!(
                "{}: {} files, {} triangles, {} MB of textures",
                self.world.world,
                self.scene.quads.len(),
                self.scene.triangles(),
                self.cache.as_ref().map_or(0, |c| c.bytes() >> 20)
            );
        }
        if !self.cam_set
            && !self.scene.bounds.is_empty()
            && (self.scene.done || self.scene.quads.len() * 4 >= self.scene.total.max(1))
        {
            self.fit_camera();
            self.cam_set = true;
        }
    }

    fn fit_camera(&mut self) {
        let b = self.scene.bounds;
        if b.is_empty() {
            return;
        }
        let c = b.center();
        let extent = (b.max[0] - b.min[0]).max(b.max[1] - b.min[1]);
        self.cam.pos = [c[0], c[1] - extent * 0.35, b.max[2] + extent * 0.25];
        self.cam.look_at([c[0], c[1], (b.min[2] + b.max[2]) * 0.5]);
        self.fit_overview();
    }

    /// Frames the overview on what is loaded; a fit made while files still arrive is redone
    /// the next time the overview opens.
    fn fit_overview(&mut self) {
        self.overview = crate::fit_overview(&self.scene, self.aspect());
        self.overview_fitted = self.scene.done;
    }

    fn aspect(&self) -> f32 {
        self.gfx.as_ref().map_or(1.6, |g| {
            g.config.width as f32 / g.config.height.max(1) as f32
        })
    }

    fn fly_to(&mut self, p: [f32; 3]) {
        let (sy, cy) = self.cam.yaw.to_radians().sin_cos();
        let d = tunables::FLY_TO_BACK;
        self.cam.pos = [p[0] - sy * d, p[1] - cy * d, p[2] + tunables::FLY_TO_UP];
        self.cam.look_at(p);
        self.in_overview = false;
    }

    fn select(&mut self, queue: &wgpu::Queue, hit: Option<Hit>) {
        if let Some(q) = self
            .selection
            .and_then(|old| self.scene.quads.get_mut(old.quad).map(|q| (q, old.shape)))
        {
            q.0.set_tint(queue, q.1, [0.0; 4]);
        }
        if let Some(q) = hit.and_then(|h| self.scene.quads.get_mut(h.quad).map(|q| (q, h.shape))) {
            q.0.set_tint(queue, q.1, tunables::SELECT_TINT);
        }
        self.selection = hit;
    }

    /// Starts the checks on their own thread (they take seconds on a large world); the report
    /// arrives through [`App::poll_checks`].
    fn run_checks(&mut self) {
        if self.checks.is_some() || !self.scene.done {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let files = self.cfg.files.clone();
        let world = self.world.clone();
        let quads = self.scene.loaded_quads();
        let trees = self.scene.tree_data();
        let load_order = self.cfg.load_order;
        let started = std::thread::Builder::new().name("lod checks".into()).spawn(move || {
            let t = Instant::now();
            let refs: Vec<&checks::LoadedQuad> = quads.iter().map(|q| q.as_ref()).collect();
            let report = checks::run(files.as_ref(), &world, &refs, &trees, &Tolerances::default(), load_order);
            let _ = tx.send((report, t.elapsed().as_secs_f32()));
        });
        match started {
            Ok(_) => {
                self.checks = Some(rx);
                self.status = "running the checks".into();
            }
            Err(e) => self.status = format!("the checks did not start: {e}"),
        }
    }

    fn poll_checks(&mut self) {
        let Some(rx) = &self.checks else { return };
        match rx.try_recv() {
            Ok((report, secs)) => {
                self.report_secs = secs;
                self.status = format!(
                    "checks: {} errors, {} warnings, {} notes in {:.1} s",
                    report.summary.errors, report.summary.warnings, report.summary.infos, secs
                );
                self.report = Some(report);
                self.checks = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.checks = None;
                self.status = "the checks stopped unexpectedly".into();
            }
        }
    }

    fn view_params(&self) -> ViewParams {
        if self.in_overview {
            ViewParams::overview(&self.overview, self.aspect())
        } else {
            ViewParams::free(&self.cam, self.aspect())
        }
    }

    fn cam_xy(&self) -> [f32; 2] {
        if self.in_overview {
            self.overview.center
        } else {
            [self.cam.pos[0], self.cam.pos[1]]
        }
    }

    /// The UI pass: every panel, in the order egui lays them out. Returns what the panels asked
    /// for that has to wait until the pass is over.
    fn ui(&mut self, ctx: &egui::Context) -> Vec<UiAction> {
        let mut actions = Vec::new();
        self.status_panel(ctx);
        self.controls_panel(ctx, &mut actions);
        self.selection_panel(ctx, &mut actions);
        self.issues_panel(ctx, &mut actions);
        // The clipboard goes out with the pass that is running.
        actions.retain(|a| match a {
            UiAction::Copy(text) => {
                ctx.copy_text(text.clone());
                self.status = "copied".into();
                false
            }
            _ => true,
        });
        actions
    }

    /// Carries out what the UI pass asked for; a world switch starts the loader on the graphics
    /// state, which is handed in and back for that.
    fn apply_actions(&mut self, mut g: Gfx, actions: Vec<UiAction>) -> Gfx {
        for action in actions {
            match action {
                UiAction::Copy(_) => {}
                UiAction::FlyTo(p) => self.fly_to(p),
                UiAction::ClearSelection => self.select(&g.gpu.queue, None),
                UiAction::SwitchWorld(world, season) => {
                    self.gfx = Some(g);
                    self.switch_world(world, season);
                    g = self.gfx.take().unwrap();
                }
            }
        }
        g
    }

    /// Frame time, loader events, a finished checks run and camera movement.
    fn advance(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(tunables::FRAME_DT_MAX);
        self.last_frame = now;
        self.fps = self.fps * 0.9 + (1.0 / dt.max(1e-4)) * 0.1;
        self.drain_loader();
        self.poll_checks();
        self.move_camera(dt);
    }

    /// Picks the shape under a left click made since the last frame.
    fn pick_pending(&mut self, queue: &wgpu::Queue, view: &ViewParams, visible: &[usize], w: u32, h: u32) {
        if let Some(p) = self.pending_pick.take() {
            let (o, d) = view.ray(p.x as f32, p.y as f32, w as f32, h as f32);
            let layers = self.settings.layers;
            let hit = pick::pick(&self.scene, visible, &|k, l| layers.shows(k, l), o, d);
            self.select(queue, hit);
            if let Some(hit) = hit {
                let q = &self.scene.quads[hit.quad];
                let sh = &q.shapes[hit.shape];
                self.status = format!(
                    "{} [{}] {}",
                    q.data.path, q.data.shapes[sh.cpu].block, q.data.shapes[sh.cpu].material.name
                );
            }
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        self.advance();
        let Some(mut g) = self.gfx.take() else { return };
        let (w, h) = (g.config.width, g.config.height);
        // UI first: it may change the settings this frame draws with.
        let raw = g.egui_state.take_egui_input(&g.window);
        let mut actions = Vec::new();
        let mut full = g.egui_ctx.run(raw, |ctx| actions = self.ui(ctx));
        g.egui_state
            .handle_platform_output(&g.window, std::mem::take(&mut full.platform_output));
        g = self.apply_actions(g, actions);
        let jobs = g.egui_ctx.tessellate(std::mem::take(&mut full.shapes), full.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [w, h],
            pixels_per_point: full.pixels_per_point,
        };
        // Scene.
        let view = self.view_params();
        let cam_xy = self.cam_xy();
        if self.pending_pick.is_some() {
            let visible = self.plan.visible(&self.scene, &self.world, self.settings.mode, &self.settings.lod_distances, cam_xy).to_vec();
            self.pick_pending(&g.gpu.queue, &view, &visible, w, h);
        }
        let surface_frame = match g.acquire() {
            Ok(f) => f,
            Err(no_frame) => {
                if let NoFrame::OutOfMemory = no_frame {
                    self.fatal = Some(anyhow::anyhow!("the GPU ran out of memory"));
                    event_loop.exit();
                }
                self.gfx = Some(g);
                return;
            }
        };
        let target = surface_frame.texture.create_view(&Default::default());
        let mut encoder = g
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        {
            let (frame, globals, stats) = self.plan.frame(
                &self.scene,
                &self.world,
                &self.settings,
                &view,
                cam_xy,
                self.selection,
            );
            self.stats = stats;
            g.renderer.render(
                &g.gpu.device,
                &g.gpu.queue,
                &mut encoder,
                &target,
                w,
                h,
                &globals,
                &frame,
            );
        }
        let cmds = g.egui_pass(&mut encoder, &target, &full, &jobs, &screen);
        let shot = self
            .screenshot_wanted(g.can_copy)
            .then(|| g.copy_frame(&mut encoder, &surface_frame.texture, w, h));
        g.gpu
            .queue
            .submit(cmds.into_iter().chain([encoder.finish()]));
        g.window.pre_present_notify();
        surface_frame.present();
        if let Some(rgba) = shot.and_then(|copy| g.read_frame(copy, w, h)) {
            self.save_screenshot(&rgba, w, h);
        }
        self.gfx = Some(g);
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_none()
            && let Err(e) = self.init_gfx(event_loop)
        {
            self.fatal = Some(e);
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let (consumed, wants_pointer, wants_keys) = match &mut self.gfx {
            Some(g) => {
                let r = g.egui_state.on_window_event(&g.window, &event);
                (
                    r.consumed,
                    g.egui_ctx.wants_pointer_input() || g.egui_ctx.is_pointer_over_area(),
                    g.egui_ctx.wants_keyboard_input(),
                )
            }
            None => (false, false, false),
        };
        // Without the focus the window redraws on events only (see `about_to_wait`).
        if !matches!(event, WindowEvent::RedrawRequested)
            && let Some(g) = &self.gfx
        {
            g.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(g) = &mut self.gfx {
                    g.config.width = size.width.max(1);
                    g.config.height = size.height.max(1);
                    g.surface.configure(&g.gpu.device, &g.config);
                }
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            other => self.input_event(other, consumed, wants_pointer, wants_keys),
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if let DeviceEvent::MouseMotion { delta } = event {
            self.mouse_motion(delta);
        }
    }

    /// Redraws continuously while the window is in front or something is still arriving
    /// (files, a checks report, a screenshot); otherwise waits for the next event, which asks
    /// for its own redraw, so a window in the background costs nothing.
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let busy = self.rx.is_some() || self.checks.is_some() || self.screenshot;
        if (self.focused && !self.occluded) || busy {
            event_loop.set_control_flow(ControlFlow::Poll);
            if let Some(g) = &self.gfx {
                g.window.request_redraw();
            }
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}
