// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! Keyboard, mouse and camera movement of the window: the free camera's keys and mouse look,
//! the overview's pan and zoom, shortcuts, and where a click picks or drops the camera.

use std::time::Instant;

use glam::Vec3;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::CursorGrabMode;

use crate::lodselect::LodMode;
use crate::pick;
use crate::tunables;
use crate::viewstate;

use super::App;

impl App {
    pub(super) fn move_camera(&mut self, dt: f32) {
        if self.in_overview {
            return;
        }
        let mut v = Vec3::ZERO;
        let f = self.cam.forward();
        let r = self.cam.right();
        let k = |k: KeyCode| self.keys.contains(&k);
        if k(KeyCode::KeyW) || k(KeyCode::ArrowUp) {
            v += f;
        }
        if k(KeyCode::KeyS) || k(KeyCode::ArrowDown) {
            v -= f;
        }
        if k(KeyCode::KeyD) || k(KeyCode::ArrowRight) {
            v += r;
        }
        if k(KeyCode::KeyA) || k(KeyCode::ArrowLeft) {
            v -= r;
        }
        if k(KeyCode::KeyE) || k(KeyCode::Space) {
            v += Vec3::Z;
        }
        if k(KeyCode::KeyQ) {
            v -= Vec3::Z;
        }
        if v.length_squared() > 0.0 {
            let mut s = self.speed;
            if k(KeyCode::ShiftLeft) || k(KeyCode::ShiftRight) {
                s *= tunables::FAST_FACTOR;
            }
            if k(KeyCode::ControlLeft) || k(KeyCode::ControlRight) {
                s *= tunables::SLOW_FACTOR;
            }
            let p = Vec3::from(self.cam.pos) + v.normalize() * s * dt;
            self.cam.pos = p.to_array();
        }
    }

    pub(super) fn set_mouse_look(&mut self, on: bool) {
        let Some(g) = &self.gfx else { return };
        if on == self.mouse_look {
            return;
        }
        self.mouse_look = on;
        if on {
            let _ = g
                .window
                .set_cursor_grab(CursorGrabMode::Confined)
                .or_else(|_| g.window.set_cursor_grab(CursorGrabMode::Locked));
            g.window.set_cursor_visible(false);
        } else {
            let _ = g.window.set_cursor_grab(CursorGrabMode::None);
            g.window.set_cursor_visible(true);
        }
    }

    fn shortcut(&mut self, key: KeyCode) {
        match key {
            KeyCode::Digit1 => self.settings.mode = LodMode::Single(4),
            KeyCode::Digit2 => self.settings.mode = LodMode::Single(8),
            KeyCode::Digit3 => self.settings.mode = LodMode::Single(16),
            KeyCode::Digit4 => self.settings.mode = LodMode::Single(32),
            KeyCode::KeyG => self.settings.mode = LodMode::Game { distance_mult: 1.0 },
            KeyCode::KeyM => {
                if !self.in_overview && !self.overview_fitted {
                    self.fit_overview();
                }
                self.in_overview = !self.in_overview;
                self.set_mouse_look(false);
            }
            KeyCode::KeyF => {
                if let Some(h) = self.selection {
                    self.fly_to(h.point);
                }
            }
            KeyCode::KeyC => self.run_checks(),
            KeyCode::F12 => self.screenshot = true,
            KeyCode::F1 => self.show_help = !self.show_help,
            KeyCode::Escape => {
                if let Some(queue) = self.gfx.as_ref().map(|g| g.gpu.queue.clone()) {
                    self.select(&queue, None);
                }
                self.set_mouse_look(false);
            }
            _ => {}
        }
    }

    /// Drops the free camera where the overview was double-clicked.
    fn drop_camera(&mut self, px: f64, py: f64) {
        let Some(g) = &self.gfx else { return };
        let (w, h) = (g.config.width as f32, g.config.height as f32);
        let [x, y] = self.overview.world_at(px as f32, py as f32, w, h);
        let view = self.view_params();
        let (o, d) = view.ray(px as f32, py as f32, w, h);
        let visible =
            viewstate::visible_quads(&self.scene, &self.world, self.settings.mode, &self.settings.lod_distances, [x, y]);
        let layers = self.settings.layers;
        let ground = pick::pick(&self.scene, &visible, &|k, l| layers.shows(k, l), o, d)
            .map(|h| h.point[2])
            .unwrap_or(self.scene.bounds.center()[2]);
        self.cam.pos = [x, y - tunables::DROP_CAMERA_BACK, ground + tunables::DROP_CAMERA_UP];
        self.cam.look_at([x, y, ground]);
        self.in_overview = false;
    }

