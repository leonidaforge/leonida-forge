//! Independent window that inspects a native animation dictionary and plays a
//! selected clip against an attached model.
//!
//! The window is useful without a model: clips, bindings, source identity,
//! timing, compression distribution and every track are inspectable first. A
//! model or skeleton is attached afterwards, and only then does the playback
//! panel build a session and push poses into a viewport.
//!
//! All playback state lives in the [`PlaybackPanel`] this window creates, so the
//! Model Viewer's animation workflow runs the same code rather than a second
//! implementation.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    App, ClipboardItem, Context, Entity, FontWeight, Render, Task, UniformListScrollHandle, Window,
    div, prelude::*, px, rgb,
};
use lforge_animation::{SampleRule, Samples};
use lforge_scene::Skeleton;

use super::viewport::{RendererStatus, Viewport};
use super::{AnimationPicker, PlaybackPanel};
use crate::files::{Access, animation as animation_files, model};
use crate::ui;
use crate::ui::theme;

const SIDEBAR_WIDTH: f32 = 330.;
const PANEL_WIDTH: f32 = 370.;
const TRACK_LIST_HEIGHT: f32 = 260.;

/// The model or skeleton attached to this window's playback session.
struct Attached {
    viewport: Entity<Viewport>,
    name: String,
    skeleton: Arc<Skeleton>,
    /// A line naming the resource and, for a dictionary, the member.
    identity: String,
}

/// What the viewport of this window draws.
///
/// The three modes are drawing choices, not capabilities: switching between
/// them changes no clip, no binding, no playhead and no sampled pose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode {
    /// The animated skeleton alone, with every mesh hidden.
    SkeletonOnly,
    /// The skinned geometry alone, with the overlay hidden.
    Geometry,
    /// The skinned geometry with the skeleton overlay over it.
    GeometryWithSkeleton,
}

impl DisplayMode {
    pub fn name(self) -> &'static str {
        match self {
            DisplayMode::SkeletonOnly => "Skeleton",
            DisplayMode::Geometry => "Geometry",
            DisplayMode::GeometryWithSkeleton => "Geometry + Skeleton",
        }
    }

    /// The two visibility calls this mode performs, in order.
    ///
    /// A mode is nothing more than these two writes. Naming them here is what
    /// keeps a mode switch from touching the pose, the clip or the playhead.
    pub fn calls(self) -> [(VisibilityTarget, bool); 2] {
        match self {
            DisplayMode::SkeletonOnly => [
                (VisibilityTarget::Meshes, false),
                (VisibilityTarget::Skeleton, true),
            ],
            DisplayMode::Geometry => [
                (VisibilityTarget::Meshes, true),
                (VisibilityTarget::Skeleton, false),
            ],
            DisplayMode::GeometryWithSkeleton => [
                (VisibilityTarget::Meshes, true),
                (VisibilityTarget::Skeleton, true),
            ],
        }
    }

    /// Whether this mode needs decoded geometry to be meaningful.
    pub fn needs_geometry(self) -> bool {
        !matches!(self, DisplayMode::SkeletonOnly)
    }

    /// Whether this mode can be chosen on a target with `meshes` meshes.
    pub fn available(self, meshes: usize) -> bool {
        !self.needs_geometry() || meshes > 0
    }
}

/// The two drawing switches a [`DisplayMode`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibilityTarget {
    Meshes,
    Skeleton,
}

pub struct AnimationViewer {
    path: PathBuf,
    access: Access,
    gta_root: Option<PathBuf>,
    declared_type: Option<u8>,
    picker: Entity<AnimationPicker>,
    panel: Entity<PlaybackPanel>,
    target: Entity<ui::text_field::TextField>,
    attach_member: Entity<ui::text_field::TextField>,
    attach_note: Option<String>,
    attach_error: Option<String>,
    attached: Option<Attached>,
    /// What the viewport draws. Skeleton-only until the user asks for more.
    display_mode: DisplayMode,
    track_filter: Entity<ui::text_field::TextField>,
    track_scroll: UniformListScrollHandle,
    selected_track: Option<usize>,
    /// The picker generation the panel was last synchronised with.
    synced: Option<u64>,
    cancel: Arc<AtomicBool>,
    _attach_task: Option<Task<()>>,
}

