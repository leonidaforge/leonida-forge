//! Independent window listing a drawable dictionary and one selected member.
//!
//! Enumeration and member decoding are separate: opening the window reads the
//! resource once and releases it, and each member selection reads it again
//! through the shared loader. An idle window therefore holds no model source
//! memory.
//!
//! Member loads are bounded by [`MemberSelection`]: at most one load runs, at
//! most one selection waits, and a result is applied only while its generation
//! is current. Rapid selection changes therefore start at most one extra load,
//! and a slow load can never replace a newer choice.
//!
//! The window retains one decoded member and one viewport. Applying a member
//! replaces both, so the previous scene and its GPU buffers are dropped with the
//! previous viewport, and `Drop` cancels whatever is still running.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    Context, Entity, FontWeight, Task, UniformListScrollHandle, Window, div, prelude::*, px, rgb,
    uniform_list,
};

use super::BonePanel;
use super::viewport::{RendererStatus, Viewport};
use crate::files::{Access, model};
use crate::ui;
use crate::ui::theme;

const TOOLBAR_HEIGHT: f32 = 40.;
const STATUS_BAR_HEIGHT: f32 = 26.;
const MEMBER_PANEL_WIDTH: f32 = 340.;
const DIAGNOSTICS_WIDTH: f32 = 320.;

/// A decoded member as the viewer presents it.
struct MemberSummary {
    name: String,
    index: usize,
    hash: u32,
    lod: usize,
    meshes: usize,
    primitives: usize,
    vertices: usize,
    triangles: usize,
    materials: usize,
    textures: usize,
    completeness: lforge_model::ModelCompleteness,
    exact_layout: bool,
    unresolved_bindings: usize,
    bindings: usize,
}

enum State {
    Loading,
    Ready {
        info: Arc<lforge_model::DictionaryInfo>,
        diagnostics: Vec<String>,
    },
    Failed(String),
}

/// The selected member's load state. A superseded result is dropped because
/// the viewer only applies a result whose generation is still current.
enum MemberLoad {
    None,
    Loading,
    Ready {
        viewport: Entity<Viewport>,
        summary: Box<MemberSummary>,
        diagnostics: Vec<String>,
    },
    Failed(String),
}

/// One requested member load.
#[derive(Clone, Debug)]
struct Selection {
    generation: u64,
    index: usize,
    cancel: Arc<AtomicBool>,
}

/// Schedules member loads for one viewer.
///
/// The bound is structural, not hopeful: at most one load runs, and at most one
/// selection waits behind it. A selection that arrives while a load is running
/// cancels that load and replaces any earlier waiting selection, so the newest
/// choice always wins and the queue cannot grow with the click rate.
///
/// It is separate from the window so the scheduling rules can be tested without
/// a GPUI context: a result is applied only while its generation is current,
/// and closing rejects every later request and result.
#[derive(Debug, Default)]
struct MemberSelection {
    generation: u64,
    active: Option<Selection>,
    pending: Option<Selection>,
    closed: bool,
}