    /// The keyboard, mouse and focus events of the window. `consumed`, `wants_pointer` and
    /// `wants_keys` say what egui took of the event.
    pub(super) fn input_event(&mut self, event: WindowEvent, consumed: bool, wants_pointer: bool, wants_keys: bool) {
        match event {
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    match event.state {
                        ElementState::Pressed => {
                            if !wants_keys {
                                self.keys.insert(code);
                                if !event.repeat {
                                    self.shortcut(code);
                                }
                            }
                        }
                        ElementState::Released => {
                            self.keys.remove(&code);
                        }
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.in_overview
                    && self.dragging
                    && let Some(g) = &self.gfx
                {
                    let h = g.config.height.max(1) as f64;
                    let units_per_px = (2.0 * f64::from(self.overview.half_height)) / h;
                    self.overview.center[0] -= ((position.x - self.cursor.x) * units_per_px) as f32;
                    self.overview.center[1] += ((position.y - self.cursor.y) * units_per_px) as f32;
                }
                self.cursor = position;
            }
            WindowEvent::MouseInput { state, button, .. } => match (button, state) {
                (MouseButton::Right, ElementState::Pressed)
                    if !wants_pointer && !self.in_overview =>
                {
                    self.set_mouse_look(true)
                }
                (MouseButton::Right, ElementState::Released) => self.set_mouse_look(false),
                (MouseButton::Left, ElementState::Pressed) if !consumed && !wants_pointer => {
                    let now = Instant::now();
                    let double = self
                        .last_click
                        .is_some_and(|t| now.duration_since(t).as_millis() < tunables::DOUBLE_CLICK_MS);
                    self.last_click = Some(now);
                    if self.in_overview {
                        if double {
                            self.dragging = false;
                            self.drop_camera(self.cursor.x, self.cursor.y);
                        } else {
                            self.dragging = true;
                        }
                    } else {
                        self.pending_pick = Some(self.cursor);
                    }
                }
                (MouseButton::Left, ElementState::Released) => self.dragging = false,
                _ => {}
            },
            WindowEvent::MouseWheel { delta, .. } if !wants_pointer => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / tunables::WHEEL_PIXELS_PER_STEP) as f32,
                };
                if self.in_overview {
                    let factor = tunables::OVERVIEW_ZOOM_STEP.powf(-steps);
                    if let Some(g) = &self.gfx {
                        // Zoom about the cursor.
                        let (w, h) = (g.config.width as f32, g.config.height as f32);
                        let before = self.overview.world_at(
                            self.cursor.x as f32,
                            self.cursor.y as f32,
                            w,
                            h,
                        );
                        self.overview.half_height = (self.overview.half_height * factor)
                            .clamp(tunables::OVERVIEW_HALF_HEIGHT_RANGE.0, tunables::OVERVIEW_HALF_HEIGHT_RANGE.1);
                        let after = self.overview.world_at(
                            self.cursor.x as f32,
                            self.cursor.y as f32,
                            w,
                            h,
                        );
                        self.overview.center[0] += before[0] - after[0];
                        self.overview.center[1] += before[1] - after[1];
                    }
                } else {
                    self.speed = (self.speed * tunables::SPEED_WHEEL_STEP.powf(steps)).clamp(tunables::SPEED_RANGE.0, tunables::SPEED_RANGE.1);
                }
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if !focused {
                    self.keys.clear();
                    self.set_mouse_look(false);
                }
            }
            WindowEvent::Occluded(occluded) => self.occluded = occluded,
            _ => {}
        }
    }

    /// Raw mouse movement turns the camera while the right button is held.
    pub(super) fn mouse_motion(&mut self, delta: (f64, f64)) {
        if self.mouse_look {
            self.cam.turn(delta.0 as f32, delta.1 as f32, tunables::MOUSE_SENSITIVITY);
        }
    }
}
