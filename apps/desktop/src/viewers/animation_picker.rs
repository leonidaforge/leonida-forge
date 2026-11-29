//! The clip and binding browser shared by the Animation Viewer and the Model
//! Viewer's animation workflow.
//!
//! The picker owns the decoded dictionary and the clip and binding selection. It
//! decodes one source animation at a time, in the background, and carries a
//! generation so a superseded decode cannot replace a newer selection.
//!
//! No source animation is decoded to enumerate the dictionary: clip rows come
//! from the clip records alone, and a source is decoded only when a binding is
//! chosen.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    App, Context, Entity, FontWeight, Render, Task, UniformListScrollHandle, Window, div,
    prelude::*, px, rgb,
};
use lforge_animation::{ClipSlice, SourceAnimation};
use lforge_rage9::clip;

use crate::files::Access;
use crate::files::animation::{self, LoadedAnimation};
use crate::ui;
use crate::ui::theme;

const ROW_HEIGHT: f32 = 34.;
const CLIP_LIST_HEIGHT: f32 = 200.;

/// What a decode request does to a busy queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOutcome {
    /// Nothing is running, so the request starts at once.
    Start,
    /// A decode is running; this request replaces the waiting slot.
    Wait,
}

/// What a finished decode may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishOutcome {
    /// The result is the newest request and nothing waits behind it.
    Apply,
    /// A newer request waits: the result is dropped and `usize` starts.
    Superseded(usize),
    /// The result belongs to a request that was replaced or cleared.
    Stale,
}

/// One running source decode and one waiting request.
///
/// This is the whole bound on background decoding: a click burst can run one
/// decoder and queue one replacement, so the number of active decoders cannot
/// grow with the click rate. The struct holds no GPUI state, so the bound is
/// asserted directly in a test.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecodeQueue {
    running: Option<u64>,
    pending: Option<usize>,
}

impl DecodeQueue {
    /// Records a new request for `slot`.
    pub fn request(&mut self, slot: usize) -> RequestOutcome {
        if self.running.is_some() {
            self.pending = Some(slot);
            RequestOutcome::Wait
        } else {
            RequestOutcome::Start
        }
    }

    /// Records that the decode for `generation` started.
    pub fn start(&mut self, generation: u64) {
        self.running = Some(generation);
    }

    /// Records that the decode for `generation` finished.
    pub fn finish(&mut self, generation: u64) -> FinishOutcome {
        if self.running != Some(generation) {
            return FinishOutcome::Stale;
        }
        self.running = None;
        match self.pending.take() {
            Some(next) => FinishOutcome::Superseded(next),
            None => FinishOutcome::Apply,
        }
    }

    /// Drops the running and the waiting request.
    pub fn clear(&mut self) {
        self.running = None;
        self.pending = None;
    }

    pub fn busy(&self) -> bool {
        self.running.is_some() || self.pending.is_some()
    }

    #[cfg(test)]
    pub fn running(&self) -> Option<u64> {
        self.running
    }

    #[cfg(test)]
    pub fn pending(&self) -> Option<usize> {
        self.pending
    }
}

/// One decoded slice, ready for a playback session.
pub struct Selection {
    pub source: Arc<SourceAnimation>,
    pub slice: ClipSlice,
    pub label: String,
    pub binding: usize,
    pub generation: u64,
    pub rate: f32,
    /// The decoded block records, kept for the compression and timing report.
    pub blocks: Vec<clip::Block>,
    /// Whether the blocks stitched to the declared sample count.
    pub timing_consistent: bool,
}

enum State {
    Empty,
    Loading,
    Ready(Arc<LoadedAnimation>),
    Failed(String),
}

