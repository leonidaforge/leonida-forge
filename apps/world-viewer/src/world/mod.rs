//! The supported World Viewer: a native-data scene with free-flight navigation.

mod area;
mod camera;
mod content;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use glam::Vec3;
use gpui::{
    App, Bounds, Context, DevicePixels, DispatchPhase, FocusHandle, KeyDownEvent, KeyUpEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, RenderImage,
    ScrollEvent, ScrollHandle, Size, Task, Window, canvas, div, prelude::*, px, rgb, size,
};
use image::{Frame as ImageFrame, RgbaImage};
use lforge_renderer::{Background, CameraView, Frame, Renderer};
use lforge_world_runtime::{LoadError, ProbeStatus, WorldScene, load};

use crate::text_field::TextField;
use crate::{theme, ui};

use area::{AreaConfig, format_scopes, neutral_scene, parse_coordinate, parse_scopes};
pub(crate) use area::{ConfigSource, WorldViewerConfig};
use camera::{FreeCamera, MoveKey};
use content::{ManualContent, MapFact, SetChoice};

const SIDEBAR_WIDTH: f32 = 360.0;
const TICK: Duration = Duration::from_millis(16);

#[derive(Default)]
struct LoadGate {
    next: u64,
    active: Option<u64>,
}

impl LoadGate {
    fn begin(&mut self) -> u64 {
        self.next = self.next.wrapping_add(1);
        self.active = Some(self.next);
        self.next
    }

    fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn accepts(&self, generation: u64) -> bool {
        self.active == Some(generation)
    }

    fn finish(&mut self, generation: u64) {
        if self.accepts(generation) {
            self.active = None;
        }
    }
}

/// At most one render request is in flight. Requests that arrive meanwhile
/// collapse into the next frame instead of filling an unbounded channel.
#[derive(Default)]
struct FrameGate {
    pending: bool,
    dirty: bool,
}

impl FrameGate {
    fn begin(&mut self) -> bool {
        if self.pending {
            self.dirty = true;
            return false;
        }
        self.pending = true;
        true
    }

    /// Clears the in-flight request and reports whether another frame is
    /// already waiting for the renderer.
    fn complete(&mut self) -> bool {
        self.pending = false;
        std::mem::take(&mut self.dirty)
    }

    fn reset(&mut self) {
        self.pending = false;
        self.dirty = false;
    }
}

#[derive(Clone, Debug, Default)]
struct LoadSummary {
    selected: usize,
    placed: usize,
    skipped_dictionary: usize,
    skipped_unresolved: usize,
    skipped_asset: usize,
    unique_assets: usize,
    terrain_instances: usize,
    meshes: u64,
    materials: u64,
    vertices: u64,
    triangles: u64,
    texture_slots: u64,
    partial: bool,
    content_mode: &'static str,
    requested_sets: Vec<u32>,
    conditional_maps: usize,
    content_sets: usize,
    excluded_entities: usize,
    /// Placement maps the probes decoded, and the number their scopes hold.
    maps_decoded: usize,
    maps_in_scope: usize,
    map_budget: usize,
}