impl MemberSelection {
    /// Requests `index`. `Some` returns the load to start now; `None` means the
    /// request was queued behind the running load, or refused because the
    /// window closed.
    fn begin(&mut self, index: usize) -> Option<Selection> {
        if self.closed {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let selection = Selection {
            generation: self.generation,
            index,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        if self.active.is_none() {
            self.active = Some(selection.clone());
            return Some(selection);
        }
        if let Some(active) = &self.active {
            active.cancel.store(true, Ordering::Relaxed);
        }
        // The replaced selection was never started, so its flag needs nothing
        // but dropping: no task awaits it.
        self.pending = Some(selection);
        None
    }

    /// Reports that the load of `generation` finished, applied or not, and
    /// returns the waiting selection to start next.
    fn finish(&mut self, generation: u64) -> Option<Selection> {
        let completes_active = self
            .active
            .as_ref()
            .is_some_and(|active| active.generation == generation);
        if !completes_active {
            return None;
        }
        self.active = None;
        if self.closed {
            self.pending = None;
            return None;
        }
        let next = self.pending.take()?;
        self.active = Some(next.clone());
        Some(next)
    }

    /// Whether a result of `generation` may be applied now.
    fn accept(&self, generation: u64) -> bool {
        !self.closed && generation == self.generation
    }

    /// Rejects further results and stops the running load.
    fn close(&mut self) {
        self.closed = true;
        for selection in [&self.active, &self.pending].into_iter().flatten() {
            selection.cancel.store(true, Ordering::Relaxed);
        }
        self.pending = None;
    }

    #[cfg(test)]
    fn active_index(&self) -> Option<usize> {
        self.active.as_ref().map(|active| active.index)
    }

    #[cfg(test)]
    fn pending_index(&self) -> Option<usize> {
        self.pending.as_ref().map(|pending| pending.index)
    }
}

/// Which member the window's animation state belongs to.
///
/// One window attaches one animation session at a time, and that session is
/// bound to the skeleton of the member it was built for. The generation is
/// bumped whenever the ownership changes, so a selection synchronised for the
/// previous member cannot be applied to its replacement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemberAnimation {
    member: Option<usize>,
    generation: u64,
}

impl MemberAnimation {
    /// Records the member the playback panel is attached to.
    pub fn own(&mut self, member: usize) -> u64 {
        self.member = Some(member);
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Ends the session and invalidates every result of the previous member.
    pub fn release(&mut self) {
        self.member = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Whether `generation` still belongs to `member`.
    pub fn holds(&self, member: usize, generation: u64) -> bool {
        self.member == Some(member) && self.generation == generation
    }

    pub fn member(&self) -> Option<usize> {
        self.member
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

pub struct DictionaryViewer {
    name: String,
    state: State,
    member: MemberLoad,
    selected: usize,
    selection: MemberSelection,
    search: Entity<ui::text_field::TextField>,
    /// Collapse state and bone selection of the displayed member only.
    bones: BonePanel,
    /// Scroll position of the bone list, so a virtualized list keeps its place.
    bones_scroll: UniformListScrollHandle,
    bone_filter: Entity<ui::text_field::TextField>,
    list_scroll: UniformListScrollHandle,
    /// Whether the animation workflow is open in this window.
    animation_open: bool,
    animation_picker: Entity<super::AnimationPicker>,
    animation_panel: Entity<super::PlaybackPanel>,
    /// The picker generation the panel was last synchronised with.
    animation_synced: Option<u64>,
    /// The member, and its generation, the synchronised clip belongs to.
    animation_member: Option<(usize, u64)>,
    /// The member the animation state belongs to.
    animation_owner: MemberAnimation,
    path: PathBuf,
    access: Access,
    gta_root: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    _load: Task<()>,
}

impl DictionaryViewer {
    pub fn new(
        path: PathBuf,
        access: Access,
        gta_root: Option<PathBuf>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Dictionary".to_string());
        let cancel = Arc::new(AtomicBool::new(false));
        let load_cancel = cancel.clone();
        let load_path = path.clone();
        let load_access = access.clone();
        let load = cx.background_spawn(async move {
            model::enumerate_dictionary(&load_path, &load_access, &load_cancel)
        });
        let search =
            cx.new(|cx| ui::text_field::TextField::new("Filter members, hashes, indices", cx));
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        let bone_filter =
            cx.new(|cx| ui::text_field::TextField::new("Filter bones, indices, keys", cx));
        cx.observe(&bone_filter, |_, _, cx| cx.notify()).detach();
        let animation_picker =
            cx.new(|cx| super::AnimationPicker::new(access.clone(), gta_root.clone(), false, cx));
        let animation_panel = cx.new(|_| super::PlaybackPanel::new());
        cx.observe(&animation_picker, |this, _, cx| {
            this.sync_animation(cx);
            cx.notify();
        })
        .detach();
        cx.observe(&animation_panel, |_, _, cx| cx.notify()).detach();
        let task = cx.spawn(async move |this, cx| {
            let result = load.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(resource) => {
                        this.name = resource.name;
                        let info = resource.info;
                        let first = info.drawable_members().next().map(|member| member.index);
                        let diagnostics = dictionary_diagnostics(&info, resource.exact_layout);
                        this.state = State::Ready {
                            info: Arc::new(info),
                            diagnostics,
                        };
                        if let Some(first) = first {
                            this.load_member(first, cx);
                        }
                    }
                    Err(err) => this.state = State::Failed(err),
                }
                cx.notify();
            })
            .ok();
        });
        Self {
            name,
            state: State::Loading,
            member: MemberLoad::None,
            selected: 0,
            selection: MemberSelection::default(),
            search,
            bones: BonePanel::new(),
            bones_scroll: UniformListScrollHandle::new(),
            bone_filter,
            list_scroll: UniformListScrollHandle::new(),
            animation_open: false,
            animation_picker,
            animation_panel,
            animation_synced: None,
            animation_member: None,
            animation_owner: MemberAnimation::default(),
            path,
            access,
            gta_root,
            cancel,
            _load: task,
        }
    }

    /// Selects one member. A newer selection supersedes the running one: that
    /// load is cancelled, the newest choice waits behind it, and a result is
    /// applied only while its generation is current.
    fn load_member(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.member = MemberLoad::Loading;
        cx.notify();
        if let Some(selection) = self.selection.begin(index) {
            self.spawn_member(selection, cx);
        }
    }

    /// Runs one member load. The task is detached, so the scheduler — not a
    /// task handle that has to be replaced — is what bounds the work to one
    /// load at a time.
    fn spawn_member(&self, selection: Selection, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let access = self.access.clone();
        let gta_root = self.gta_root.clone();
        let generation = selection.generation;
        let index = selection.index;
        let cancel = selection.cancel.clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    model::load_dictionary_member(
                        &path,
                        &access,
                        gta_root.as_deref(),
                        index,
                        &cancel,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.complete_member(generation, index, loaded, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Applies or discards one finished load, then starts the waiting
    /// selection if there is one.
    fn complete_member(
        &mut self,
        generation: u64,
        index: usize,
        loaded: Result<model::LoadedMember, String>,
        cx: &mut Context<Self>,
    ) {
        let next = self.selection.finish(generation);
        self.apply_member(generation, index, loaded, cx);
        if let Some(next) = next {
            self.spawn_member(next, cx);
        }
    }

    fn apply_member(
        &mut self,
        generation: u64,
        index: usize,
        loaded: Result<model::LoadedMember, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.selection.accept(generation) {
            // A newer selection is already pending, or the window closed.
            return;
        }
        // A new member has its own skeleton. The previous member's animation
        // session, binding diagnostics and picker selection end here, before
        // anything of the replacement member exists, so no stale pose can
        // reach a sampler bound to the old bones.
        if self.animation_synced.is_some() || self.animation_panel.read(cx).has_clip() {
            self.reset_animation(cx);
        }
        match loaded {
            Ok(loaded) => {
                // A new member has its own skeleton: no collapse state or bone
                // selection from the previous member survives.
                self.bones.reset();
                self.bone_filter.update(cx, |field, cx| field.clear(cx));
                let scene = Arc::new(loaded.scene);
                let viewport = cx.new(|cx| Viewport::new(scene.clone(), cx));
                cx.observe(&viewport, |_, _, cx| cx.notify()).detach();
                let summary = Box::new(MemberSummary {
                    name: loaded.name,
                    index,
                    hash: loaded.member.hash,
                    lod: loaded.lod,
                    meshes: scene.meshes.len(),
                    primitives: scene.meshes.iter().map(|mesh| mesh.primitives.len()).sum(),
                    vertices: scene.vertex_count(),
                    triangles: scene.triangle_count(),
                    materials: scene.materials.len(),
                    textures: scene.textures.len(),
                    completeness: loaded.completeness,
                    exact_layout: loaded.exact_layout,
                    unresolved_bindings: loaded
                        .texture_bindings
                        .iter()
                        .filter(|binding| binding.texture.is_none())
                        .count(),
                    bindings: loaded.texture_bindings.len(),
                });
                let complete =
                    summary.completeness.geometry == lforge_model::GeometryCompleteness::Complete;
                let mut diagnostics = vec![
                    format!("member {} name hash {:#010x}", summary.index, summary.hash),
                    format!(
                        "LOD {} {}, {} primitive(s), {} texture(s)",
                        summary.lod,
                        if complete { "complete" } else { "partial" },
                        summary.primitives,
                        summary.textures
                    ),
                ];
                if let lforge_model::GeometryCompleteness::Partial { reason } =
                    &summary.completeness.geometry
                {
                    diagnostics.push(format!("Partial geometry: {reason}"));
                }
                if let lforge_model::TextureCompleteness::Partial { missing } =
                    summary.completeness.textures
                {
                    diagnostics.push(format!(
                        "Partial textures: {missing} material(s) use a fallback"
                    ));
                }
                if summary.unresolved_bindings > 0 {
                    diagnostics.push(format!(
                        "{} of {} texture binding(s) are unresolved",
                        summary.unresolved_bindings, summary.bindings
                    ));
                }
                if !summary.exact_layout {
                    diagnostics.push(
                        "The system/graphics boundary was inferred; no native page metadata was available."
                            .into(),
                    );
                }
                diagnostics.extend(scene.diagnostics.iter().map(|diagnostic| {
                    let mut line = String::new();
                    if let Some(mesh) = &diagnostic.mesh {
                        line.push_str(mesh);
                        line.push_str(": ");
                    }
                    if let Some(material) = &diagnostic.material {
                        line.push_str(material);
                        line.push_str(": ");
                    }
                    line.push_str(&diagnostic.reason);
                    line
                }));
                match &summary.completeness.skeleton {
                    lforge_model::SkeletonCompleteness::NotPresent => diagnostics
                        .push("Skeleton: none; the member is complete as a static model".into()),
                    lforge_model::SkeletonCompleteness::Complete => {
                        diagnostics.push(format!(
                            "Skeleton: complete ({} bones)",
                            scene
                                .skeleton
                                .as_ref()
                                .map_or(0, |skeleton| skeleton.bones.len())
                        ));
                    }
                    lforge_model::SkeletonCompleteness::Partial { reason } => {
                        diagnostics.push(format!("Partial skeleton: {reason}"));
                    }
                    lforge_model::SkeletonCompleteness::Unsupported { reason } => {
                        diagnostics.push(format!("Unsupported skeleton: {reason}"));
                    }
                }
                if let lforge_model::AssociationCompleteness::Partial { reason } =
                    &summary.completeness.associations
                {
                    diagnostics.push(format!("Partial bone associations: {reason}"));
                }
                self.member = MemberLoad::Ready {
                    viewport,
                    summary,
                    diagnostics,
                };
                // The animation workflow follows the member: a target that
                // changed under it would bind one member's clip to another
                // member's skeleton.
                if self.animation_open {
                    self.attach_animation(cx);
                }
            }
            Err(reason) => {
                self.member = MemberLoad::Failed(reason);
            }
        }
        cx.notify();
    }

    /// Attaches the shared playback panel to the displayed member.
    fn attach_animation(&mut self, cx: &mut Context<Self>) {
        let MemberLoad::Ready {
            viewport, summary, ..
        } = &self.member
        else {
            return;
        };
        let viewport = viewport.clone();
        let Some(skeleton) = viewport.read(cx).skeleton().cloned() else {
            return;
        };
        let name = format!("member {} {}", summary.index, summary.name);
        self.animation_owner.own(summary.index);
        self.animation_panel.clone().update(cx, |panel, cx| {
            panel.attach(viewport, Arc::new(skeleton), name, cx)
        });
        self.animation_synced = None;
        self.sync_animation(cx);
    }

    /// Ends the member's animation: the pose, the session and the selection.
    fn reset_animation(&mut self, cx: &mut Context<Self>) {
        self.animation_owner.release();
        self.animation_member = None;
        self.animation_picker
            .clone()
            .update(cx, |picker, cx| picker.clear_selection(cx));
        self.animation_panel
            .clone()
            .update(cx, |panel, cx| panel.clear_clip(cx));
        self.animation_panel
            .clone()
            .update(cx, |panel, cx| panel.detach(cx));
        self.animation_synced = None;
    }

    /// Closes the animation workflow and returns the member to its authored
    /// state.
    fn exit_animation(&mut self, cx: &mut Context<Self>) {
        self.reset_animation(cx);
        self.animation_open = false;
        cx.notify();
    }

    /// Moves the picker's decoded selection into the playback panel.
    ///
    /// A new generation replaces the previous clip: the panel pauses, resets
    /// the playhead to the new clip start and displays its first valid pose.
    fn sync_animation(&mut self, cx: &mut Context<Self>) {
        // A selection is only applied to the member the panel is attached to.
        // A member that is still loading owns no session, so the clip waits in
        // the picker rather than binding to the previous member's bones.
        let owner = self.animation_owner.member();
        let selection = self.animation_picker.read(cx).selection().map(|selection| {
            (
                selection.source.clone(),
                selection.slice,
                selection.label.clone(),
                selection.generation,
            )
        });
        match selection {
            Some((source, slice, label, generation)) => {
                let Some(member) = owner else {
                    return;
                };
                // A clip synchronised for a member that has since been replaced
                // belongs to no session and is dropped rather than rebound.
                if let Some((previous, previous_generation)) = self.animation_member
                    && !self
                        .animation_owner
                        .holds(previous, previous_generation)
                {
                    self.animation_member = None;
                    self.animation_synced = None;
                    return;
                }
                if self.animation_synced == Some(generation) {
                    return;
                }
                self.animation_synced = Some(generation);
                self.animation_member = Some((member, self.animation_owner.generation()));
                if let Err(err) = self
                    .animation_panel
                    .clone()
                    .update(cx, |panel, cx| panel.set_clip(source, slice, label, cx))
                {
                    log::warn!("dictionary member clip rejected: {err}");
                }
            }
            None => {
                if self.animation_synced.is_some() {
                    self.animation_synced = None;
                    self.animation_panel
                        .clone()
                        .update(cx, |panel, cx| panel.clear_clip(cx));
                }
            }
        }
    }

    /// Timing, binding diagnostics and the transport for the displayed member.
    fn animation_section(&self, cx: &Context<Self>) -> gpui::AnyElement {
        if !self.animation_open {
            return div().into_any_element();
        }
        let MemberLoad::Ready { viewport, .. } = &self.member else {
            return div()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(theme::BORDER))
                .child(animation_heading())
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("Select a member to animate it."),
                )
                .into_any_element();
        };
        if viewport.read(cx).skeleton().is_none() {
            return div()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(theme::BORDER))
                .child(animation_heading())
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("This member carries no skeleton, so no native animation can pose it. The member stays inspectable as a static model."),
                )
                .into_any_element();
        }
        let summary = self
            .animation_panel
            .read(cx)
            .session()
            .map(|session| session.summary());
        let mut section = div()
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .pt_2()
                    .child(animation_heading())
                    .child(
                        ui::small_button("dictionary-animation-exit", "Exit Animation")
                            .when(!self.animation_panel.read(cx).has_clip(), |el| {
                                el.text_color(rgb(theme::TEXT_DISABLED))
                            })
                            .when(self.animation_panel.read(cx).has_clip(), |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.reset_animation(cx);
                                    cx.notify();
                                }))
                            }),
                    ),
            )
            .child(self.animation_picker.clone())
            .child(self.animation_panel.clone());
        if let Some(summary) = summary {
            section = section.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_xs()
                    .text_color(rgb(if summary.supported() {
                        theme::TEXT_MUTED
                    } else {
                        theme::ERROR
                    }))
                    .child(super::binding_sentence(&summary)),
            );
        }
        section.into_any_element()
    }

    /// The member indices the filter leaves visible.
    fn visible_members(&self, cx: &Context<Self>) -> Vec<usize> {
        let State::Ready { info, .. } = &self.state else {
            return Vec::new();
        };
        let filter = self.search.read(cx).text().trim().to_ascii_lowercase();
        if filter.is_empty() {
            return (0..info.members.len()).collect();
        }
        info.members
            .iter()
            .enumerate()
            .filter(|(index, member)| {
                let name = member.name.as_deref().unwrap_or("");
                name.to_ascii_lowercase().contains(&filter)
                    || format!("{:08x}", member.hash).contains(&filter)
                    || index.to_string() == filter
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let ready = matches!(&self.member, MemberLoad::Ready { .. });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(px(TOOLBAR_HEIGHT))
            .px_2()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(
                ui::button("dictionary-reset-view", "Reset View")
                    .when(!ready, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let MemberLoad::Ready { viewport, .. } = &this.member {
                            viewport
                                .clone()
                                .update(cx, |viewport, cx| viewport.reset_camera(cx));
                        }
                    })),
            )
            .child(
                ui::button("dictionary-auto-rotate", "Auto-rotate").on_click(cx.listener(
                    |this, _, _, cx| {
                        if let MemberLoad::Ready { viewport, .. } = &this.member {
                            viewport
                                .clone()
                                .update(cx, |viewport, cx| viewport.toggle_auto_rotate(cx));
                        }
                    },
                )),
            )
            .child({
                let (has_skeleton, visible) = match &self.member {
                    MemberLoad::Ready { viewport, .. } => {
                        let viewport = viewport.read(cx);
                        (viewport.has_skeleton(), viewport.skeleton_visible())
                    }
                    _ => (false, false),
                };
                ui::button(
                    "dictionary-skeleton-toggle",
                    if visible {
                        "Hide Skeleton"
                    } else {
                        "Show Skeleton"
                    },
                )
                .when(!has_skeleton, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                .when(has_skeleton, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| {
                        if let MemberLoad::Ready { viewport, .. } = &this.member {
                            viewport
                                .clone()
                                .update(cx, |viewport, cx| viewport.toggle_skeleton(cx));
                        }
                    }))
                })
            })
            .child(div().w(px(1.)).h(px(18.)).mx_1().bg(rgb(theme::BORDER)))
            .child({
                let ready = matches!(&self.member, MemberLoad::Ready { .. });
                let open = self.animation_open;
                ui::button(
                    "dictionary-animation-toggle",
                    if open { "Hide Animation" } else { "Animate" },
                )
                .when(!ready, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                .when(ready, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        if open {
                            this.exit_animation(cx);
                        } else {
                            this.animation_open = true;
                            this.attach_animation(cx);
                            cx.notify();
                        }
                    }))
                })
            })
            .child(div().w(px(1.)).h(px(18.)).mx_1().bg(rgb(theme::BORDER)))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(self.name.clone()),
            )
    }

    fn member_rows(
        &self,
        range: std::ops::Range<usize>,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let visible = self.visible_members(cx);
        range
            .map(|row| match visible.get(row).copied() {
                Some(index) => self.member_row(index, cx),
                None => div().into_any_element(),
            })
            .collect()
    }

    fn member_row(&self, index: usize, cx: &Context<Self>) -> gpui::AnyElement {
        let State::Ready { info, .. } = &self.state else {
            return div().into_any_element();
        };
        let Some(member) = info.members.get(index) else {
            return div().into_any_element();
        };
        let selected = index == self.selected;
        let label = member
            .name
            .clone()
            .unwrap_or_else(|| format!("member {index}"));
        let detail = format!(
            "{}  \u{00B7}  hash {:08x}  \u{00B7}  {}",
            index,
            member.hash,
            member.state.name()
        );
        div()
            .id(("dictionary-member", index))
            .flex()
            .flex_col()
            .gap_0p5()
            .mx_1()
            .my_0p5()
            .px_2()
            .py_1()
            .rounded_sm()
            .cursor_pointer()
            .when(selected, |el| el.bg(rgb(theme::SELECTION)))
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(cx.listener(move |this, _, _, cx| this.load_member(index, cx)))
            .child(div().text_xs().truncate().child(label))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(detail),
            )
            .into_any_element()
    }

    fn member_panel(&self, cx: &Context<Self>) -> gpui::AnyElement {
        match &self.state {
            State::Loading => div()
                .flex()
                .flex_none()
                .w(px(MEMBER_PANEL_WIDTH))
                .h_full()
                .p_3()
                .bg(rgb(theme::PANEL))
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Reading the dictionary.")
                .into_any_element(),
            State::Failed(err) => div()
                .flex()
                .flex_none()
                .w(px(MEMBER_PANEL_WIDTH))
                .h_full()
                .p_3()
                .bg(rgb(theme::PANEL))
                .text_xs()
                .text_color(rgb(theme::ERROR))
                .child(err.clone())
                .into_any_element(),
            State::Ready { info, .. } => {
                let visible = self.visible_members(cx);
                let empty = info.members.is_empty();
                let heading = if visible.len() == info.members.len() {
                    format!("MEMBERS ({})", info.count)
                } else {
                    format!("MEMBERS ({}) - showing {}", info.count, visible.len())
                };
                let list = uniform_list(
                    "dictionary-members",
                    visible.len(),
                    cx.processor(move |this, range, _window, cx| this.member_rows(range, cx)),
                )
                .track_scroll(&self.list_scroll)
                .flex_1()
                .min_h_0();
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(MEMBER_PANEL_WIDTH))
                    .h_full()
                    .overflow_hidden()
                    .bg(rgb(theme::PANEL))
                    .border_r_1()
                    .border_color(rgb(theme::BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(heading),
                            )
                            .child(div().w(px(150.)).child(self.search.clone())),
                    )
                    .when(empty, |el| {
                        el.child(
                            div()
                                .px_3()
                                .py_2()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("This dictionary holds no members."),
                        )
                    })
                    .child(list)
                    .into_any_element()
            }
        }
    }

    fn viewport_area(&self) -> gpui::AnyElement {
        match &self.member {
            MemberLoad::Loading => ui::centered_message("Loading member.", None).into_any_element(),
            MemberLoad::Failed(reason) => {
                ui::centered_message("This member cannot be decoded.", Some(reason.clone()))
                    .into_any_element()
            }
            MemberLoad::Ready { viewport, .. } => div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(viewport.clone())
                .into_any_element(),
            MemberLoad::None => {
                ui::centered_message("No member is selected.", None).into_any_element()
            }
        }
    }

    fn diagnostics_panel(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let lines = match &self.state {
            State::Ready { diagnostics, .. } => {
                let mut lines = diagnostics.clone();
                if let MemberLoad::Ready {
                    diagnostics: member,
                    ..
                } = &self.member
                {
                    lines.push(String::new());
                    lines.extend(member.iter().cloned());
                }
                lines
            }
            State::Failed(err) => vec![err.clone()],
            State::Loading => vec!["Reading the dictionary.".to_string()],
        };
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(DIAGNOSTICS_WIDTH))
            .h_full()
            .overflow_hidden()
            .bg(rgb(theme::PANEL))
            .border_l_1()
            .border_color(rgb(theme::BORDER));
        panel = panel.child(self.skeleton_section(cx));
        panel = panel.child(self.animation_section(cx));
        panel
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("DICTIONARY"),
            )
            .child(
                div()
                    .id("dictionary-diagnostics")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .pb_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(lines.into_iter().map(|line| {
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(line)
                    })),
            )
            .into_any_element()
    }

    fn skeleton_section(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let MemberLoad::Ready { viewport, .. } = &self.member else {
            return div().into_any_element();
        };
        let viewport_state = viewport.read(cx);
        let Some(skeleton) = viewport_state.skeleton() else {
            return div().into_any_element();
        };
        let bones = skeleton.bones.len();
        let roots = skeleton.roots.len();
        let depth = skeleton.max_depth;
        let visible = viewport_state.skeleton_visible();
        let selected = viewport_state.selected_bone();
        let filter = self.bone_filter.read(cx).text().to_string();
        let rows = self.bones.rows(skeleton, &filter);
        let shown = rows.len();
        let mut metadata = Vec::new();
        if selected.is_some() {
            metadata = self.bones.metadata(skeleton, viewport_state.associations());
        }
        // The hierarchy list is a flex child with a zero basis, so the section
        // must have a definite height for the list to receive any of it. A
        // content-sized section gives the list nothing and the rows disappear.
        let pose_open = viewport_state.pose_supported() && viewport_state.is_pose_mode();
        let height = if pose_open { 460. } else { 320. };
        let _ = viewport_state;

        let mut section = div()
            .flex()
            .flex_col()
            .flex_none()
            .h(px(height))
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!(
                                "SKELETON \u{00B7} {bones} BONE(S) \u{00B7} {roots} ROOT(S) \u{00B7} DEPTH {depth}"
                            )),
                    )
                    .child(if visible { "Shown" } else { "Hidden" }),
            )
            .child(div().px_3().py_1().child(self.bone_filter.clone()));
        if !metadata.is_empty() {
            section = section.child(div().flex().flex_col().gap_0p5().px_3().pb_1().children(
                metadata.into_iter().map(|(key, value)| {
                    div()
                        .flex()
                        .gap_1()
                        .text_xs()
                        .child(
                            div()
                                .w(px(88.))
                                .flex_none()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(key),
                        )
                        .child(div().min_w_0().truncate().child(value))
                }),
            ));
        }
        section = section.child(super::pose_panel::pose_section(viewport.clone(), cx));
        // Every row is reachable: the list renders only the rows the scroll
        // window shows, so a member with hundreds of bones costs the visible
        // rows rather than one element per bone.
        let list = uniform_list(
            "dictionary-bone-hierarchy",
            shown,
            cx.processor(move |this, range, _window, cx| this.bone_rows(range, cx)),
        )
        .track_scroll(&self.bones_scroll)
        .flex_1()
        .min_h_0();
        section.child(list).into_any_element()
    }

    /// The hierarchy rows the virtualized list asks for.
    fn bone_rows(
        &self,
        range: std::ops::Range<usize>,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let MemberLoad::Ready { viewport, .. } = &self.member else {
            return Vec::new();
        };
        let viewport_state = viewport.read(cx);
        let Some(skeleton) = viewport_state.skeleton() else {
            return Vec::new();
        };
        let filter = self.bone_filter.read(cx).text().to_string();
        let rows = self.bones.rows(skeleton, &filter);
        let selected = viewport_state.selected_bone();
        let viewport = viewport.clone();
        range
            .filter_map(|position| rows.get(position))
            .map(|row| {
                let index = row.index;
                let chevron = if row.has_children {
                    if row.collapsed {
                        "\u{25B8}"
                    } else {
                        "\u{25BE}"
                    }
                } else {
                    "\u{00B7}"
                };
                let toggle = div()
                    .id(("dictionary-bone-toggle", index))
                    .w(px(14.))
                    .flex_none()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.bones.toggle(index);
                        cx.notify();
                    }))
                    .child(chevron);
                let select_viewport = viewport.clone();
                let label = div()
                    .id(("dictionary-bone-row", index))
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.bones.select(Some(index));
                        select_viewport
                            .update(cx, |viewport, cx| viewport.select_bone(Some(index), cx));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .child(format!("{} {}", row.label, row.detail)),
                    );
                div()
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_3()
                    .pl(px(8.0 + row.depth as f32 * 10.0))
                    .when(selected == Some(index), |el| el.bg(rgb(theme::SELECTION)))
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .child(toggle)
                    .child(label)
                    .into_any_element()
            })
            .collect()
    }

    fn status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let (left, right) = match &self.member {
            MemberLoad::Ready {
                viewport, summary, ..
            } => {
                let viewport = viewport.read(cx);
                let renderer = match &viewport.status {
                    RendererStatus::Starting => "Renderer starting".to_string(),
                    RendererStatus::Ready { adapter, backend } => {
                        format!("{adapter} ({backend})")
                    }
                    RendererStatus::Failed(err) => format!("Renderer error: {err}"),
                };
                let geometry = match &summary.completeness.geometry {
                    lforge_model::GeometryCompleteness::Complete => "complete selected LOD",
                    lforge_model::GeometryCompleteness::Partial { .. } => "partial selected LOD",
                    lforge_model::GeometryCompleteness::Unsupported { .. } => {
                        "unsupported geometry"
                    }
                };
                let textures = match &summary.completeness.textures {
                    lforge_model::TextureCompleteness::Complete => "complete textures",
                    lforge_model::TextureCompleteness::Partial { .. } => "partial textures",
                    lforge_model::TextureCompleteness::NotReferenced => "no texture references",
                };
                let layout = if summary.exact_layout {
                    "native page layout"
                } else {
                    "inferred boundary"
                };
                let left = format!(
                    "member {} {}  \u{00B7}  {geometry}  \u{00B7}  {textures}  \u{00B7}  {layout}  \u{00B7}  {} meshes  \u{00B7}  {} materials  \u{00B7}  {} vertices  \u{00B7}  {} triangles",
                    summary.index,
                    summary.name,
                    summary.meshes,
                    summary.materials,
                    format_count(summary.vertices),
                    format_count(summary.triangles)
                );
                (left, renderer)
            }
            MemberLoad::Loading => ("Loading member.".to_string(), String::new()),
            MemberLoad::Failed(reason) => (format!("Error: {reason}"), String::new()),
            MemberLoad::None => ("No member selected.".to_string(), String::new()),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap_3()
            .h(px(STATUS_BAR_HEIGHT))
            .px_3()
            .bg(rgb(theme::PANEL))
            .border_t_1()
            .border_color(rgb(theme::BORDER))
            .text_xs()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(left),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(right),
            )
    }
}