pub struct AnimationPicker {
    path: Entity<ui::text_field::TextField>,
    access: Access,
    gta_root: Option<PathBuf>,
    opened: Option<PathBuf>,
    state: State,
    filter: Entity<ui::text_field::TextField>,
    scroll: UniformListScrollHandle,
    clip: Option<usize>,
    binding: Option<usize>,
    /// Whether the binding was chosen automatically because the clip has one.
    auto_selected: bool,
    selection: Option<Selection>,
    decoding: bool,
    decode_error: Option<String>,
    generation: u64,
    /// One running decode and one waiting request.
    queue: DecodeQueue,
    /// Cancels the running decode when a newer selection arrives.
    decode_cancel: Arc<AtomicBool>,
    /// Sources this picker asked the decoder for.
    decode_requests: u64,
    /// The compact layout hides the resource path row, for a host that already
    /// shows its own.
    compact: bool,
    cancel: Arc<AtomicBool>,
    _task: Option<Task<()>>,
}

impl AnimationPicker {
    pub fn new(
        access: Access,
        gta_root: Option<PathBuf>,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = cx.new(|cx| ui::text_field::TextField::new("animation resource path", cx));
        let filter = cx.new(|cx| ui::text_field::TextField::new("Filter clips, keys", cx));
        cx.observe(&filter, |_, _, cx| cx.notify()).detach();
        Self {
            path,
            access,
            gta_root,
            opened: None,
            state: State::Empty,
            filter,
            scroll: UniformListScrollHandle::new(),
            clip: None,
            binding: None,
            auto_selected: false,
            selection: None,
            decoding: false,
            decode_error: None,
            generation: 0,
            queue: DecodeQueue::default(),
            decode_cancel: Arc::new(AtomicBool::new(false)),
            decode_requests: 0,
            compact,
            cancel: Arc::new(AtomicBool::new(false)),
            _task: None,
        }
    }

    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    pub fn document(&self) -> Option<&Arc<LoadedAnimation>> {
        match &self.state {
            State::Ready(document) => Some(document),
            _ => None,
        }
    }

    /// Loads a dictionary from a path the user typed.
    pub fn open_typed(&mut self, cx: &mut Context<Self>) {
        let raw = self.path.read(cx).text().to_string();
        self.open_raw(&raw, cx);
    }

    /// Loads a dictionary from a typed or canonical path.
    ///
    /// `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft` is the
    /// canonical form; the archive layer reads the same resource as
    /// `<root>\packs.rpf\0x7966580C5FE53CBD.rpf\0xC9888B65009B33B7.zft`, so the
    /// separators are translated and a relative path is rooted at the
    /// installation folder when one is known.
    pub fn open_raw(&mut self, raw: &str, cx: &mut Context<Self>) {
        let Some(path) = animation::resolve_resource_path(self.gta_root.as_deref(), raw) else {
            self.state = State::Failed("enter a resource path first".to_string());
            cx.notify();
            return;
        };
        self.open(path, cx);
    }

