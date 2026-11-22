// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! The egui panels of the window, one function each: the status line, the controls (world and
//! season, levels, layers, runtime, shading, camera, checks), the selection inspector and the
//! issues list. Settings are edited in place; what has to wait for the end of the UI pass comes
//! back as [`UiAction`]s.

use crate::camera::FreeCam;
use crate::checks::{self, Severity};
use crate::lodselect::LodMode;
use crate::render::Shading;
use crate::tunables;

use super::App;

/// A request a panel made that is carried out after the UI pass (where the graphics state is
/// borrowed out).
pub(super) enum UiAction {
    /// Show another worldspace or season.
    SwitchWorld(String, Option<String>),
    ClearSelection,
    /// Move the free camera to look at a point.
    FlyTo([f32; 3]),
    /// Put text on the clipboard.
    Copy(String),
}

fn color(c: [u8; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

impl App {
    pub(super) fn status_panel(&self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(format!("{:.0} fps", self.fps));
                ui.separator();
                ui.label(format!(
                    "{} blocks, {} shapes, {} tris, {} trees",
                    self.stats.quads, self.stats.shapes, self.stats.triangles, self.stats.trees
                ));
                if self.stats.tree_meshes + self.stats.statics > 0 {
                    ui.label(format!("runtime: {} tree meshes, {} statics", self.stats.tree_meshes, self.stats.statics));
                }
                ui.separator();
                if !self.scene.done {
                    ui.add(
                        egui::ProgressBar::new(
                            self.scene.loaded() as f32 / self.scene.total.max(1) as f32,
                        )
                        .desired_width(160.0)
                        .text(format!(
                            "{}/{}",
                            self.scene.loaded(),
                            self.scene.total
                        )),
                    );
                }
                ui.label(&self.status);
            });
        });
    }

    pub(super) fn controls_panel(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        egui::SidePanel::left("controls").resizable(true).default_width(300.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("World");
                let worlds = self.cfg.worlds.clone();
                let mut wp = self.world_pick;
                egui::ComboBox::from_id_salt("world").selected_text(worlds.get(wp).cloned().unwrap_or_default()).show_ui(ui, |ui| {
                    for (i, w) in worlds.iter().enumerate() {
                        ui.selectable_value(&mut wp, i, w);
                    }
                });
                let mut sp = self.season_pick;
                let seasons = self.world.seasons.clone();
                egui::ComboBox::from_id_salt("season").selected_text(if sp == 0 { "default season".to_string() } else { seasons.get(sp - 1).cloned().unwrap_or_default() }).show_ui(ui, |ui| {
                    ui.selectable_value(&mut sp, 0, "default season");
                    for (i, s) in seasons.iter().enumerate() {
                        ui.selectable_value(&mut sp, i + 1, s);
                    }
                });
                if wp != self.world_pick || sp != self.season_pick {
                    self.world_pick = wp;
                    self.season_pick = sp;
                    let season = (sp > 0).then(|| seasons.get(sp - 1).cloned()).flatten();
                    actions.extend(worlds.get(wp).map(|w| UiAction::SwitchWorld(w.clone(), season)));
                }
                ui.label(format!("{} terrain, {} object, {} tree blocks; levels {:?}", self.world.terrain.len(), self.world.objects.len(), self.world.trees.len(), self.world.levels()));
                if let Some(l) = self.world.lodsettings {
                    ui.label(format!("lodsettings: SW {},{}  levels {}..{}", l.south_west.0, l.south_west.1, l.min_level, l.max_level));
                } else {
                    ui.label("no lodsettings file (grid origin taken from the files)");
                }
                ui.separator();
                ui.heading("Levels");
                let mut single = match self.settings.mode {
                    LodMode::Single(l) => Some(l),
                    _ => None,
                };
                ui.horizontal(|ui| {
                    if ui.selectable_label(single.is_none(), "game").clicked() {
                        self.settings.mode = LodMode::Game { distance_mult: 1.0 };
                        single = None;
                    }
                    for l in [4, 8, 16, 32] {
                        if ui.selectable_label(single == Some(l), format!("LOD{l}")).clicked() {
                            self.settings.mode = LodMode::Single(l);
                        }
                    }
                });
                if let LodMode::Game { distance_mult } = &mut self.settings.mode {
                    ui.add(egui::Slider::new(distance_mult, 0.1..=6.0).logarithmic(true).text("switch distance x"));
                }
                ui.separator();
                ui.heading("Layers");
                let l = &mut self.settings.layers;
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut l.terrain, "terrain");
                    ui.checkbox(&mut l.water, "water");
                    ui.checkbox(&mut l.objects, "objects");
                    ui.checkbox(&mut l.tree_billboards, "tree billboards");
                    ui.checkbox(&mut l.grass, "grass");
                    ui.checkbox(&mut l.trees, "classic trees");
                    ui.checkbox(&mut l.large_refs_only, "large refs only");
                });
                ui.separator();
                ui.heading("LODForge Runtime");
                let available = self.scene.runtime.is_some();
                ui.horizontal(|ui| {
                    for src in [crate::runtime::LodSource::Auto, crate::runtime::LodSource::Runtime, crate::runtime::LodSource::Classic] {
                        ui.selectable_value(&mut self.settings.lod_source, src, src.label());
                    }
                })
                .response
                .on_hover_text("Trees and repeated statics as the game draws them with the LODForge Runtime plugin (runtime) or without it (classic: .bto / .btt only). Auto: runtime when the output has its files.");
                let rf = &self.world.runtime;
                if rf.present() {
                    ui.label(format!(
                        "{}: {} trees, {} repeated statics",
                        if self.settings.lod_source.runtime(available) { "drawing runtime LOD" } else { "runtime LOD off" },
                        self.scene.runtime.as_ref().map_or(0, |r| r.trees.len()),
                        self.scene.runtime.as_ref().map_or(0, |r| r.statics.len())
                    ));
                    if rf.dynamic.is_some() || rf.grass.is_some() {
                        ui.label("dynamic LOD (.dyn.bin) and far grass (.lfg) are not drawn");
                    }
                } else {
                    ui.label("classic output (no runtime files)");
                }
                let l = &mut self.settings.layers;
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut l.impostors, "impostors");
                    ui.checkbox(&mut l.tree_meshes, "near tree meshes");
                    ui.checkbox(&mut l.statics, "repeated statics");
                });
                let r = &mut self.settings.runtime;
                ui.checkbox(&mut r.blend_frames, "blend 3 impostor frames").on_hover_text("The shader contract's 3-frame blend instead of the runtime's nearest frame");
                ui.checkbox(&mut r.impostor_tint, "impostor type tint").on_hover_text("Per-type brightness / tint (the runtime cannot apply it yet)");
                ui.add(egui::Slider::new(&mut r.mesh_tier_end, 0.0..=200_000.0).text("mesh tier end (0 = LOD4 distance)"));
                ui.separator();
                ui.heading("Shading");
                egui::ComboBox::from_id_salt("shading").selected_text(self.settings.shading.label()).show_ui(ui, |ui| {
                    for s in Shading::ALL {
                        ui.selectable_value(&mut self.settings.shading, s, s.label());
                    }
                });
                ui.checkbox(&mut self.settings.normal_maps, "normal maps");
                ui.checkbox(&mut self.settings.atmosphere, "weather sky / fog / water")
                    .on_hover_text(format!("{} with {} (free camera)", self.settings.atmosphere_data.weather, self.settings.atmosphere_data.water));
                ui.checkbox(&mut self.settings.snow, "LOD snow / ash")
                    .on_hover_text("The directional snow / ash material the game projects onto objSnow / objAsh shapes");
                let mut alpha_on = self.settings.alpha_override.is_some();
                ui.horizontal(|ui| {
                    ui.checkbox(&mut alpha_on, "force alpha test");
                    let mut v = self.settings.alpha_override.unwrap_or(0.5);
                    if alpha_on {
                        ui.add(egui::Slider::new(&mut v, 0.0..=1.0));
                        self.settings.alpha_override = Some(v);
                    } else {
                        self.settings.alpha_override = None;
                    }
                });
                ui.add(egui::Slider::new(&mut self.settings.sun_azimuth, 0.0..=360.0).text("sun heading"));
                ui.add(egui::Slider::new(&mut self.settings.sun_elevation, 2.0..=90.0).text("sun elevation"));
                ui.add(egui::Slider::new(&mut self.settings.ambient, 0.0..=1.0).text("ambient"));
                ui.checkbox(&mut self.settings.grid, "block outlines");
                ui.checkbox(&mut self.settings.bounds, "selection bounds");
                ui.separator();
                ui.heading("Camera");
                ui.horizontal(|ui| {
                    if ui.selectable_label(!self.in_overview, "free").clicked() {
                        self.in_overview = false;
                    }
                    if ui.selectable_label(self.in_overview, "overview (M)").clicked() {
                        if !self.in_overview {
                            self.fit_overview();
                        }
                        self.in_overview = true;
                    }
                    if ui.button("fit world").clicked() {
                        self.fit_camera();
                    }
                });
                ui.monospace(self.cam.format());
                ui.add(egui::Slider::new(&mut self.cam.fov, 20.0..=120.0).text("fov"));
                ui.add(egui::Slider::new(&mut self.speed, tunables::SPEED_RANGE.0..=tunables::SPEED_RANGE.1).logarithmic(true).text("speed"));
                ui.horizontal(|ui| {
                    if ui.button("copy camera").clicked() {
                        actions.push(UiAction::Copy(self.cam.format()));
                    }
                    ui.add(egui::TextEdit::singleline(&mut self.goto).hint_text("x,y,z[,yaw,pitch]").desired_width(150.0));
                    if ui.button("go").clicked()
                        && let Some(c) = FreeCam::parse(&self.goto)
                    {
                        self.cam.pos = c.pos;
                        if self.goto.split(',').count() >= 5 {
                            self.cam.yaw = c.yaw;
                            self.cam.pitch = c.pitch;
                        }
                        self.in_overview = false;
                    }
                });
                ui.separator();
                ui.heading("Checks");
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.scene.done && self.checks.is_none(), egui::Button::new("run checks (C)")).clicked() {
                        self.run_checks();
                    }
                    if ui.button("screenshot (F12)").clicked() {
                        self.screenshot = true;
                    }
                });
                if let Some(r) = &self.report {
                    ui.label(format!("{} errors, {} warnings, {} notes ({:.1} s)", r.summary.errors, r.summary.warnings, r.summary.infos, self.report_secs));
                }
                if self.checks.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("running the checks");
                    });
                }
                if let Some(c) = &self.cache {
                    let missing = c.missing_count();
                    if missing > 0 {
                        ui.colored_label(color(tunables::COLOR_MISSING), format!("{missing} textures missing"));
                    }
                }
                if !self.scene.messages.is_empty() {
                    ui.collapsing(format!("loader messages ({})", self.scene.messages.len()), |ui| {
                        for m in &self.scene.messages {
                            ui.label(m);
                        }
                    });
                }
                ui.separator();
                ui.collapsing("Help (F1)", |ui| {
                    ui.label("Right mouse: look. W A S D: move, Q/E: down/up, Shift: fast, Ctrl: slow, wheel: speed.");
                    ui.label("Left click: pick a shape. F: fly to the selection. Esc: clear.");
                    ui.label("M: top-down overview (drag to pan, wheel to zoom, double-click to drop the camera).");
                    ui.label("1-4: one LOD level. G: the game's arrangement. C: run checks. F12: screenshot.");
                });
            });
        });
    }

    pub(super) fn selection_panel(&self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        if let Some(h) = self.selection {
            egui::SidePanel::right("selection")
                .resizable(true)
                .default_width(360.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.heading("Selection");
                        let Some(q) = self.scene.quads.get(h.quad) else {
                            return;
                        };
                        let Some(sh) = q.shapes.get(h.shape) else {
                            return;
                        };
                        let cpu = &q.data.shapes[sh.cpu];
                        let m = &cpu.material;
                        ui.monospace(&q.data.path);
                        egui::Grid::new("sel")
                            .num_columns(2)
                            .striped(true)
                            .show(ui, |ui| {
                                let row = |ui: &mut egui::Ui, k: &str, v: String| {
                                    ui.label(k);
                                    ui.label(v);
                                    ui.end_row();
                                };
                                row(
                                    ui,
                                    "block",
                                    format!(
                                        "LOD{} {},{}",
                                        q.data.quad.level, q.data.quad.x, q.data.quad.y
                                    ),
                                );
                                row(
                                    ui,
                                    "shape",
                                    format!(
                                        "[{}] {}",
                                        cpu.block,
                                        if m.name.is_empty() {
                                            "(unnamed)"
                                        } else {
                                            &m.name
                                        }
                                    ),
                                );
                                row(
                                    ui,
                                    "kind",
                                    format!(
                                        "{}{}",
                                        cpu.kind.label(),
                                        if m.large_ref { ", large reference" } else { "" }
                                    ),
                                );
                                row(
                                    ui,
                                    "geometry",
                                    format!(
                                        "{} vertices, {} triangles{}",
                                        cpu.vertex_count(),
                                        cpu.triangle_count(),
                                        if cpu.segments.is_empty() {
                                            String::new()
                                        } else {
                                            format!(", {} segments", cpu.segments.len())
                                        }
                                    ),
                                );
                                row(
                                    ui,
                                    "hit",
                                    format!(
                                        "triangle {} at {:.0},{:.0},{:.0}",
                                        h.triangle, h.point[0], h.point[1], h.point[2]
                                    ),
                                );
                                row(
                                    ui,
                                    "shader",
                                    format!(
                                        "{} type {}, flags {:#010x} / {:#010x}",
                                        if m.effect { "effect" } else { "lighting" },
                                        m.shader_type,
                                        m.flags1,
                                        m.flags2
                                    ),
                                );
                                row(
                                    ui,
                                    "alpha",
                                    format!(
                                        "{}{}{}",
                                        if m.alpha_test {
                                            format!("test > {}", m.threshold)
                                        } else {
                                            "no test".into()
                                        },
                                        if m.alpha_blend { ", blend" } else { "" },
                                        if m.double_sided { ", double-sided" } else { "" }
                                    ),
                                );
                                row(
                                    ui,
                                    "vertex colours",
                                    format!(
                                        "{}{}",
                                        if m.vertex_colors {
                                            "shader on"
                                        } else {
                                            "shader off"
                                        },
                                        if cpu.colors.is_empty() {
                                            ""
                                        } else {
                                            ", present"
                                        }
                                    ),
                                );
                                if m.own_emit || m.glow_map {
                                    row(
                                        ui,
                                        "emissive",
                                        format!(
                                            "{:?} x {}{}",
                                            m.emissive,
                                            m.emissive_multiple,
                                            if m.glow_map { ", glow map" } else { "" }
                                        ),
                                    );
                                }
                                if m.uv_scale != [1.0, 1.0] || m.uv_offset != [0.0, 0.0] {
                                    row(
                                        ui,
                                        "uv transform",
                                        format!("scale {:?} offset {:?}", m.uv_scale, m.uv_offset),
                                    );
                                }
                                row(
                                    ui,
                                    "bound sphere",
                                    format!(
                                        "{:.0},{:.0},{:.0} r {:.0}",
                                        cpu.bound_center[0],
                                        cpu.bound_center[1],
                                        cpu.bound_center[2],
                                        cpu.bound_radius
                                    ),
                                );
                                row(
                                    ui,
                                    "vertex box",
                                    format!(
                                        "{:.0},{:.0},{:.0} .. {:.0},{:.0},{:.0}",
                                        cpu.aabb.min[0],
                                        cpu.aabb.min[1],
                                        cpu.aabb.min[2],
                                        cpu.aabb.max[0],
                                        cpu.aabb.max[1],
                                        cpu.aabb.max[2]
                                    ),
                                );
                                if let Some(b) = cpu.multibound {
                                    row(
                                        ui,
                                        "multibound",
                                        format!(
                                            "{:.0},{:.0},{:.0} .. {:.0},{:.0},{:.0}",
                                            b.min[0],
                                            b.min[1],
                                            b.min[2],
                                            b.max[0],
                                            b.max[1],
                                            b.max[2]
                                        ),
                                    );
                                }
                            });
                        ui.separator();
                        ui.label("Textures");
                        let files = self.cfg.files.clone();
                        let names = [
                            "diffuse",
                            "normal",
                            "glow",
                            "parallax/height",
                            "env",
                            "env mask",
                            "multilayer/inner",
                            "specular/subsurface",
                            "backlight",
                        ];
                        let mut shown = false;
                        for (i, t) in m.textures.iter().enumerate() {
                            if t.trim().is_empty() {
                                continue;
                            }
                            shown = true;
                            let n = crate::files::normalize(t);
                            match files.origin(&n) {
                                Some(o) => {
                                    ui.label(format!(
                                        "{}: {t}",
                                        names.get(i).copied().unwrap_or("slot")
                                    ));
                                    ui.small(format!("   from {o}"));
                                }
                                None => {
                                    ui.colored_label(
                                        color(tunables::COLOR_MISSING),
                                        format!(
                                            "{}: {t}  MISSING",
                                            names.get(i).copied().unwrap_or("slot")
                                        ),
                                    );
                                }
                            }
                        }
                        if cpu.kind == crate::mesh::ShapeKind::Terrain {
                            let (d, n) = self.world.terrain_textures(files.as_ref(), &q.data.quad);
                            for (label, p) in [("terrain diffuse", d), ("terrain normal", n)] {
                                if files.exists(&p) {
                                    ui.label(format!("{label}: {p}"));
                                } else {
                                    ui.colored_label(
                                        color(tunables::COLOR_MISSING),
                                        format!("{label}: {p}  MISSING"),
                                    );
                                }
                            }
                            shown = true;
                        }
                        if !shown {
                            ui.label("(none)");
                        }
                        if let Some(d) = &sh.textures.diffuse {
                            ui.small(format!(
                                "GPU diffuse {}x{}, {} mips{}, {:?}",
                                d.width,
                                d.height,
                                d.mips,
                                if d.dropped > 0 {
                                    format!(" ({} dropped)", d.dropped)
                                } else {
                                    String::new()
                                },
                                d.format
                            ));
                        }
                        ui.separator();
                        ui.horizontal(|ui| {
                            if ui.button("fly to (F)").clicked() {
                                actions.push(UiAction::FlyTo(h.point));
                            }
                            if ui.button("copy path").clicked() {
                                actions.push(UiAction::Copy(q.data.path.clone()));
                            }
                            if ui.button("clear (Esc)").clicked() {
                                actions.push(UiAction::ClearSelection);
                            }
                        });
                    });
                });
        }
    }

    pub(super) fn issues_panel(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        if let Some(r) = &self.report {
            egui::TopBottomPanel::bottom("issues")
                .resizable(true)
                .default_height(220.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading(format!(
                            "Issues: {} errors, {} warnings, {} notes",
                            r.summary.errors, r.summary.warnings, r.summary.infos
                        ));
                        ui.separator();
                        for s in [Severity::Error, Severity::Warning, Severity::Info] {
                            if ui
                                .selectable_label(self.issue_min == s, s.label())
                                .clicked()
                            {
                                self.issue_min = s;
                            }
                        }
                        ui.separator();
                        ui.label("kind filter");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.issue_kind).desired_width(140.0),
                        );
                        if ui.button("save JSON").clicked() {
                            let p = self.cfg.screenshot_dir.join(format!(
                                "lodforge-check-{}{}.json",
                                r.world,
                                r.season
                                    .as_ref()
                                    .map(|s| format!("-{s}"))
                                    .unwrap_or_default()
                            ));
                            match serde_json::to_vec_pretty(r)
                                .map_err(|e| e.to_string())
                                .and_then(|b| std::fs::write(&p, b).map_err(|e| e.to_string()))
                            {
                                Ok(()) => self.status = format!("wrote {}", p.display()),
                                Err(e) => self.status = format!("saving {}: {e}", p.display()),
                            }
                        }
                    });
                    let kind = self.issue_kind.to_ascii_lowercase();
                    let shown: Vec<&checks::Issue> = r
                        .issues
                        .iter()
                        .filter(|i| {
                            i.severity >= self.issue_min
                                && (kind.is_empty() || i.kind.contains(&kind))
                        })
                        .take(tunables::MAX_ISSUE_ROWS)
                        .collect();
                    // Only the rows in view are laid out (a horizontal row is one widget high).
                    let row_height = ui.spacing().interact_size.y;
                    egui::ScrollArea::vertical().show_rows(ui, row_height, shown.len(), |ui, rows| {
                        for issue in &shown[rows] {
                            let severity_color = match issue.severity {
                                Severity::Error => color(tunables::COLOR_ERROR),
                                Severity::Warning => color(tunables::COLOR_WARNING),
                                Severity::Info => egui::Color32::GRAY,
                            };
                            ui.horizontal(|ui| {
                                ui.colored_label(severity_color, issue.kind);
                                if let Some(p) = issue.position
                                    && ui.small_button("go").clicked()
                                {
                                    actions.push(UiAction::FlyTo(p));
                                }
                                ui.label(&issue.message);
                            });
                        }
                    });
                });
        }
    }
}