impl Drop for DictionaryViewer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.selection.close();
    }
}

impl Render for DictionaryViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .font_family(theme::UI_FONT)
            .text_sm()
            .child(self.toolbar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.member_panel(cx))
                    .child(self.viewport_area())
                    .child(self.diagnostics_panel(cx)),
            )
            .child(self.status_bar(cx))
    }
}

/// The dictionary lines shown before any member is selected.
fn dictionary_diagnostics(info: &lforge_model::DictionaryInfo, exact_layout: bool) -> Vec<String> {
    let mut lines = vec![
        format!(
            "{} member(s), capacity {}, page map {:#x}",
            info.count, info.capacity, info.page_map
        ),
        format!(
            "root words +0x10 {:#x}, +0x18 {:#x}",
            info.word_10, info.word_18
        ),
        format!(
            "{} member(s) resolve to a drawable",
            info.drawable_members().count()
        ),
    ];
    if info.empty {
        lines.push("This dictionary holds no members.".to_string());
    }
    if !info.hash_sorted {
        lines.push("The hash array is not ascending and duplicate-free.".to_string());
    }
    lines.extend(info.issues.iter().cloned());
    if !exact_layout {
        lines.push(
            "The system/graphics boundary was inferred; no native page metadata was available."
                .to_string(),
        );
    }
    lines
}