impl AnimationViewer {
    pub fn new(
        path: PathBuf,
        access: Access,
        gta_root: Option<PathBuf>,
        declared_type: Option<u8>,
        cx: &mut Context<Self>,
    ) -> Self {
        let picker = cx.new(|cx| AnimationPicker::new(access.clone(), gta_root.clone(), false, cx));
        let panel = cx.new(|_| PlaybackPanel::new());
        let target = cx.new(|cx| ui::text_field::TextField::new("model or skeleton path", cx));
        let attach_member = cx.new(|cx| ui::text_field::TextField::new("member", cx));
        let track_filter = cx.new(|cx| ui::text_field::TextField::new("Filter tracks", cx));
        cx.observe(&picker, |this, _, cx| {
            this.sync_selection(cx);
            cx.notify();
        })
        .detach();
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        cx.observe(&track_filter, |_, _, cx| cx.notify()).detach();
        picker
            .clone()
            .update(cx, |picker, cx| picker.open(path.clone(), cx));
        Self {
            path,
            access,
            gta_root,
            declared_type,
            picker,
            panel,
            target,
            attach_member,
            attach_note: None,
            attach_error: None,
            attached: None,
            display_mode: DisplayMode::SkeletonOnly,
            track_filter,
            track_scroll: UniformListScrollHandle::new(),
            selected_track: None,
            synced: None,
            cancel: Arc::new(AtomicBool::new(false)),
            _attach_task: None,
        }
    }