impl LoadSummary {
    fn from_scene(scene: &WorldScene) -> Self {
        let mut content_mode = "streamed";
        let mut requested_sets = Vec::new();
        let mut conditional_maps = 0;
        let mut content_sets = std::collections::BTreeSet::new();
        let mut excluded_entities = 0;
        let mut maps_decoded = 0;
        let mut maps_in_scope = 0;
        let mut map_budget = 0;
        for report in &scene.reports {
            content_mode = report.composition.mode;
            requested_sets = report.composition.requested_sets.clone();
            conditional_maps += report.composition.maps_conditional;
            excluded_entities += report.composition.excluded_entities;
            maps_decoded += report.composition.maps_decoded;
            maps_in_scope += report.composition.maps_in_scope;
            map_budget = map_budget.max(report.composition.map_budget);
            content_sets.extend(report.composition.content_sets.iter().map(|set| set.name));
        }
        Self {
            selected: scene.counts.selected,
            placed: scene.counts.placed,
            skipped_dictionary: scene.counts.skipped_dictionary,
            skipped_unresolved: scene.counts.skipped_unresolved,
            skipped_asset: scene.counts.skipped_asset,
            unique_assets: scene.counts.unique_assets,
            terrain_instances: scene.counts.terrain_instances,
            meshes: scene.counts.scene_meshes,
            materials: scene.counts.scene_materials,
            vertices: scene.counts.scene_vertices,
            triangles: scene.counts.scene_triangles,
            texture_slots: scene.counts.scene_textures,
            partial: scene.counts.skipped_asset > 0
                || scene
                    .reports
                    .iter()
                    .any(|report| report.status != ProbeStatus::Complete),
            content_mode,
            requested_sets,
            conditional_maps,
            content_sets: content_sets.len(),
            excluded_entities,
            maps_decoded,
            maps_in_scope,
            map_budget,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading,
    Cancelling,
    Ready,
    Failed,
}

struct RenderRequest {
    generation: u64,
    size: Size<DevicePixels>,
    view: CameraView,
}

enum RenderResponse {
    Ready(u64, String),
    Frame(u64, Frame),
    Failed(u64, String),
}

pub struct WorldViewer {
    source: ConfigSource,
    config: WorldViewerConfig,
    area: AreaConfig,
    default_area: AreaConfig,
    placement_scope: gpui::Entity<TextField>,
    terrain_scope: gpui::Entity<TextField>,
    area_center: gpui::Entity<TextField>,
    placement_radius: gpui::Entity<TextField>,
    terrain_radius: gpui::Entity<TextField>,
    camera_coordinate: gpui::Entity<TextField>,
    sidebar_scroll: ScrollHandle,
    textures: bool,
    content: ManualContent,
    choices: Vec<SetChoice>,
    content_dirty: bool,
    camera: FreeCamera,
    keys: HashSet<MoveKey>,
    fast: bool,
    looking: bool,
    last_look: Option<Point<Pixels>>,
    size: Size<DevicePixels>,
    image: Option<Arc<RenderImage>>,
    stale_images: Vec<Arc<RenderImage>>,
    status: String,
    detail: Option<String>,
    phase: Phase,
    loads: LoadGate,
    cancel_requested: bool,
    load_cancel: Option<Arc<AtomicBool>>,
    render_generation: u64,
    render_tx: Option<mpsc::Sender<RenderRequest>>,
    render_poll: Option<Task<()>>,
    frames: FrameGate,
    last_tick: Instant,
    focus_handle: FocusHandle,
    _ticker: Task<()>,
}

impl WorldViewer {
    pub(crate) fn new(source: ConfigSource, cx: &mut Context<Self>) -> Self {
        let config = source.current();
        let default_area = source.area(&config);
        let area = default_area.clone();
        let content = ManualContent::from_selection(&area.content);
        let placement_scope = text_field(cx, &format_scopes(&area.placement_scopes));
        let terrain_scope = text_field(cx, &format_scopes(&area.terrain_scopes));
        let area_center = text_field(cx, &format_center(area.center));
        let placement_radius = text_field(cx, &format!("{:.1}", area.placement_radius));
        let terrain_radius = text_field(cx, &format!("{:.1}", area.terrain_radius));
        let camera_coordinate = text_field(cx, &format_center(area.center));
        let focus_handle = cx.focus_handle();
        let textures = source.textures();
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    return;
                }
            }
        });
        let mut this = Self {
            source,
            config,
            area,
            default_area,
            placement_scope,
            terrain_scope,
            area_center,
            placement_radius,
            terrain_radius,
            camera_coordinate,
            sidebar_scroll: ScrollHandle::new(),
            textures,
            content,
            choices: Vec::new(),
            content_dirty: false,
            camera: FreeCamera::looking_at(Vec3::ZERO, Vec3::ZERO),
            keys: HashSet::new(),
            fast: false,
            looking: false,
            last_look: None,
            size: Size::default(),
            image: None,
            stale_images: Vec::new(),
            status: "Preparing World Viewer…".into(),
            detail: None,
            phase: Phase::Idle,
            loads: LoadGate::default(),
            cancel_requested: false,
            load_cancel: None,
            render_generation: 0,
            render_tx: None,
            render_poll: None,
            frames: FrameGate::default(),
            last_tick: Instant::now(),
            focus_handle,
            _ticker: ticker,
        };
        if this.config.game_root.is_some() && this.config.executable.is_some() {
            this.start_load(cx);
        } else {
            this.phase = Phase::Failed;
            this.status = "World Viewer needs a game installation.".into();
            this.detail = Some(
                "Select the GTA VI folder and executable in the main window, then Retry.".into(),
            );
        }
        this
    }

    pub(crate) fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        if !self.keys.is_empty() {
            self.camera.move_by(&self.keys, self.fast, dt);
            self.request_frame();
            cx.notify();
        }
    }

    fn read_area(&self, cx: &Context<Self>) -> Result<AreaConfig, String> {
        let placement_radius = self
            .placement_radius
            .read(cx)
            .text()
            .trim()
            .parse::<f32>()
            .map_err(|_| "Enter a placement radius.")?;
        let terrain_radius = self
            .terrain_radius
            .read(cx)
            .text()
            .trim()
            .parse::<f32>()
            .map_err(|_| "Enter a terrain radius.")?;
        AreaConfig {
            placement_scopes: parse_scopes(self.placement_scope.read(cx).text()),
            terrain_scopes: parse_scopes(self.terrain_scope.read(cx).text()),
            center: parse_coordinate(self.area_center.read(cx).text())?,
            placement_radius,
            terrain_radius,
            map_budget: self.area.map_budget,
            content: self.content.selection(),
        }
        .validated()
    }

    fn set_area_fields(&self, area: &AreaConfig, cx: &mut Context<Self>) {
        self.placement_scope.update(cx, |field, cx| {
            field.set_text(format_scopes(&area.placement_scopes), cx)
        });
        self.terrain_scope.update(cx, |field, cx| {
            field.set_text(format_scopes(&area.terrain_scopes), cx)
        });
        self.area_center.update(cx, |field, cx| {
            field.set_text(format_center(area.center), cx)
        });
        self.placement_radius.update(cx, |field, cx| {
            field.set_text(format!("{:.1}", area.placement_radius), cx)
        });
        self.terrain_radius.update(cx, |field, cx| {
            field.set_text(format!("{:.1}", area.terrain_radius), cx)
        });
        self.camera_coordinate.update(cx, |field, cx| {
            field.set_text(format_center(area.center), cx)
        });
    }

    fn start_load(&mut self, cx: &mut Context<Self>) {
        if self.loads.is_active() {
            self.detail = Some("Cancel the current load before requesting another area.".into());
            cx.notify();
            return;
        }
        let area = match self.read_area(cx) {
            Ok(area) => area,
            Err(error) => {
                self.status = "Area request is invalid.".into();
                self.detail = Some(error);
                cx.notify();
                return;
            }
        };
        let request = match area.build_request(&self.config, self.textures) {
            Ok(request) => request,
            Err(error) => {
                self.phase = Phase::Failed;
                self.status = "World Viewer cannot load the selected installation.".into();
                self.detail = Some(error);
                cx.notify();
                return;
            }
        };

        // A set inventory describes the maps of one scope. A new scope gives a
        // new inventory, so the old one MUST NOT stand in for it.
        if area.placement_scopes != self.area.placement_scopes
            || area.terrain_scopes != self.area.terrain_scopes
        {
            self.choices.clear();
        }
        self.area = area;
        let generation = self.loads.begin();
        self.cancel_requested = false;
        self.phase = Phase::Loading;
        self.image = None;
        self.render_tx = None;
        self.render_poll = None;
        self.frames.reset();
        self.status = "Loading native world data…".into();
        self.detail = Some(format!(
            "Placement radius {:.0} · terrain radius {:.0} · HD terrain only",
            self.area.placement_radius, self.area.terrain_radius
        ));
        cx.notify();

        let cancel = Arc::new(AtomicBool::new(false));
        self.load_cancel = Some(cancel.clone());
        let work = cx.background_spawn(async move { load(&request, &cancel) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| this.finish_load(generation, result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_load(
        &mut self,
        generation: u64,
        result: Result<WorldScene, LoadError>,
        cx: &mut Context<Self>,
    ) {
        if !self.loads.accepts(generation) {
            return;
        }
        self.loads.finish(generation);
        self.load_cancel = None;
        if self.cancel_requested || matches!(result, Err(LoadError::Cancelled)) {
            self.cancel_requested = false;
            self.phase = Phase::Idle;
            self.status = "World load cancelled.".into();
            self.detail = None;
            self.image = None;
            cx.notify();
            return;
        }
        match result {
            Ok(loaded) => {
                let summary = LoadSummary::from_scene(&loaded);
                self.choices = set_choices(&loaded);
                self.content_dirty = false;
                let scene = if self.textures {
                    loaded.scene
                } else {
                    neutral_scene(loaded.scene)
                };
                let center = self.area.center;
                let target = Vec3::from_array(center);
                let offset = Vec3::new(
                    self.area.placement_radius.max(8.0),
                    self.area.placement_radius.max(8.0),
                    self.area.placement_radius.max(6.0) * 0.7,
                );
                self.camera = FreeCamera::looking_at(target + offset, target);
                self.camera.speed = (self.area.placement_radius.max(self.area.terrain_radius)
                    * 0.5)
                    .clamp(10.0, 100.0);
                self.camera_coordinate.update(cx, |field, cx| {
                    field.set_text(format_vec(self.camera.position), cx)
                });
                let partial = if summary.partial {
                    "Partial scope · "
                } else {
                    ""
                };
                let assets = if summary.skipped_asset > 0 {
                    format!(" · {} assets skipped", summary.skipped_asset)
                } else {
                    String::new()
                };
                let content = if summary.content_mode == "all" {
                    " · all content".to_string()
                } else if summary.conditional_maps > 0 {
                    let chosen = if summary.requested_sets.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " · sets {}",
                            summary
                                .requested_sets
                                .iter()
                                .map(|name| format!("0x{name:08x}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    format!(
                        " · {} content{chosen}, {} conditional maps in {} sets",
                        summary.content_mode, summary.conditional_maps, summary.content_sets
                    )
                } else {
                    format!(" · {} content", summary.content_mode)
                };
                let excluded = if summary.excluded_entities > 0 {
                    format!(
                        " · {} conditional entities in radius excluded",
                        summary.excluded_entities
                    )
                } else {
                    String::new()
                };
                // The status line survives the render, so the map coverage
                // belongs here: a budget that stopped short of a scope has to
                // stay visible.
                let maps = if summary.maps_decoded < summary.maps_in_scope {
                    format!(
                        " · {} of {} maps (budget {})",
                        summary.maps_decoded, summary.maps_in_scope, summary.map_budget
                    )
                } else {
                    format!(" · {} maps", summary.maps_in_scope)
                };
                self.status = format!(
                    "{partial}{}/{} selected · {} terrain · {} unsupported · {} unresolved{assets}{maps}{content}{excluded}",
                    summary.placed,
                    summary.selected,
                    summary.terrain_instances,
                    summary.skipped_dictionary,
                    summary.skipped_unresolved
                );
                self.detail = Some(format!(
                    "{} unique assets · {} meshes · {} materials · {} texture slots · {} vertices · {} triangles",
                    summary.unique_assets,
                    summary.meshes,
                    summary.materials,
                    summary.texture_slots,
                    summary.vertices,
                    summary.triangles,
                ));
                self.phase = Phase::Ready;
                self.image = None;
                self.spawn_render(Arc::new(scene), generation, cx);
            }
            Err(error) => {
                self.phase = Phase::Failed;
                self.status = "World load failed.".into();
                self.detail = Some(error.to_string());
                self.image = None;
                cx.notify();
            }
        }
    }

    fn cancel_load(&mut self, cx: &mut Context<Self>) {
        if !self.loads.is_active() || self.cancel_requested {
            return;
        }
        self.cancel_requested = true;
        self.phase = Phase::Cancelling;
        self.status = "Cancelling world load…".into();
        if let Some(cancel) = &self.load_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        cx.notify();
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        if self.loads.is_active() {
            self.detail = Some("The current load is still running.".into());
            cx.notify();
            return;
        }
        self.config = self.source.current();
        let old = self.default_area.clone();
        let current_placement = parse_scopes(self.placement_scope.read(cx).text());
        let current_terrain = parse_scopes(self.terrain_scope.read(cx).text());
        if current_placement == old.placement_scopes && current_terrain == old.terrain_scopes {
            self.default_area = self.source.area(&self.config);
            self.area = self.default_area.clone();
            self.set_area_fields(&self.default_area.clone(), cx);
        }
        self.start_load(cx);
    }

    fn spawn_render(
        &mut self,
        scene: Arc<lforge_scene::Scene>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let (tx, rx) = mpsc::channel::<RenderRequest>();
        let (response_tx, response_rx) = mpsc::channel::<RenderResponse>();
        let thread_generation = generation;
        if let Err(error) = std::thread::Builder::new()
            .name("world-viewer-render".into())
            .spawn(move || render_loop(scene, rx, response_tx, thread_generation))
        {
            self.phase = Phase::Failed;
            self.status = "Renderer thread failed to start.".into();
            self.detail = Some(error.to_string());
            self.frames.reset();
            cx.notify();
            return;
        }
        self.render_generation = generation;
        self.render_tx = Some(tx);
        self.frames.reset();
        let poll_generation = generation;
        let poll = cx.spawn(async move |this, cx| {
            loop {
                loop {
                    let response = match response_rx.try_recv() {
                        Ok(response) => response,
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            this.update(cx, |this, cx| {
                                if this.render_generation == poll_generation
                                    && this.render_tx.is_some()
                                {
                                    this.phase = Phase::Failed;
                                    this.status = "Renderer stopped.".into();
                                    this.detail = Some(
                                        "The render thread ended before the window closed.".into(),
                                    );
                                    this.render_tx = None;
                                    this.image = None;
                                    this.frames.reset();
                                    cx.notify();
                                }
                            })
                            .ok();
                            return;
                        }
                    };
                    let result = match response {
                        RenderResponse::Ready(generation, adapter) => {
                            this.update(cx, |this, cx| {
                                if this.render_generation == generation {
                                    this.detail = Some(format!("Renderer ready: {adapter}"));
                                    cx.notify();
                                }
                                Ok::<(), ()>(())
                            })
                        }
                        RenderResponse::Frame(generation, frame) => this.update(cx, |this, cx| {
                            if this.render_generation == generation {
                                let image = to_render_image(frame);
                                this.stale_images.extend(this.image.replace(image));
                                if this.frames.complete() {
                                    this.request_frame();
                                }
                                cx.notify();
                            }
                            Ok::<(), ()>(())
                        }),
                        RenderResponse::Failed(generation, error) => this.update(cx, |this, cx| {
                            if this.render_generation == generation {
                                this.phase = Phase::Failed;
                                this.status = "Renderer failed.".into();
                                this.detail = Some(error);
                                this.render_tx = None;
                                this.image = None;
                                this.frames.reset();
                                cx.notify();
                            }
                            Ok::<(), ()>(())
                        }),
                    };
                    if result.is_err() {
                        return;
                    }
                }
                cx.background_executor().timer(TICK).await;
            }
        });
        self.render_poll = Some(poll);
        self.request_frame();
        cx.notify();
    }

    fn request_frame(&mut self) {
        if self.size.width.0 <= 0 || self.size.height.0 <= 0 {
            return;
        }
        let Some(tx) = self.render_tx.clone() else {
            return;
        };
        if !self.frames.begin() {
            return;
        }
        let width = self.size.width.0.max(1) as u32;
        let height = self.size.height.0.max(1) as u32;
        if tx
            .send(RenderRequest {
                generation: self.render_generation,
                size: self.size,
                view: self.camera.camera_view(width as f32 / height as f32),
            })
            .is_err()
        {
            self.frames.reset();
            self.render_tx = None;
        }
    }

    fn resize(&mut self, size: Size<DevicePixels>) {
        if self.size == size {
            return;
        }
        self.size = size;
        self.request_frame();
    }

    fn begin_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_motion();
        self.looking = true;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn end_look(&mut self, cx: &mut Context<Self>) {
        self.looking = false;
        self.last_look = None;
        cx.notify();
    }

    fn mouse_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.looking {
            return;
        }
        if let Some(last) = self.last_look {
            self.camera.orbit(
                f32::from(position.x - last.x),
                f32::from(position.y - last.y),
            );
            self.request_frame();
            cx.notify();
        }
        self.last_look = Some(position);
    }

    fn scroll(&mut self, event: &ScrollEvent, window: &Window, cx: &mut Context<Self>) {
        let delta = f32::from(event.delta.pixel_delta(window.line_height()).y);
        self.camera.change_speed(delta);
        self.request_frame();
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &Window, cx: &mut Context<Self>) {
        if self.typing(window, cx) {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "shift" {
            self.fast = true;
            return;
        }
        if let Some(movement) = MoveKey::from_key(key) {
            self.keys.insert(movement);
            self.fast = event.keystroke.modifiers.shift;
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent, window: &Window, cx: &mut Context<Self>) {
        if self.typing(window, cx) {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "shift" {
            self.fast = false;
            return;
        }
        if let Some(movement) = MoveKey::from_key(key) {
            self.keys.remove(&movement);
            self.fast = event.keystroke.modifiers.shift;
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn typing(&self, window: &Window, cx: &Context<Self>) -> bool {
        [
            &self.placement_scope,
            &self.terrain_scope,
            &self.area_center,
            &self.placement_radius,
            &self.terrain_radius,
            &self.camera_coordinate,
        ]
        .iter()
        .any(|field| field.read(cx).is_focused(window))
    }

    fn clear_motion(&mut self) {
        self.keys.clear();
        self.fast = false;
        self.looking = false;
        self.last_look = None;
    }

    fn go_to_coordinate(&mut self, cx: &mut Context<Self>) {
        match parse_coordinate(self.camera_coordinate.read(cx).text()) {
            Ok(position) => {
                self.camera.go_to(Vec3::from_array(position));
                self.status = "Camera moved; Go does not load geometry.".into();
                self.detail = Some(
                    "Press Load Area after changing the scope and centre to request native geometry."
                        .into(),
                );
                self.request_frame();
                cx.notify();
            }
            Err(error) => {
                self.detail = Some(error);
                cx.notify();
            }
        }
    }

    fn toggle_textures(&mut self, cx: &mut Context<Self>) {
        if self.loads.is_active() {
            self.detail = Some("Wait for the current load before changing texture mode.".into());
            cx.notify();
            return;
        }
        self.textures = !self.textures;
        self.start_load(cx);
    }

    fn set_content(&mut self, manual: ManualContent, cx: &mut Context<Self>) {
        if self.loads.is_active() {
            self.detail = Some("Cancel the current load before changing content sets.".into());
            cx.notify();
            return;
        }
        if self.content == manual {
            return;
        }
        self.content = manual;
        self.content_dirty = true;
        cx.notify();
    }

    fn toggle_content_set(&mut self, name: u32, cx: &mut Context<Self>) {
        let mut manual = self.content.clone();
        manual.toggle(name);
        self.set_content(manual, cx);
    }

    /// One row per content set the loaded area presents. A set that several
    /// maps carry is one control, because the stored name is all the maps of
    /// that set have in common.
    fn content_section(&self, cx: &Context<Self>) -> impl IntoElement {
        let loading = matches!(self.phase, Phase::Loading | Phase::Cancelling);
        let mut body = div().flex().flex_col();
        if loading {
            body = body.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Content sets are fixed while a load runs."),
            );
        } else {
            body = body.child(
                div()
                    .flex()
                    .gap_2()
                    .px_3()
                    .pb_2()
                    .child(ui::button("content-base", "Base preview").on_click(
                        cx.listener(|this, _, _, cx| this.set_content(ManualContent::Base, cx)),
                    ))
                    .child(ui::button("content-all", "All content").on_click(
                        cx.listener(|this, _, _, cx| this.set_content(ManualContent::All, cx)),
                    )),
            );
        }
        if !self.choices.is_empty() || self.phase == Phase::Ready {
            body = body.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_xs()
                    .text_color(rgb(theme::TEXT))
                    .child(content::summary(&self.content, &self.choices)),
            );
        }
        if self.content_dirty {
            body = body.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_xs()
                    .text_color(rgb(theme::ACCENT))
                    .child("Selection changed · press Load Area to apply it."),
            );
        }
        if self.choices.is_empty() {
            body = body.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(match self.phase {
                        Phase::Ready => "This area has no conditional maps.",
                        _ => "Load an area to list the sets its maps carry.",
                    }),
            );
            return body;
        }
        for choice in &self.choices {
            let selected = self.content.is_selected(choice.name);
            let name = choice.name;
            let members = if choice.hidden > 0 {
                format!("{} +{} more", choice.members.join(", "), choice.hidden)
            } else {
                choice.members.join(", ")
            };
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .pb_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(if loading {
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_DISABLED))
                                    .child(if selected { "Included" } else { "Excluded" })
                                    .into_any_element()
                            } else {
                                ui::button(
                                    format!("content-set-{name:08x}"),
                                    if selected {
                                        "Exclude set"
                                    } else {
                                        "Include set"
                                    },
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_content_set(name, cx)
                                }))
                                .into_any_element()
                            })
                            .child(div().text_xs().child(format!("0x{name:08x}")))
                            .child(div().text_xs().text_color(rgb(theme::TEXT_MUTED)).child(
                                format!(
                                    "{} {} · {} {}",
                                    choice.maps,
                                    if choice.maps == 1 { "map" } else { "maps" },
                                    choice.entities,
                                    if choice.entities == 1 {
                                        "entity"
                                    } else {
                                        "entities"
                                    }
                                ),
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(members),
                    ),
            );
        }
        body
    }

    fn viewport(&self, cx: &Context<Self>) -> impl IntoElement {
        let message = match self.phase {
            Phase::Loading => Some("Loading native world data…".to_string()),
            Phase::Cancelling => Some("Cancelling world load…".to_string()),
            Phase::Failed => Some(
                self.detail
                    .clone()
                    .unwrap_or_else(|| "World Viewer is not available.".into()),
            ),
            Phase::Idle if self.image.is_none() => Some("No world area is loaded.".to_string()),
            Phase::Idle | Phase::Ready => None,
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.clear_motion();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.begin_look(window, cx);
                    this.last_look = Some(event.position);
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| this.end_look(cx)),
            )
            .on_scroll(cx.listener(|this, event, window, cx| this.scroll(event, window, cx)))
            .child(viewport_canvas(cx.entity(), self.image.clone()))
            .children(message.map(|message| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .text_center()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(message)
            }))
    }

    fn sidebar(&self, cx: &Context<Self>) -> impl IntoElement {
        let position = format_vec(self.camera.position);
        div()
            .id("world-sidebar")
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .track_scroll(&self.sidebar_scroll)
            .overflow_y_scroll()
            .bg(rgb(theme::PANEL))
            .border_l_1()
            .border_color(rgb(theme::BORDER))
            .child(section("Area"))
            .child(labeled("Placement metadata scopes", &self.placement_scope))
            .child(labeled(
                "Terrain metadata scopes (optional)",
                &self.terrain_scope,
            ))
            .child(labeled("Center X,Y,Z", &self.area_center))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(labeled("Placement radius", &self.placement_radius))
                    .child(labeled("Terrain radius", &self.terrain_radius)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .px_3()
                    .pb_3()
                    .child(
                        ui::button("world-load", "Load Area")
                            .on_click(cx.listener(|this, _, _, cx| this.start_load(cx))),
                    )
                    .child(
                        ui::button("world-cancel", "Cancel").on_click(
                            cx.listener(|this, _, _, cx| this.cancel_load(cx)),
                        ),
                    )
                    .child(
                        ui::button("world-retry", "Retry").on_click(
                            cx.listener(|this, _, _, cx| this.retry(cx)),
                        ),
                    ),
            )
            .child(section("Content sets"))
            .child(self.content_section(cx))
            .child(section("Camera"))
            .child(property("Position", position))
            .child(property("Speed", format!("{:.1} u/s", self.camera.speed)))
            .child(property(
                "Mode",
                if self.textures {
                    "Textured (missing bindings use the checker)".to_string()
                } else {
                    "Neutral materials".to_string()
                },
            ))
            .child(labeled("Go to X,Y,Z", &self.camera_coordinate))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .px_3()
                    .pb_2()
                    .child(
                        ui::button("world-go", "Go").on_click(
                            cx.listener(|this, _, _, cx| this.go_to_coordinate(cx)),
                        ),
                    )
                    .child(
                        ui::button(
                            "world-textures",
                            if self.textures {
                                "Use neutral materials"
                            } else {
                                "Use textures"
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_textures(cx))),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .pb_3()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(
                        "WASD move · Q/E down/up · right-drag look · Shift faster · wheel changes speed",
                    ),
            )
    }

    fn status_bar(&self) -> impl IntoElement {
        let color = match self.phase {
            Phase::Failed => theme::ERROR,
            Phase::Loading | Phase::Cancelling => theme::TEXT_MUTED,
            Phase::Idle => theme::TEXT_MUTED,
            Phase::Ready => theme::TEXT,
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_0p5()
            .px_3()
            .py_1p5()
            .bg(rgb(theme::PANEL))
            .border_t_1()
            .border_color(rgb(theme::BORDER))
            .text_xs()
            .child(div().text_color(rgb(color)).child(self.status.clone()))
            .children(
                self.detail
                    .clone()
                    .map(|detail| div().text_color(rgb(theme::TEXT_MUTED)).child(detail)),
            )
    }
}