    /// Loads a dictionary from a resolved filesystem path, including archive
    /// segments.
    pub fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.decode_cancel.store(true, Ordering::Relaxed);
        self.queue.clear();
        self.decoding = false;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.opened = Some(path.clone());
        self.state = State::Loading;
        self.clip = None;
        self.binding = None;
        self.selection = None;
        self.decode_error = None;
        self.generation = self.generation.wrapping_add(1);
        cx.notify();
        let access = self.access.clone();
        let load_path = path.clone();
        let load =
            cx.background_spawn(
                async move { animation::load_dictionary(&load_path, &access, &cancel) },
            );
        self._task = Some(cx.spawn(async move |this, cx| {
            let result = load.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(document) => this.state = State::Ready(Arc::new(document)),
                    Err(err) => this.state = State::Failed(err),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn filter_text(&self, cx: &App) -> String {
        self.filter.read(cx).text().to_ascii_lowercase()
    }

    fn filtered(&self, cx: &App) -> Vec<usize> {
        let State::Ready(document) = &self.state else {
            return Vec::new();
        };
        let filter = self.filter_text(cx);
        (0..document.dictionary.clips.len())
            .filter(|index| {
                if filter.is_empty() {
                    return true;
                }
                let clip = &document.dictionary.clips[*index];
                let name = clip.name.as_deref().unwrap_or("").to_ascii_lowercase();
                let key = format!("{:#010x}", clip.key);
                let at = format!("+{:#x}", clip.at);
                name.contains(&filter) || key.contains(&filter) || at.contains(&filter)
            })
            .collect()
    }

    fn sampleable_bindings(&self, index: usize) -> Vec<usize> {
        match &self.state {
            State::Ready(document) => document
                .dictionary
                .clips
                .get(index)
                .map(|clip| {
                    clip.bindings
                        .iter()
                        .enumerate()
                        .filter(|(_, binding)| binding.animation.is_some())
                        .map(|(slot, _)| slot)
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn select_clip(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.clip == Some(index) {
            return;
        }
        self.clip = Some(index);
        self.binding = None;
        self.selection = None;
        self.decode_error = None;
        self.auto_selected = false;
        self.generation = self.generation.wrapping_add(1);
        let sampleable = self.sampleable_bindings(index);
        if let Some(slot) = solo_binding(&sampleable) {
            // One sampleable binding needs no choice, but the selection is shown.
            self.auto_selected = true;
            self.select_binding(slot, cx);
        } else {
            cx.notify();
        }
    }

    fn select_binding(&mut self, slot: usize, cx: &mut Context<Self>) {
        let State::Ready(document) = &self.state else {
            return;
        };
        let Some(clip_index) = self.clip else {
            return;
        };
        let Some(clip) = document.dictionary.clips.get(clip_index) else {
            return;
        };
        let Some(binding) = clip.bindings.get(slot).copied() else {
            return;
        };
        if binding.animation.is_none() {
            self.decode_error = Some("this binding names no animation".to_string());
            cx.notify();
            return;
        }
        if let Err(err) = ClipSlice::from_binding(&binding) {
            self.decode_error = Some(format!("this binding's interval is unusable: {err}"));
            cx.notify();
            return;
        }
        if self.opened.is_none() {
            self.decode_error = Some("the resource path is unknown".to_string());
            cx.notify();
            return;
        }
        self.binding = Some(slot);
        self.selection = None;
        self.decode_error = None;
        self.request_decode(slot, cx);
    }

    /// Asks for one source decode, keeping at most one running and one waiting.
    ///
    /// A click burst therefore costs one decoder running to completion plus one
    /// waiting request; the waiting slot is overwritten by each newer click, so
    /// the number of background decoders cannot grow with the click rate.
    fn request_decode(&mut self, slot: usize, cx: &mut Context<Self>) {
        match self.queue.request(slot) {
            RequestOutcome::Wait => {
                // The running decode is no longer wanted; stopping it keeps the
                // wait for the newest selection short.
                self.decode_cancel.store(true, Ordering::Relaxed);
                self.decoding = true;
                cx.notify();
            }
            RequestOutcome::Start => self.start_decode(slot, cx),
        }
    }

    /// Starts one decode for `slot`.
    fn start_decode(&mut self, slot: usize, cx: &mut Context<Self>) {
        let State::Ready(document) = &self.state else {
            return;
        };
        let Some(clip_index) = self.clip else {
            return;
        };
        let Some(clip) = document.dictionary.clips.get(clip_index) else {
            return;
        };
        let Some(binding) = clip.bindings.get(slot).copied() else {
            return;
        };
        let Some(at) = binding.animation else {
            return;
        };
        let Ok(slice) = ClipSlice::from_binding(&binding) else {
            return;
        };
        let Some(path) = self.opened.clone() else {
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.queue.start(generation);
        self.decoding = true;
        self.decode_requests = self.decode_requests.saturating_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.decode_cancel = cancel.clone();
        let key = binding.animation_key;
        let rate = binding.rate;
        let access = self.access.clone();
        let clip_name = clip.name.clone();
        cx.notify();
        let decode = cx.background_spawn(async move {
            animation::decode_source(&path, &access, &cancel, at, key)
        });
        cx.spawn(async move |this, cx| {
            let result = decode.await;
            this.update(cx, |this, cx| {
                this.finish_decode(
                    generation, slot, at, key, rate, slice, clip_name, result, cx,
                )
            })
            .ok();
        })
        .detach();
    }

    /// Applies or drops one finished decode, then starts the waiting request.
    #[allow(clippy::too_many_arguments)]
    fn finish_decode(
        &mut self,
        generation: u64,
        slot: usize,
        at: u32,
        key: u32,
        rate: f32,
        slice: ClipSlice,
        clip_name: Option<String>,
        result: Result<lforge_rage9::clip::Animation, String>,
        cx: &mut Context<Self>,
    ) {
        let outcome = self.queue.finish(generation);
        // A result is only applied while it is still the newest request and
        // nothing newer is waiting behind it.
        let current = matches!(outcome, FinishOutcome::Apply) && generation == self.generation;
        if current {
            self.decoding = false;
            match result {
                Ok(animation) => match SourceAnimation::from_native(&animation) {
                    Ok(source) => {
                        let label = format!(
                            "{}  \u{00B7}  binding {slot}  \u{00B7}  {key:#010x} at +{at:#x}",
                            clip_name.as_deref().unwrap_or("unnamed clip")
                        );
                        self.selection = Some(Selection {
                            source: Arc::new(source),
                            slice,
                            label,
                            binding: slot,
                            generation,
                            rate,
                            blocks: animation.blocks.clone(),
                            timing_consistent: animation.timing_consistent,
                        });
                    }
                    Err(err) => self.decode_error = Some(format!("the source is unusable: {err}")),
                },
                Err(err) => self.decode_error = Some(err),
            }
        }
        cx.notify();
        if let FinishOutcome::Superseded(next) = outcome {
            self.start_decode(next, cx);
        }
    }

    /// Clears the clip and binding selection and the decoded source.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.decode_cancel.store(true, Ordering::Relaxed);
        self.queue.clear();
        self.decoding = false;
        self.clip = None;
        self.binding = None;
        self.selection = None;
        self.decode_error = None;
        self.generation = self.generation.wrapping_add(1);
        cx.notify();
    }

    /// Whether a decode is running or waiting.
    pub fn decoding(&self) -> bool {
        self.queue.busy()
    }

    fn clip_rows(
        &self,
        range: std::ops::Range<usize>,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let State::Ready(document) = &self.state else {
            return Vec::new();
        };
        let filtered = self.filtered(cx);
        let selected = self.clip;
        range
            .filter_map(|position| filtered.get(position).copied())
            .map(|index| {
                let clip = &document.dictionary.clips[index];
                let name = clip
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("{:#010x}", clip.key));
                let duration = clip
                    .duration
                    .map_or_else(|| "-".to_string(), |value| format!("{value:.3} s"));
                let auto = clip.bindings.iter().filter(|b| b.animation.is_some()).count();
                let detail = format!(
                    "{duration}  \u{00B7}  {}  \u{00B7}  {} binding(s)  \u{00B7}  {auto} sampleable  \u{00B7}  {:#010x}",
                    animation::form_label(clip.form),
                    clip.bindings.len(),
                    clip.key
                );
                div()
                    .id(("anim-clip", index))
                    .h(px(ROW_HEIGHT))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap_0p5()
                    .px_2()
                    .cursor_pointer()
                    .when(selected == Some(index), |el| el.bg(rgb(theme::SELECTION)))
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_clip(index, cx);
                    }))
                    .child(div().text_xs().truncate().child(name))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(detail),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn bindings_section(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let State::Ready(document) = &self.state else {
            return div().into_any_element();
        };
        let Some(clip_index) = self.clip else {
            return div()
                .px_3()
                .py_2()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Select a clip to see its bindings.")
                .into_any_element();
        };
        let Some(clip) = document.dictionary.clips.get(clip_index) else {
            return div().into_any_element();
        };
        let sampleable = self.sampleable_bindings(clip_index);
        let mut section = div().flex().flex_col().gap_1().px_3().py_2().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(format!("BINDINGS \u{00B7} {}", sampleable.len())),
                )
                .child(div().text_xs().text_color(rgb(theme::TEXT_MUTED)).child(
                    if self.auto_selected && self.binding.is_some() {
                        "one sampleable binding, selected automatically".to_string()
                    } else if sampleable.len() > 1 {
                        "choose a binding to play".to_string()
                    } else {
                        String::new()
                    },
                )),
        );
        if sampleable.is_empty() {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("This clip names no animation this build decodes."),
            );
        }
        for (slot, binding) in clip.bindings.iter().enumerate() {
            let exists = binding.animation.is_some();
            let selected = self.binding == Some(slot);
            let duration = binding.duration();
            let detail = match binding.animation {
                Some(at) => format!(
                    "key {:#010x} at +{at:#x}  \u{00B7}  {:.6}..{:.6} s  \u{00B7}  rate {:.6}  \u{00B7}  {duration:.6} s",
                    binding.animation_key, binding.start_time, binding.end_time, binding.rate
                ),
                None => format!(
                    "key {:#010x}  \u{00B7}  no animation",
                    binding.animation_key
                ),
            };
            section = section.child(
                div()
                    .id(("anim-binding", slot))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(selected, |el| el.bg(rgb(theme::SELECTION)))
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.auto_selected = false;
                        this.select_binding(slot, cx);
                    }))
                    .child(div().text_xs().child(format!(
                        "binding {slot}{}",
                        if exists { "" } else { " (unavailable)" }
                    )))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(detail),
                    ),
            );
        }
        if let Some(error) = &self.decode_error {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::ERROR))
                    .child(error.clone()),
            );
        }
        if let Some(selection) = &self.selection {
            let source = &selection.source;
            let range = selection.slice.sample_range(source);
            section = section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!(
                                "SOURCE \u{00B7} key {:#010x} at +{:#x} \u{00B7} {} sample(s) over {:.6} s \u{00B7} {} track(s)",
                                source.provenance.key,
                                source.provenance.at,
                                source.sample_count(),
                                source.duration,
                                source.tracks.len()
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(match range {
                                Ok(range) => format!(
                                    "slice {:.6}..{:.6} s at rate {:.6} \u{00B7} source samples {}..={} \u{00B7} clip {:.6} s",
                                    selection.slice.source_start,
                                    selection.slice.source_end,
                                    selection.rate,
                                    range.start(),
                                    range.end(),
                                    selection.slice.duration()
                                ),
                                Err(err) => format!("slice unusable: {err}"),
                            }),
                    )
                    .child(
                        // The decode bound in one line: one running, one waiting,
                        // and a count that only grows with an actual decode.
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_DISABLED))
                            .child(format!(
                                "{} source decode(s) requested{}",
                                self.decode_requests,
                                if self.decoding() {
                                    " \u{00B7} one running, one waiting"
                                } else {
                                    ""
                                }
                            )),
                    ),
            );
        }
        section.into_any_element()
    }
}