    /// Moves the picker's decoded selection into the playback panel.
    ///
    /// A new generation replaces the previous clip: the panel pauses, resets the
    /// playhead to the new clip start and displays its first valid pose, so a
    /// pose from an unrelated binding cannot survive the change.
    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        let selection = self.picker.read(cx).selection().map(|selection| {
            (
                selection.source.clone(),
                selection.slice,
                selection.label.clone(),
                selection.generation,
            )
        });
        match selection {
            Some((source, slice, label, generation)) => {
                if self.synced == Some(generation) {
                    return;
                }
                self.synced = Some(generation);
                self.selected_track = None;
                if let Err(err) = self
                    .panel
                    .clone()
                    .update(cx, |panel, cx| panel.set_clip(source, slice, label, cx))
                {
                    self.attach_error = Some(err);
                }
            }
            None => {
                if self.synced.is_some() {
                    self.synced = None;
                    self.selected_track = None;
                    self.panel
                        .clone()
                        .update(cx, |panel, cx| panel.clear_clip(cx));
                }
            }
        }
    }

    /// Attaches the typed model or skeleton resource.
    fn attach_target(&mut self, cx: &mut Context<Self>) {
        let raw = self.target.read(cx).text().to_string();
        let member = self
            .attach_member
            .read(cx)
            .text()
            .trim()
            .parse::<usize>()
            .ok();
        let Some(path) = animation_files::resolve_resource_path(self.gta_root.as_deref(), &raw)
        else {
            self.attach_error = Some("enter a resource path first".to_string());
            cx.notify();
            return;
        };
        self.attach_error = None;
        self.attach_note = Some("Reading the target.".to_string());
        let access = self.access.clone();
        let gta_root = self.gta_root.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = cancel.clone();
        self._attach_task = Some(cx.spawn(async move |this, cx| {
            let load = cx.background_spawn({
                let path = path.clone();
                let access = access.clone();
                let gta_root = gta_root.clone();
                let cancel = cancel.clone();
                async move {
                    let kind = model::classify_resource(&path, &access, &cancel)?;
                    match kind {
                        model::ResourceKind::Dictionary => {
                            let index = member.unwrap_or(0);
                            let loaded = model::load_dictionary_member(
                                &path,
                                &access,
                                gta_root.as_deref(),
                                index,
                                &cancel,
                            )?;
                            let identity =
                                format!("{} \u{00B7} dictionary member {index}", path.display());
                            Ok::<_, String>((loaded.scene, loaded.name, identity))
                        }
                        _ => {
                            let loaded = model::load_with_cancel(
                                &path,
                                &access,
                                gta_root.as_deref(),
                                &cancel,
                            )?;
                            let identity = path.display().to_string();
                            Ok((loaded.scene, loaded.name, identity))
                        }
                    }
                }
            });
            let result = load.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((scene, name, identity)) => {
                        let Some(skeleton) = scene.skeleton.clone() else {
                            this.attach_error = Some(
                                "the resource carries no skeleton, so it cannot drive animation poses"
                                    .to_string(),
                            );
                            this.attach_note = None;
                            cx.notify();
                            return;
                        };
                        let scene = Arc::new(scene);
                        let viewport = cx.new(|cx| Viewport::new(scene, cx));
                        cx.observe(&viewport, |_, _, cx| cx.notify()).detach();
                        let skeleton = Arc::new(skeleton);
                        this.panel.clone().update(cx, |panel, cx| {
                            panel.attach(viewport.clone(), skeleton.clone(), name.clone(), cx)
                        });
                        this.attached = Some(Attached {
                            viewport,
                            name,
                            skeleton,
                            identity,
                        });
                        // Skeleton-only first: a proxy mesh must not bury the
                        // bones, and the user can enable the geometry.
                        this.apply_display_mode(cx);
                        this.attach_error = None;
                        this.attach_note = None;
                    }
                    Err(err) => {
                        this.attach_error = Some(err);
                        this.attach_note = None;
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn detach(&mut self, cx: &mut Context<Self>) {
        if let Some(attached) = self.attached.take() {
            attached
                .viewport
                .update(cx, |viewport, cx| viewport.set_animation_frame(None, cx));
            self.panel.clone().update(cx, |panel, cx| panel.detach(cx));
        }
        self.display_mode = DisplayMode::SkeletonOnly;
        cx.notify();
    }

    /// Chooses what the viewport draws.
    ///
    /// The mode writes two visibility flags. It never touches the clip, the
    /// binding, the playhead or the sampled pose, so switching is a drawing
    /// change and nothing else.
    fn set_display_mode(&mut self, mode: DisplayMode, cx: &mut Context<Self>) {
        if self.display_mode == mode {
            return;
        }
        self.display_mode = mode;
        self.apply_display_mode(cx);
    }

    fn apply_display_mode(&mut self, cx: &mut Context<Self>) {
        let mode = self.display_mode;
        let Some(attached) = &self.attached else {
            return;
        };
        let viewport = attached.viewport.clone();
        viewport.update(cx, |viewport, cx| {
            for (target, visible) in mode.calls() {
                match target {
                    VisibilityTarget::Meshes => viewport.set_all_meshes_visible(visible, cx),
                    VisibilityTarget::Skeleton => viewport.set_skeleton_visible(visible, cx),
                }
            }
        });
        cx.notify();
    }

    /// The display modes the attached target can offer.
    fn display_modes(&self, cx: &Context<Self>) -> (usize, bool) {
        let Some(attached) = &self.attached else {
            return (0, false);
        };
        let meshes = attached.viewport.read(cx).mesh_count();
        (meshes, meshes > 0)
    }

    fn display_bar(&self, cx: &Context<Self>) -> gpui::AnyElement {
        if self.attached.is_none() {
            return div().into_any_element();
        }
        let (meshes, geometry) = self.display_modes(cx);
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(30.))
            .px_3()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Display"),
            );
        for mode in [
            DisplayMode::SkeletonOnly,
            DisplayMode::Geometry,
            DisplayMode::GeometryWithSkeleton,
        ] {
            let id = match mode {
                DisplayMode::SkeletonOnly => "anim-mode-skeleton",
                DisplayMode::Geometry => "anim-mode-geometry",
                DisplayMode::GeometryWithSkeleton => "anim-mode-both",
            };
            let available = mode.available(meshes);
            bar = bar.child(
                ui::small_button(id, mode.name())
                    .when(self.display_mode == mode, |el| {
                        el.bg(rgb(theme::SELECTION))
                            .border_color(rgb(theme::SELECTION_BORDER))
                    })
                    .when(!available, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(available, |el| {
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.set_display_mode(mode, cx)),
                        )
                    }),
            );
        }
        if !geometry {
            bar = bar.child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("This target carries no mesh geometry; only the skeleton can be shown."),
            );
        }
        bar.into_any_element()
    }

    fn header(&self, cx: &Context<Self>) -> impl IntoElement {
        let document = self.picker.read(cx).document().cloned();
        let (name, key, clips, animations, complete, layout, issues) = match &document {
            Some(document) => (
                document.dictionary.name.clone(),
                document.dictionary.key,
                document.dictionary.clips.len(),
                document.dictionary.animations.len(),
                document.dictionary.complete,
                document.exact_layout,
                document.dictionary.issues.len(),
            ),
            None => (None, None, 0, 0, false, false, 0),
        };
        let path = self.path.display().to_string();
        let native = self
            .declared_type
            .map_or_else(|| "unknown".to_string(), |value| value.to_string());
        let copy_path = path.clone();
        div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(44.))
            .px_3()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.unwrap_or_else(|| {
                        self.path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Animation".to_string())
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "{path}  \u{00B7}  native type {native}  \u{00B7}  key {}  \u{00B7}  {clips} clip(s)  \u{00B7}  {animations} animation(s)  \u{00B7}  {}{}{}",
                        key.map_or_else(|| "-".to_string(), |key| format!("{key:#010x}")),
                        if complete {
                            "structurally complete"
                        } else {
                            "issues recorded"
                        },
                        if layout {
                            "  \u{00B7}  native page layout"
                        } else {
                            "  \u{00B7}  inferred boundary"
                        },
                        if issues > 0 {
                            format!("  \u{00B7}  {issues} decoder issue(s)")
                        } else {
                            String::new()
                        }
                    )),
            )
            .child(
                ui::small_button("anim-copy-path", "Copy Path").on_click(cx.listener(
                    move |_this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                    },
                )),
            )
    }

    fn attach_section(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut section = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("TARGET"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().min_w_0().child(self.target.clone()))
                    .child(
                        ui::small_button("anim-attach", "Attach")
                            .on_click(cx.listener(|this, _, _, cx| this.attach_target(cx))),
                    )
                    .child(
                        ui::small_button("anim-detach", "Detach")
                            .when(self.attached.is_none(), |el| {
                                el.text_color(rgb(theme::TEXT_DISABLED))
                            })
                            .when(self.attached.is_some(), |el| {
                                el.on_click(cx.listener(|this, _, _, cx| this.detach(cx)))
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("dictionary member"),
                    )
                    .child(div().w(px(56.)).child(self.attach_member.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_DISABLED))
                            .child("for a drawable dictionary"),
                    ),
            );
        match &self.attached {
            Some(attached) => {
                section = section
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!(
                                "{} \u{00B7} {} bone(s) \u{00B7} {} root(s)",
                                attached.name,
                                attached.skeleton.bones.len(),
                                attached.skeleton.roots.len()
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_DISABLED))
                            .child(attached.identity.clone()),
                    );
            }
            None => {
                section = section.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("No target attached: clips, bindings and tracks stay inspectable, but nothing can be posed."),
                );
            }
        }
        if let Some(note) = &self.attach_note {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(note.clone()),
            );
        }
        if let Some(error) = &self.attach_error {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::ERROR))
                    .child(error.clone()),
            );
        }
        section
    }

    /// Timing and compression, reported from the decoded block records.
    fn source_section(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let selection = self.picker.read(cx).selection().map(|selection| {
            (
                selection.source.clone(),
                selection.blocks.clone(),
                selection.timing_consistent,
                selection.binding,
                selection.rate,
            )
        });
        let Some((source, blocks, timing_consistent, binding, rate)) = selection else {
            return div().into_any_element();
        };
        let mut classes: BTreeMap<usize, usize> = BTreeMap::new();
        for block in &blocks {
            for (class, count) in block.class_counts.iter().enumerate() {
                if *count > 0 {
                    *classes.entry(class).or_default() += *count as usize;
                }
            }
        }
        let distribution = classes
            .iter()
            .map(|(class, count)| format!("class {class} \u{00D7}{count}"))
            .collect::<Vec<_>>()
            .join(", ");
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "SOURCE \u{00B7} BINDING {binding}"
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "{:.6} s at rate {rate:.6} \u{00B7} {:.6} s of clip time",
                        source.duration,
                        source.duration / rate.max(f32::MIN_POSITIVE)
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "{} sample(s) \u{00B7} {:.6} s apart \u{00B7} {:.3} Hz \u{00B7} {} track(s) \u{00B7} {} block(s)",
                        source.sample_count(),
                        source.sample_interval,
                        if source.sample_interval > 0.0 {
                            1.0 / source.sample_interval
                        } else {
                            0.0
                        },
                        source.tracks.len(),
                        blocks.len()
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "{} \u{00B7} blocks {}",
                        if timing_consistent {
                            "timing consistent"
                        } else {
                            "timing inconsistent"
                        },
                        blocks
                            .iter()
                            .map(|block| format!("[{}]", block.frame_count))
                            .collect::<Vec<_>>()
                            .join(" ")
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "channel classes: {}",
                        if distribution.is_empty() {
                            "none".to_string()
                        } else {
                            distribution
                        }
                    )),
            )
            .into_any_element()
    }

    /// Binding diagnostics for the attached target.
    fn diagnostics_section(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let panel = self.panel.read(cx);
        let Some(session) = panel.session() else {
            return div().into_any_element();
        };
        let summary = session.summary();
        let status = super::binding_sentence(&summary);
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("BINDING"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(if summary.supported() {
                        theme::TEXT_MUTED
                    } else {
                        theme::ERROR
                    }))
                    .child(status),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "{} track(s): {} rotation, {} translation, {} unknown channel \u{00B7} {} driven bone(s) \u{00B7} {} duplicate mapping(s)",
                        summary.total_tracks,
                        summary.rotation_tracks,
                        summary.translation_tracks,
                        summary.unknown_channel_tracks,
                        summary.unique_driven_bones,
                        summary.duplicate_bindings
                    )),
            )
            .into_any_element()
    }

    fn matching_tracks(&self, cx: &Context<Self>) -> (Vec<usize>, Option<(usize, String)>) {
        let panel = self.panel.read(cx);
        let Some(source) = panel.source() else {
            return (Vec::new(), None);
        };
        let filter = self.track_filter.read(cx).text().to_ascii_lowercase();
        let session = panel.session();
        let binding = session.map(|session| session.binding());
        let sample = panel.sample().cloned();
        let rows: Vec<usize> = (0..source.tracks.len())
            .filter(|index| {
                if filter.is_empty() {
                    return true;
                }
                let track = &source.tracks[*index];
                let bone = binding.and_then(|binding| binding.bones.get(*index).copied().flatten());
                let bone_name = bone
                    .and_then(|bone| session.and_then(|session| session.skeleton().bones.get(bone)))
                    .and_then(|bone| bone.name.clone());
                format!(
                    "{} {:#010x} {:#010x} {} {}",
                    index,
                    track.target,
                    track.channel_key,
                    track.channel.name(),
                    bone_name.unwrap_or_default()
                )
                .to_ascii_lowercase()
                .contains(&filter)
            })
            .collect();
        let readout = self
            .selected_track
            .and_then(|index| source.tracks.get(index).map(|track| (index, track)))
            .map(|(index, track)| {
                let text = match &sample {
                    Some(sample) => {
                        let stored = stored_value(&track.samples, sample.source_sample)
                            .unwrap_or_else(|| "no stored value".to_string());
                        let mut text = format!(
                            "track {index} \u{00B7} stored sample {} at {:.6} s: {stored}",
                            sample.source_sample, sample.source_time
                        );
                        // The applied value is the delta the sampled pose holds,
                        // so it is the number the renderer used and not a second
                        // interpolation computed here.
                        match sample.applied.get(index).copied().flatten() {
                            Some(delta) => {
                                let rotation = delta.rotation;
                                let translation = delta.translation;
                                text.push_str(&format!(
                                    " \u{00B7} applied rotation ({:.5}, {:.5}, {:.5}, {:.5}) translation ({:.5}, {:.5}, {:.5})",
                                    rotation.x,
                                    rotation.y,
                                    rotation.z,
                                    rotation.w,
                                    translation.x,
                                    translation.y,
                                    translation.z
                                ));
                            }
                            None => text.push_str(" \u{00B7} applied to no bone"),
                        }
                        text.push_str(match sample.rule {
                            SampleRule::Stored => " \u{00B7} stored rule: nearest stored sample",
                            SampleRule::Smooth => {
                                " \u{00B7} smooth rule: generic interpolation between stored samples, not native playback"
                            }
                        });
                        text
                    }
                    None => format!("track {index}: attach a target to read sampled values"),
                };
                (index, text)
            });
        (rows, readout)
    }

    fn track_rows(
        &self,
        range: std::ops::Range<usize>,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let panel = self.panel.read(cx);
        let Some(source) = panel.source() else {
            return Vec::new();
        };
        let (rows, _) = self.matching_tracks(cx);
        let session = panel.session();
        let binding = session.map(|session| session.binding());
        let sample = panel.sample();
        let selected = self.selected_track;
        range
            .filter_map(|position| rows.get(position).copied())
            .map(|index| {
                let track = &source.tracks[index];
                let resolution =
                    match binding.map(|binding| binding.bones.get(index).copied().flatten()) {
                        Some(Some(bone)) => {
                            let name = session
                                .and_then(|session| session.skeleton().bones.get(bone))
                                .and_then(|bone| bone.name.clone())
                                .unwrap_or_else(|| format!("bone {bone}"));
                            format!("bone {bone} {name}")
                        }
                        Some(None) => "unresolved, ambiguous or not skeletal".to_string(),
                        None => "no target attached".to_string(),
                    };
                let value = sample
                    .and_then(|sample| stored_value(&track.samples, sample.source_sample))
                    .map(|value| format!("  \u{00B7}  {value}"))
                    .unwrap_or_default();
                let detail = format!(
                    "{} \u{00B7} {:#010x} \u{00B7} target {:#010x} \u{00B7} {}{}",
                    track.channel.name(),
                    track.channel_key,
                    track.target,
                    describe_value(&track.samples),
                    value
                );
                div()
                    .id(("anim-track", index))
                    .h(px(30.))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap_0p5()
                    .px_2()
                    .cursor_pointer()
                    .when(selected == Some(index), |el| el.bg(rgb(theme::SELECTION)))
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_track = Some(index);
                        cx.notify();
                    }))
                    .child(div().text_xs().truncate().child(format!("track {index}")))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!("{detail}  \u{00B7}  {resolution}")),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn tracks_section(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let panel = self.panel.read(cx);
        let Some(source) = panel.source() else {
            return div().into_any_element();
        };
        let count = source.tracks.len();
        let (rows, readout) = self.matching_tracks(cx);
        let shown = rows.len();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .border_t_1()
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
                            .child(format!("TRACKS \u{00B7} {count}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_DISABLED))
                            .child(format!("{shown} shown")),
                    ),
            )
            .child(div().px_3().pb_1().child(self.track_filter.clone()))
            .child(
                gpui::uniform_list(
                    "anim-tracks",
                    shown,
                    cx.processor(|this, range, _window, cx| this.track_rows(range, cx)),
                )
                .track_scroll(&self.track_scroll)
                .h(px(TRACK_LIST_HEIGHT)),
            )
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(match readout {
                        Some((_, text)) => text,
                        None => {
                            "Select a track to read its stored value at the playhead.".to_string()
                        }
                    }),
            )
            .into_any_element()
    }

    fn status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let renderer = self
            .attached
            .as_ref()
            .map(|attached| match &attached.viewport.read(cx).status {
                RendererStatus::Starting => "renderer starting".to_string(),
                RendererStatus::Ready { adapter, backend } => format!("{adapter} ({backend})"),
                RendererStatus::Failed(err) => format!("renderer error: {err}"),
            })
            .unwrap_or_else(|| "no target".to_string());
        let panel = self.panel.read(cx);
        let right = match panel.session() {
            Some(session) => format!(
                "{}  \u{00B7}  {:.2}x  \u{00B7}  {}  \u{00B7}  {}",
                session.state().name(),
                session.speed(),
                if session.looping() { "loop" } else { "once" },
                match session.rule() {
                    SampleRule::Stored => "stored",
                    SampleRule::Smooth => "smooth",
                }
            ),
            None => "no session".to_string(),
        };
        // Frames submitted and completed, and what the render thread uploaded.
        // Sustained playback shows one scene upload for any number of frames.
        let renderer_work = self
            .attached
            .as_ref()
            .map(|attached| {
                let viewport = attached.viewport.read(cx);
                let (submitted, completed) = viewport.request_counts();
                let uploads = viewport.uploads();
                format!(
                    "{submitted} frame(s) submitted, {completed} completed \u{00B7} {} scene upload(s), {} pose update(s)",
                    uploads.scene_uploads, uploads.pose_updates
                )
            })
            .unwrap_or_default();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .h(px(26.))
            .px_3()
            .bg(rgb(theme::PANEL))
            .border_t_1()
            .border_color(rgb(theme::BORDER))
            .text_xs()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(renderer),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(theme::TEXT_DISABLED))
                    .child(renderer_work),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(right),
            )
    }
}