impl Render for WorldViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for image in self.stale_images.drain(..) {
            if let Err(error) = window.drop_image(image) {
                log::error!("failed to release world frame: {error}");
            }
        }
        if self.typing(window, cx) || !window.is_window_active() {
            self.clear_motion();
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .font_family(theme::UI_FONT)
            .text_sm()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event, window, cx| this.key_down(event, window, cx)))
            .on_key_up(cx.listener(|this, event, window, cx| this.key_up(event, window, cx)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.viewport(cx))
                    .child(self.sidebar(cx)),
            )
            .child(self.status_bar())
    }
}

impl Drop for WorldViewer {
    fn drop(&mut self) {
        if let Some(cancel) = &self.load_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.render_poll = None;
        self.render_tx = None;
    }
}

fn render_loop(
    scene: Arc<lforge_scene::Scene>,
    requests: mpsc::Receiver<RenderRequest>,
    responses: mpsc::Sender<RenderResponse>,
    generation: u64,
) {
    let mut renderer = match Renderer::new() {
        Ok(renderer) => renderer,
        Err(error) => {
            let _ = responses.send(RenderResponse::Failed(
                generation,
                format!("renderer unavailable: {error}"),
            ));
            return;
        }
    };
    let gpu = match renderer.upload_scene(&scene) {
        Ok(gpu) => gpu,
        Err(error) => {
            let _ = responses.send(RenderResponse::Failed(
                generation,
                format!("scene upload failed: {error}"),
            ));
            return;
        }
    };
    if responses
        .send(RenderResponse::Ready(
            generation,
            renderer.adapter_info().name.clone(),
        ))
        .is_err()
    {
        return;
    }
    while let Ok(request) = requests.recv() {
        if request.generation != generation {
            continue;
        }
        let width = request.size.width.0.max(1) as u32;
        let height = request.size.height.0.max(1) as u32;
        match renderer.render_view(&gpu, &request.view, width, height, Background::DARK) {
            Ok(frame) => {
                if responses
                    .send(RenderResponse::Frame(generation, frame))
                    .is_err()
                {
                    return;
                }
            }
            Err(error) => {
                let _ = responses.send(RenderResponse::Failed(generation, error.to_string()));
                return;
            }
        }
    }
}