impl Render for AnimationPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut section = div().flex().flex_col().gap_1();
        if !self.compact {
            let mut row = div()
                .flex()
                .items_center()
                .gap_1()
                .px_3()
                .pt_2()
                .child(div().flex_1().min_w_0().child(self.path.clone()));
            row = row.child(
                ui::small_button("anim-open", "Open")
                    .on_click(cx.listener(|this, _, _, cx| this.open_typed(cx))),
            );
            section = section.child(row);
        }
        match &self.state {
            State::Empty => {
                section = section.child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("Open an animation dictionary to list its clips."),
                );
            }
            State::Loading => {
                section = section.child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("Reading the dictionary."),
                );
            }
            State::Failed(err) => {
                section = section.child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(rgb(theme::ERROR))
                        .child(err.clone()),
                );
            }
            State::Ready(document) => {
                let clips = self.filtered(cx);
                let dictionary = &document.dictionary;
                section = section.child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(format!(
                            "{} \u{00B7} {} clip(s) \u{00B7} {} animation(s) \u{00B7} {} \u{00B7} {}",
                            document.name,
                            dictionary.clips.len(),
                            dictionary.animations.len(),
                            if dictionary.complete {
                                "structurally complete"
                            } else {
                                "issues recorded"
                            },
                            if document.exact_layout {
                                "native page layout"
                            } else {
                                "inferred boundary"
                            }
                        )),
                );
                section = section.child(div().px_3().child(self.filter.clone()));
                section = section.child(
                    gpui::uniform_list(
                        "anim-clip-list",
                        clips.len(),
                        cx.processor(|this, range, _window, cx| this.clip_rows(range, cx)),
                    )
                    .track_scroll(&self.scroll)
                    .h(px(CLIP_LIST_HEIGHT))
                    .border_t_1()
                    .border_b_1()
                    .border_color(rgb(theme::BORDER)),
                );
                if !dictionary.issues.is_empty() {
                    section = section.child(
                        div()
                            .px_3()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!(
                                "{} decoder issue(s); the first is: {}",
                                dictionary.issues.len(),
                                dictionary.issues[0]
                            )),
                    );
                }
            }
        }
        section = section.child(self.bindings_section(cx));
        section
    }
}