impl Drop for AnimationViewer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Render for AnimationViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let centre = match &self.attached {
            Some(attached) => div()
                .flex()
                .flex_col()
                .size_full()
                .child(self.display_bar(cx))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .child(attached.viewport.clone()),
                )
                .into_any_element(),
            None => ui::centered_message(
                "Attach a model or skeleton to play this clip.",
                Some(
                    "Clips, bindings, source timing and tracks are inspectable without one."
                        .to_string(),
                ),
            )
            .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .font_family(theme::UI_FONT)
            .text_sm()
            .child(self.header(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(px(SIDEBAR_WIDTH))
                            .h_full()
                            .overflow_hidden()
                            .bg(rgb(theme::PANEL))
                            .border_r_1()
                            .border_color(rgb(theme::BORDER))
                            .child(self.picker.clone()),
                    )
                    .child(div().flex().flex_1().min_w_0().h_full().child(centre))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(px(PANEL_WIDTH))
                            .h_full()
                            .overflow_hidden()
                            .bg(rgb(theme::PANEL))
                            .border_l_1()
                            .border_color(rgb(theme::BORDER))
                            .child(self.attach_section(cx))
                            .child(self.source_section(cx))
                            .child(self.diagnostics_section(cx))
                            .child(self.panel.clone())
                            .child(self.tracks_section(cx)),
                    ),
            )
            .child(self.status_bar(cx))
    }
}