fn viewport_canvas(
    viewer: gpui::Entity<WorldViewer>,
    image: Option<Arc<RenderImage>>,
) -> impl IntoElement {
    canvas(
        {
            let viewer = viewer.clone();
            move |bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
                let scale = window.scale_factor();
                let scaled = bounds.size.scale(scale);
                let size = size(
                    DevicePixels(scaled.width.0.round() as i32),
                    DevicePixels(scaled.height.0.round() as i32),
                );
                viewer.update(cx, |viewer, _| viewer.resize(size));
            }
        },
        move |bounds, (), window, _| {
            if let Some(image) = image.as_ref()
                && let Err(error) = window.paint_image(
                    bounds,
                    bounds,
                    gpui::Corners::default(),
                    image.clone(),
                    0,
                    false,
                )
            {
                log::error!("failed to paint world frame: {error}");
            }
            let move_viewer = viewer.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    move_viewer.update(cx, |viewer, cx| viewer.mouse_move(event.position, cx));
                }
            });
            let up_viewer = viewer.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && event.button == MouseButton::Right {
                    up_viewer.update(cx, |viewer, cx| viewer.end_look(cx));
                }
            });
        },
    )
    .size_full()
}

fn text_field(cx: &mut Context<WorldViewer>, text: &str) -> gpui::Entity<TextField> {
    let field = cx.new(|cx| TextField::new("", cx));
    field.update(cx, |field, cx| field.set_text(text, cx));
    field
}