/// The binding a clip selects by itself, if it has exactly one.
///
/// A clip with several sampleable bindings returns `None`: choosing one of them
/// is the user's decision, and the picker never guesses.
pub fn solo_binding(sampleable: &[usize]) -> Option<usize> {
    match sampleable {
        [only] => Some(*only),
        _ => None,
    }
}

impl Drop for AnimationPicker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.decode_cancel.store(true, Ordering::Relaxed);
        self.queue.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_queue_starts_the_first_request() {
        let mut queue = DecodeQueue::default();
        assert_eq!(queue.request(0), RequestOutcome::Start);
        queue.start(1);
        assert_eq!(queue.running(), Some(1));
        assert!(queue.busy());
        assert_eq!(queue.finish(1), FinishOutcome::Apply);
        assert!(!queue.busy());
    }

    #[test]
    fn a_click_burst_keeps_one_running_and_one_waiting_request() {
        let mut queue = DecodeQueue::default();
        assert_eq!(queue.request(0), RequestOutcome::Start);
        queue.start(1);
        for slot in 1..100 {
            assert_eq!(queue.request(slot), RequestOutcome::Wait);
            // The bound is structural: one running generation, one pending slot.
            assert_eq!(queue.running(), Some(1));
            assert_eq!(queue.pending(), Some(slot));
        }
    }

    #[test]
    fn a_newer_request_replaces_the_waiting_one() {
        let mut queue = DecodeQueue::default();
        queue.request(0);
        queue.start(7);
        queue.request(1);
        queue.request(2);
        assert_eq!(queue.pending(), Some(2));
    }

    #[test]
    fn a_superseded_decode_is_dropped_and_the_waiter_starts() {
        let mut queue = DecodeQueue::default();
        queue.request(0);
        queue.start(1);
        queue.request(3);
        assert_eq!(queue.finish(1), FinishOutcome::Superseded(3));
        assert_eq!(queue.running(), None);
        assert_eq!(queue.pending(), None);
        queue.start(2);
        assert_eq!(queue.finish(2), FinishOutcome::Apply);
    }

    #[test]
    fn a_completion_of_a_cancelled_request_is_stale() {
        let mut queue = DecodeQueue::default();
        queue.request(0);
        queue.start(1);
        queue.clear();
        assert_eq!(queue.finish(1), FinishOutcome::Stale);
        assert!(!queue.busy());
    }

    #[test]
    fn clearing_drops_the_running_and_the_waiting_request() {
        let mut queue = DecodeQueue::default();
        queue.request(0);
        queue.start(1);
        queue.request(2);
        queue.clear();
        assert!(!queue.busy());
        assert_eq!(queue.finish(1), FinishOutcome::Stale);
    }

    #[test]
    fn a_finished_decode_without_a_waiter_is_applied_once() {
        let mut queue = DecodeQueue::default();
        queue.request(0);
        queue.start(5);
        assert_eq!(queue.finish(5), FinishOutcome::Apply);
        // The same completion cannot be applied twice.
        assert_eq!(queue.finish(5), FinishOutcome::Stale);
    }

    #[test]
    fn only_a_clip_with_one_sampleable_binding_selects_it_by_itself() {
        assert_eq!(solo_binding(&[0]), Some(0));
        assert_eq!(solo_binding(&[2]), Some(2));
        assert_eq!(solo_binding(&[]), None);
        // The three-binding reference clip is the case that must not guess.
        assert_eq!(solo_binding(&[0, 1, 2]), None);
        assert_eq!(solo_binding(&[1, 2]), None);
    }
}