/// The heading every state of the animation section uses.
fn animation_heading() -> gpui::Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::TEXT_MUTED))
        .child("ANIMATION")
}

fn format_count(value: usize) -> String {    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(character);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapid_selection_keeps_one_load_running_and_one_waiting() {
        let mut selection = MemberSelection::default();
        let first = selection.begin(0).expect("the first selection starts");
        assert!(selection.begin(4).is_none(), "a second selection waits");
        assert!(selection.begin(7).is_none(), "a third replaces it");
        assert_eq!(selection.active_index(), Some(0), "one load is running");
        assert_eq!(
            selection.pending_index(),
            Some(7),
            "the newest choice is the only one queued"
        );
        assert!(
            first.cancel.load(Ordering::Relaxed),
            "the running load is asked to stop"
        );
        assert!(
            !selection.accept(first.generation),
            "its result is obsolete"
        );
        let started = selection
            .finish(first.generation)
            .expect("the waiting selection starts when the load reports back");
        assert_eq!(started.index, 7);
        assert_eq!(selection.active_index(), Some(7));
        assert_eq!(selection.pending_index(), None);
        assert!(selection.accept(started.generation));
    }

    #[test]
    fn a_click_burst_leaves_one_running_load_and_one_waiting_selection() {
        let mut selection = MemberSelection::default();
        let running = selection.begin(0).expect("the first selection starts");
        for index in 1..200 {
            assert!(
                selection.begin(index).is_none(),
                "no click starts a second load while one runs"
            );
        }
        assert_eq!(
            selection.active_index(),
            Some(0),
            "the bound is one running load"
        );
        assert_eq!(
            selection.pending_index(),
            Some(199),
            "the queue holds one selection, the newest"
        );
        assert!(running.cancel.load(Ordering::Relaxed));

        // Draining the handover shows that the burst collapsed to one selection.
        let mut started = Vec::new();
        let mut handover = selection.finish(running.generation);
        while let Some(next) = handover {
            started.push(next.index);
            handover = selection.finish(next.generation);
        }
        assert_eq!(
            started,
            vec![199],
            "the burst collapsed to the newest choice"
        );
        assert_eq!(selection.active_index(), None);
    }

    #[test]
    fn a_stale_result_cannot_replace_the_selected_member() {
        let mut selection = MemberSelection::default();
        let stale = selection.begin(1).expect("the first selection starts");
        assert!(selection.begin(2).is_none());
        assert!(!selection.accept(stale.generation));
        let current = selection
            .finish(stale.generation)
            .expect("the waiting selection starts");
        assert!(
            selection.accept(current.generation),
            "the newest selection is the one the viewer applies"
        );
        assert!(!selection.accept(stale.generation));
    }

    #[test]
    fn a_failed_load_still_starts_the_waiting_selection() {
        let mut selection = MemberSelection::default();
        let failed = selection.begin(3).expect("the first selection starts");
        assert!(selection.begin(5).is_none());
        // A failed load applies nothing, but the handover happens regardless.
        let next = selection
            .finish(failed.generation)
            .expect("the waiting selection starts");
        assert_eq!(next.index, 5);
        assert!(selection.accept(next.generation));
    }

    #[test]
    fn only_the_running_generation_hands_over() {
        let mut selection = MemberSelection::default();
        let running = selection.begin(0).expect("the first selection starts");
        assert!(selection.begin(1).is_none());
        assert!(
            selection
                .finish(running.generation.wrapping_sub(1))
                .is_none(),
            "a foreign generation does not start a second load"
        );
        assert_eq!(selection.active_index(), Some(0));
        assert_eq!(selection.pending_index(), Some(1));
    }

    #[test]
    fn closing_stops_the_running_and_the_waiting_load() {
        let mut selection = MemberSelection::default();
        let running = selection.begin(0).expect("the first selection starts");
        assert!(selection.begin(1).is_none());
        selection.close();
        assert!(
            running.cancel.load(Ordering::Relaxed),
            "the running load stops"
        );
        assert!(
            !selection.accept(running.generation),
            "a result that arrives after close is ignored"
        );
        assert!(
            selection.finish(running.generation).is_none(),
            "a closed window starts nothing"
        );
        assert_eq!(selection.pending_index(), None, "the queue is dropped");
        assert!(
            selection.begin(2).is_none(),
            "a closed window accepts nothing"
        );
    }

    #[test]
    fn an_animation_belongs_to_the_member_it_was_attached_to() {
        let mut owner = MemberAnimation::default();
        assert_eq!(owner.member(), None);
        let generation = owner.own(3);
        assert_eq!(owner.member(), Some(3));
        assert!(owner.holds(3, generation));
        assert!(!owner.holds(3, generation.wrapping_add(1)));
        assert!(!owner.holds(4, generation));
    }

    #[test]
    fn replacing_the_member_invalidates_the_previous_generation() {
        let mut owner = MemberAnimation::default();
        let first = owner.own(0);
        let second = owner.own(1);
        assert_ne!(first, second);
        assert!(!owner.holds(0, first), "the replaced member owns nothing");
        assert!(owner.holds(1, second));
    }

    #[test]
    fn releasing_the_animation_invalidates_the_generation_it_held() {
        let mut owner = MemberAnimation::default();
        let generation = owner.own(2);
        owner.release();
        assert_eq!(owner.member(), None);
        assert!(
            !owner.holds(2, generation),
            "a released session keeps no ownership"
        );
        // A later attachment is a new generation, never the released one.
        let next = owner.own(2);
        assert_ne!(next, generation);
        assert!(owner.holds(2, next));
    }

    #[test]
    fn counts_are_grouped_for_display() {        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(12_480), "12,480");
    }
}