/// The content sets the loaded area presents, grouped by stored set name.
fn set_choices(scene: &WorldScene) -> Vec<SetChoice> {
    let mut maps = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for report in &scene.reports {
        for map in &report.maps {
            let Some(name) = map.content_set else {
                continue;
            };
            // Overlapping placement and terrain scopes can decode one map
            // twice; the identity decides whether it is the same resource.
            if !seen.insert(map.resource.identity()) {
                continue;
            }
            let display = map.resource.display();
            let tail = display.rsplit(['!', '/', '\\']).next().unwrap_or(&display);
            maps.push((
                name,
                MapFact {
                    name: map.name.clone(),
                    name_hash32: map.name_hash32,
                    entry_name: map.entry_name.clone(),
                    identity: format!("{tail}:{}", map.resource.row),
                    tier: map.tier.name(),
                    entities: map.source_entities,
                },
            ));
        }
    }
    content::choices(&maps)
}

fn section(title: &'static str) -> impl IntoElement {
    div()
        .mt_3()
        .px_3()
        .pb_2()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(theme::TEXT_MUTED))
        .child(title.to_uppercase())
}

fn labeled(label: &'static str, field: &gpui::Entity<TextField>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .gap_1()
        .px_3()
        .pb_2()
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child(label),
        )
        .child(field.clone())
}