/// A readable description of one track's stored values.
fn describe_value(samples: &Samples) -> String {
    match samples {
        Samples::Rotations(values) => {
            format!("{} rotation(s), {}", values.len(), constant_label(values))
        }
        Samples::Translations(values) => {
            format!(
                "{} translation(s), {}",
                values.len(),
                constant_label(values)
            )
        }
        Samples::Scalars(values) => {
            format!("{} scalar(s), {}", values.len(), constant_label(values))
        }
        Samples::Undecoded { value_type } => format!("undecoded value type {value_type:#x}"),
    }
}

fn constant_label<T: PartialEq>(values: &[T]) -> String {
    if values.len() > 1 && values.windows(2).all(|pair| pair[0] == pair[1]) {
        "constant".to_string()
    } else {
        "animated".to_string()
    }
}

/// One stored value formatted for the inspector.
///
/// This reads the stored sample, never an interpolated one: the inspector
/// reports what the source holds, and the panel's status line says which
/// sampling policy is in force.
fn stored_value(samples: &Samples, index: usize) -> Option<String> {
    match samples {
        Samples::Rotations(values) => values.get(index).map(|value| {
            format!(
                "({:.5}, {:.5}, {:.5}, {:.5})",
                value.x, value.y, value.z, value.w
            )
        }),
        Samples::Translations(values) => values
            .get(index)
            .map(|value| format!("({:.5}, {:.5}, {:.5})", value.x, value.y, value.z)),
        Samples::Scalars(values) => values.get(index).map(|value| format!("{value:.5}")),
        Samples::Undecoded { .. } => None,
    }
}

/// Opens the Animation Viewer window.
pub fn open(
    path: PathBuf,
    access: Access,
    gta_root: Option<PathBuf>,
    declared_type: Option<u8>,
    cx: &mut App,
) {
    let title = format!(
        "{} - Animation",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Animation".to_string())
    );
    let options = super::texture::window_options(title, gpui::size(px(1400.), px(860.)), cx);
    if let Err(err) = cx.open_window(options, |window, cx| {
        ui::close_through_gpui(window, cx);
        cx.new(|cx| AnimationViewer::new(path, access, gta_root, declared_type, cx))
    }) {
        log::error!("failed to open animation viewer: {err:#}");
    }
}

#[cfg(test)]
mod tests;