fn property(label: &'static str, value: String) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .pb_1()
        .text_xs()
        .child(div().text_color(rgb(theme::TEXT_MUTED)).child(label))
        .child(div().text_color(rgb(theme::TEXT)).child(value))
}

fn format_center(center: [f32; 3]) -> String {
    format!("{:.3},{:.3},{:.3}", center[0], center[1], center[2])
}

fn format_vec(position: Vec3) -> String {
    format!("{:.2}, {:.2}, {:.2}", position.x, position.y, position.z)
}

fn to_render_image(frame: Frame) -> Arc<RenderImage> {
    let buffer = RgbaImage::from_raw(frame.width, frame.height, frame.to_bgra8())
        .expect("renderer returns width * height * 4 bytes");
    Arc::new(RenderImage::new([ImageFrame::new(buffer)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_load_completion_cannot_replace_a_newer_load() {
        let mut gate = LoadGate::default();
        let first = gate.begin();
        assert!(gate.accepts(first));
        let second = gate.begin();
        assert!(!gate.accepts(first));
        assert!(gate.accepts(second));
        gate.finish(first);
        assert!(gate.accepts(second));
        gate.finish(second);
        assert!(!gate.is_active());
        assert!(!gate.accepts(second));
    }

    #[test]
    fn a_new_gate_is_idle_and_generation_wraps_without_panicking() {
        let mut gate = LoadGate {
            next: u64::MAX,
            active: None,
        };
        let generation = gate.begin();
        assert_eq!(generation, 0);
        assert!(gate.is_active());
    }

    #[test]
    fn render_requests_collapse_to_one_in_flight_frame() {
        let mut gate = FrameGate::default();
        assert!(gate.begin());
        assert!(!gate.begin());
        assert!(!gate.begin());
        assert!(gate.complete(), "the latest dirty frame survives");
        assert!(!gate.complete(), "completion without a dirty frame is idle");
        assert!(gate.begin());
        gate.reset();
        assert!(gate.begin(), "reset lets a new renderer request a frame");
    }
}
