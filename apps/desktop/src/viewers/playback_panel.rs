//! Playback controls, timeline and sampling diagnostics for one window.
//!
//! One panel belongs to one window. It owns the [`AnimationSession`] and drives
//! it from a monotonic [`Instant`], so the Animation Viewer, the Model Viewer
//! and the Drawable Dictionary Viewer share this control surface rather than
//! each implementing a clock, a timeline and a binding selector.
//!
//! The state a lifecycle test needs to observe lives in [`PlaybackCore`]: the
//! clip, the session built against one skeleton, the last sample and the work
//! counters. The panel adds the viewport, the pointer handling and the render
//! calls around it. A test drives the core with an explicit clock instead of
//! sleeping, so no assertion here waits on real time.
//!
//! The panel requests animation frames only while the session is playing. A
//! paused, stopped, ended or unloaded panel renders when something else changes
//! the window and does nothing in between: no sampling, no pose upload and no
//! frame requests.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Bounds, Context, DispatchPhase, Entity, FontWeight, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, Window, canvas, div, fill, prelude::*, px,
    rgb, size,
};
use lforge_animation::{AnimationSession, ClipSlice, SampleRule, SourceAnimation};
use lforge_scene::{PoseDelta, Skeleton};

use super::PoseFrame;
use super::viewport::Viewport;
use crate::ui;
use crate::ui::theme;

/// The shortest interval between two sampled playback frames.
///
/// The clock is not quantised by this: the position always comes from elapsed
/// monotonic time. The guard only stops a burst of unrelated window redraws
/// from sampling and uploading the same instant repeatedly.
const MIN_SAMPLE_INTERVAL: Duration = Duration::from_millis(8);

/// The playback speeds the panel offers.
pub const SPEEDS: [f32; 5] = [0.25, 0.5, 1.0, 1.5, 2.0];

/// What the last successful sample produced.
#[derive(Debug, Clone, PartialEq)]
pub struct SampleInfo {
    pub clip_time: f32,
    pub source_time: f32,
    pub source_sample: usize,
    pub driven_bones: usize,
    pub unresolved_targets: usize,
    pub unsupported_channels: usize,
    pub interpolated: bool,
    /// The rule the sample was taken under.
    pub rule: SampleRule,
    /// The local delta the pose applied, indexed like the source tracks.
    ///
    /// `None` for a track the binding did not resolve. The value is the one the
    /// applied pose holds, so a track inspector can print what the pose used
    /// without evaluating a second, independent interpolation.
    pub applied: Vec<Option<PoseDelta>>,
}

/// The clip the owning view selected, kept until it is replaced.
pub struct PendingClip {
    pub source: Arc<SourceAnimation>,
    pub slice: ClipSlice,
    pub label: String,
}

/// Work one panel did, so a lifecycle test can assert that an idle panel does
/// none. Counters are monotonic and never reset while the panel lives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PanelCounters {
    /// Sessions built for an attached target and a selected clip.
    pub session_builds: u64,
    /// Times a pose was sampled from the session.
    pub sample_requests: u64,
    /// Poses handed to a viewport.
    pub uploads: u64,
    /// Animation frames requested by the panel's own playback tick.
    pub frame_requests: u64,
}

/// The sentence one host shows for a session's binding diagnostics.
///
/// The Animation Viewer, the Model Viewer's animation section and the Drawable
/// Dictionary Viewer print the same words for the same numbers.
pub fn binding_sentence(summary: &lforge_animation::SessionSummary) -> String {
    if !summary.supported() {
        return "no supported skeletal track resolves on this target".to_string();
    }
    if summary.partial() {
        return format!(
            "partial binding \u{00B7} {} of {} recognised skeletal track(s) resolved \u{00B7} {} unresolved \u{00B7} {} distinct unresolved target(s) \u{00B7} {} ambiguous",
            summary.resolved_skeletal_tracks,
            summary.recognised_skeletal_tracks,
            summary.unresolved_skeletal_tracks,
            summary.distinct_unresolved_targets,
            summary.ambiguous_targets
        );
    }
    format!(
        "complete binding \u{00B7} {} of {} recognised skeletal track(s) resolved",
        summary.resolved_skeletal_tracks, summary.recognised_skeletal_tracks
    )
}

/// Everything a playback session owns that does not need a window.
pub struct PlaybackCore {
    skeleton: Option<Arc<Skeleton>>,
    target_name: String,
    clip: Option<PendingClip>,
    session: Option<AnimationSession>,
    sample: Option<SampleInfo>,
    error: Option<String>,
    counters: PanelCounters,
}

impl PlaybackCore {
    pub fn new() -> Self {
        Self {
            skeleton: None,
            target_name: String::new(),
            clip: None,
            session: None,
            sample: None,
            error: None,
            counters: PanelCounters::default(),
        }
    }

    /// Attaches one skeleton and rebuilds the session against it.
    ///
    /// The skeleton is the identity of the binding: a session built for one
    /// skeleton is never reused for another, because the bone indices a track
    /// resolved to belong to that skeleton.
    pub fn attach(&mut self, skeleton: Arc<Skeleton>, name: String) {
        self.skeleton = Some(skeleton);
        self.target_name = name;
        self.rebuild();
    }

    /// Detaches the target. The clip stays selected, so reattaching a target
    /// rebuilds the same clip against the new skeleton.
    pub fn detach(&mut self) {
        self.skeleton = None;
        self.target_name.clear();
        self.session = None;
        self.sample = None;
        self.error = None;
    }

    #[cfg(test)]
    pub fn skeleton(&self) -> Option<&Arc<Skeleton>> {
        self.skeleton.as_ref()
    }

    pub fn clip(&self) -> Option<&PendingClip> {
        self.clip.as_ref()
    }

    #[cfg(test)]
    pub fn source(&self) -> Option<&Arc<SourceAnimation>> {
        self.clip.as_ref().map(|clip| &clip.source)
    }

    pub fn session(&self) -> Option<&AnimationSession> {
        self.session.as_ref()
    }

    pub fn sample(&self) -> Option<&SampleInfo> {
        self.sample.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn counters(&self) -> PanelCounters {
        self.counters
    }

    pub fn has_clip(&self) -> bool {
        self.clip.is_some()
    }

    /// Selects a clip slice. The playhead resets to the clip start.
    pub fn set_clip(
        &mut self,
        source: Arc<SourceAnimation>,
        slice: ClipSlice,
        label: String,
    ) -> Result<(), String> {
        self.clip = Some(PendingClip {
            source,
            slice,
            label,
        });
        self.rebuild();
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// Removes the animation and its session.
    pub fn clear_clip(&mut self) {
        self.clip = None;
        self.session = None;
        self.sample = None;
        self.error = None;
    }

    /// Builds the session for the selected clip and the attached skeleton.
    fn rebuild(&mut self) {
        self.session = None;
        self.sample = None;
        self.error = None;
        let (Some(clip), Some(skeleton)) = (&self.clip, &self.skeleton) else {
            return;
        };
        match AnimationSession::new(clip.source.clone(), clip.slice, skeleton.clone()) {
            Ok(session) => {
                self.session = Some(session);
                self.counters.session_builds = self.counters.session_builds.saturating_add(1);
            }
            Err(err) => self.error = Some(format!("this binding cannot be sampled: {err}")),
        }
    }

    /// Samples the current playhead and builds the frame the pose produces.
    ///
    /// A failure leaves a reason in [`Self::error`] and stops the clock, so a
    /// broken session cannot keep asking for frames.
    pub fn resample(&mut self) -> Result<Arc<PoseFrame>, String> {
        let (Some(session), Some(skeleton)) = (&self.session, &self.skeleton) else {
            return Err("no session".to_string());
        };
        self.counters.sample_requests = self.counters.sample_requests.saturating_add(1);
        let sample = match session.sample() {
            Ok(sample) => sample,
            Err(err) => return Err(self.fail(format!("sampling failed: {err}"))),
        };
        let frame =
            match PoseFrame::from_pose(skeleton, &sample.pose, self.counters.sample_requests) {
                Ok(frame) => frame,
                Err(err) => {
                    return Err(self.fail(format!("the sampled pose cannot be built: {err}")));
                }
            };
        let binding = session.binding();
        let applied = (0..session.source().tracks.len())
            .map(|index| {
                binding
                    .bones
                    .get(index)
                    .copied()
                    .flatten()
                    .and_then(|bone| sample.pose.delta(bone))
            })
            .collect();
        self.sample = Some(SampleInfo {
            clip_time: sample.clip_time,
            source_time: sample.source_time,
            source_sample: sample.source_sample,
            driven_bones: sample.affected_bones.len(),
            unresolved_targets: sample.unresolved_targets.len(),
            unsupported_channels: sample.unsupported_channels.len(),
            interpolated: session.rule() == SampleRule::Smooth,
            rule: session.rule(),
            applied,
        });
        self.error = None;
        Ok(Arc::new(frame))
    }

    /// Records a fatal sampling error and stops the clock.
    fn fail(&mut self, message: String) -> String {
        if let Some(session) = &mut self.session {
            session.stop();
        }
        self.error = Some(message.clone());
        message
    }

    /// Moves the playhead to `clip_time`.
    pub fn seek(&mut self, now: f64, clip_time: f32) {
        if let Some(session) = &mut self.session {
            session.seek(now, clip_time);
        }
    }

    /// Advances the clock. Returns whether the position moved.
    pub fn advance(&mut self, now: f64) -> bool {
        self.session
            .as_mut()
            .is_some_and(|session| session.advance(now))
    }

    pub fn play(&mut self, now: f64) {
        if let Some(session) = &mut self.session {
            session.play(now);
        }
    }

    pub fn pause(&mut self, now: f64) {
        if let Some(session) = &mut self.session {
            session.pause(now);
        }
    }

    pub fn stop(&mut self) {
        if let Some(session) = &mut self.session {
            session.stop();
        }
    }

    pub fn set_speed(&mut self, now: f64, speed: f32) {
        if let Some(session) = &mut self.session {
            session.set_speed(now, speed);
        }
    }

    pub fn set_looping(&mut self, looping: bool) {
        if let Some(session) = &mut self.session {
            session.set_looping(looping);
        }
    }

    pub fn set_rule(&mut self, rule: SampleRule) {
        if let Some(session) = &mut self.session {
            session.set_rule(rule);
        }
    }

    /// Steps one stored sample. Returns whether the step produced a sample.
    pub fn step(&mut self, now: f64, direction: i32) -> bool {
        let Some(session) = &mut self.session else {
            return false;
        };
        match session.step_sample(now, direction) {
            Ok(_) => true,
            Err(err) => {
                self.error = Some(format!("sampling failed: {err}"));
                false
            }
        }
    }

    pub fn is_playing(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.state().is_playing())
    }
}

impl Default for PlaybackCore {
    fn default() -> Self {
        Self::new()
    }
}

pub struct PlaybackPanel {
    core: PlaybackCore,
    viewport: Option<Entity<Viewport>>,
    /// Where the timeline bar was painted, in window coordinates.
    timeline_bounds: Option<Bounds<Pixels>>,
    scrubbing: bool,
    resume_after_scrub: bool,
    started: Instant,
    /// A clock a test sets explicitly, so no assertion waits on real time.
    manual_now: Option<f64>,
    last_sample_at: Option<Instant>,
}

impl PlaybackPanel {
    pub fn new() -> Self {
        Self {
            core: PlaybackCore::new(),
            viewport: None,
            timeline_bounds: None,
            scrubbing: false,
            resume_after_scrub: false,
            started: Instant::now(),
            manual_now: None,
            last_sample_at: None,
        }
    }

    /// Attaches the viewport and skeleton the poses are applied to.
    ///
    /// A clip selected before the target existed is rebuilt here, so selecting a
    /// clip first and attaching a target second behaves like the other order.
    pub fn attach(
        &mut self,
        viewport: Entity<Viewport>,
        skeleton: Arc<Skeleton>,
        name: String,
        cx: &mut Context<Self>,
    ) {
        self.viewport = Some(viewport);
        self.core.attach(skeleton, name);
        self.apply_sample(cx);
        cx.notify();
    }

    /// Detaches the target and restores the authored skeleton.
    pub fn detach(&mut self, cx: &mut Context<Self>) {
        if let Some(viewport) = self.viewport.take() {
            viewport.update(cx, |viewport, cx| viewport.set_animation_frame(None, cx));
        }
        self.core.detach();
        cx.notify();
    }

    /// Selects a clip slice. The playhead resets to the clip start and the first
    /// pose is displayed immediately.
    pub fn set_clip(
        &mut self,
        source: Arc<SourceAnimation>,
        slice: ClipSlice,
        label: String,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let outcome = self.core.set_clip(source, slice, label);
        self.apply_sample(cx);
        outcome
    }

    /// Removes the animation and restores authored rendering.
    pub fn clear_clip(&mut self, cx: &mut Context<Self>) {
        self.core.clear_clip();
        if let Some(viewport) = &self.viewport {
            viewport.update(cx, |viewport, cx| viewport.set_animation_frame(None, cx));
        }
        cx.notify();
    }

    pub fn has_clip(&self) -> bool {
        self.core.has_clip()
    }

    pub fn session(&self) -> Option<&AnimationSession> {
        self.core.session()
    }

    pub fn sample(&self) -> Option<&SampleInfo> {
        self.core.sample()
    }

    pub fn source(&self) -> Option<&Arc<SourceAnimation>> {
        self.core.clip().map(|clip| &clip.source)
    }

    pub fn error(&self) -> Option<&str> {
        self.core.error()
    }

    #[cfg(test)]
    pub fn counters(&self) -> PanelCounters {
        self.core.counters()
    }

    pub fn is_playing(&self) -> bool {
        self.core.is_playing()
    }

    fn now(&self) -> f64 {
        self.manual_now
            .unwrap_or_else(|| self.started.elapsed().as_secs_f64())
    }

    /// Samples the current playhead and sends the pose to the viewport.
    fn apply_sample(&mut self, cx: &mut Context<Self>) {
        let Ok(frame) = self.core.resample() else {
            self.scrubbing = false;
            self.resume_after_scrub = false;
            cx.notify();
            return;
        };
        let Some(viewport) = &self.viewport else {
            return;
        };
        let viewport = viewport.clone();
        viewport.update(cx, |viewport, cx| {
            viewport.set_animation_frame(Some(frame), cx)
        });
        self.core.counters.uploads = self.core.counters.uploads.saturating_add(1);
    }

    fn seek(&mut self, clip_time: f32, cx: &mut Context<Self>) {
        let now = self.now();
        self.core.seek(now, clip_time);
        self.apply_sample(cx);
        cx.notify();
    }

    fn seek_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let Some(session) = self.core.session() else {
            return;
        };
        let duration = session.duration();
        if duration <= 0.0 {
            return;
        }
        self.seek(fraction.clamp(0.0, 1.0) * duration, cx);
    }

    fn fraction_at(&self, position: Point<Pixels>) -> Option<f32> {
        let bounds = self.timeline_bounds?;
        let width = f32::from(bounds.size.width);
        if width <= 0.0 {
            return None;
        }
        Some(((f32::from(position.x) - f32::from(bounds.left())) / width).clamp(0.0, 1.0))
    }

    /// Ends a scrub, resuming playback when the drag began during playback.
    pub fn finish_scrub(&mut self, cx: &mut Context<Self>) {
        if !self.scrubbing {
            return;
        }
        self.scrubbing = false;
        if self.resume_after_scrub {
            self.resume_after_scrub = false;
            let now = self.now();
            self.core.play(now);
            cx.notify();
        }
    }

    /// Advances the clock and samples at most once per render.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.now();
        if !self.core.is_playing() {
            return;
        }
        self.core.advance(now);
        let due = self
            .last_sample_at
            .is_none_or(|last| last.elapsed() >= MIN_SAMPLE_INTERVAL);
        if due {
            self.last_sample_at = Some(Instant::now());
            self.apply_sample(cx);
        }
        // The next visual frame comes from the window's animation frame, which
        // the platform paces. Sampling and uploading are throttled above.
        self.core.counters.frame_requests = self.core.counters.frame_requests.saturating_add(1);
        window.request_animation_frame();
    }
}

impl Default for PlaybackPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for PlaybackPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tick(window, cx);
        let panel = cx.entity();
        let (state, position, duration, speed, looping, rule, has_session) =
            match (&self.core.session, &self.core.clip) {
                (Some(session), _) => (
                    session.state().name(),
                    session.position(),
                    session.duration(),
                    session.speed(),
                    session.looping(),
                    session.rule(),
                    true,
                ),
                (None, clip) => (
                    "ready",
                    0.0,
                    clip.as_ref().map_or(0.0, |clip| clip.slice.duration()),
                    1.0,
                    false,
                    SampleRule::Stored,
                    false,
                ),
            };
        let playing = matches!(&self.core.session, Some(session) if session.state().is_playing());
        let scrub_fraction = if duration > 0.0 {
            (position / duration).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let sample_ticks: Vec<f32> = match &self.core.session {
            Some(session) if duration > 0.0 => {
                let range = session.sample_range();
                let count = *range.end() - *range.start() + 1;
                if (2..=120).contains(&count) {
                    range
                        .map(|index| (session.clip_time_of(index) / duration).clamp(0.0, 1.0))
                        .collect()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        };

        let transport = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                ui::small_button("anim-play", if playing { "Pause" } else { "Play" })
                    .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(has_session, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let now = this.now();
                            if this.core.is_playing() {
                                this.core.pause(now);
                            } else {
                                this.core.play(now);
                            }
                            cx.notify();
                        }))
                    }),
            )
            .child(
                ui::small_button("anim-stop", "Stop")
                    .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(has_session, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            this.core.stop();
                            this.apply_sample(cx);
                            cx.notify();
                        }))
                    }),
            )
            .child(
                ui::small_button("anim-start", "\u{23EE}")
                    .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(has_session, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let start = this
                                .core
                                .session()
                                .map(|session| session.sample_endpoints().0)
                                .unwrap_or(0.0);
                            this.seek(start, cx);
                        }))
                    }),
            )
            .child(
                ui::small_button("anim-prev", "\u{25C0}")
                    .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(has_session, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let now = this.now();
                            this.core.step(now, -1);
                            this.apply_sample(cx);
                            cx.notify();
                        }))
                    }),
            )
            .child(
                ui::small_button("anim-next", "\u{25B6}")
                    .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(has_session, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let now = this.now();
                            this.core.step(now, 1);
                            this.apply_sample(cx);
                            cx.notify();
                        }))
                    }),
            )
            .child(
                ui::small_button("anim-end", "\u{23ED}")
                    .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(has_session, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let end = this
                                .core
                                .session()
                                .map(|session| session.sample_endpoints().1)
                                .unwrap_or(0.0);
                            this.seek(end, cx);
                        }))
                    }),
            )
            .child(
                ui::small_button("anim-loop", "Loop")
                    .when(looping, |el| {
                        el.bg(rgb(theme::SELECTION))
                            .border_color(rgb(theme::SELECTION_BORDER))
                    })
                    .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(has_session, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let looping =
                                !this.core.session().is_some_and(|session| session.looping());
                            this.core.set_looping(looping);
                            cx.notify();
                        }))
                    }),
            );

        let mut speeds = div().flex().items_center().gap_1().child(
            div()
                .w(px(52.))
                .flex_none()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Speed"),
        );
        for value in SPEEDS {
            speeds = speeds.child(
                ui::small_button(
                    ("anim-speed", (value * 100.0) as usize),
                    format!("{value}x"),
                )
                .when((speed - value).abs() < 1e-4, |el| {
                    el.bg(rgb(theme::SELECTION))
                        .border_color(rgb(theme::SELECTION_BORDER))
                })
                .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                .when(has_session, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        let now = this.now();
                        this.core.set_speed(now, value);
                        cx.notify();
                    }))
                }),
            );
        }

        let mut rules = div().flex().items_center().gap_1().child(
            div()
                .w(px(52.))
                .flex_none()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Sample"),
        );
        for (value, label, id) in [
            (SampleRule::Stored, "Stored", "anim-rule-stored"),
            (SampleRule::Smooth, "Smooth", "anim-rule-smooth"),
        ] {
            rules = rules.child(
                ui::small_button(id, label)
                    .when(rule == value, |el| {
                        el.bg(rgb(theme::SELECTION))
                            .border_color(rgb(theme::SELECTION_BORDER))
                    })
                    .when(!has_session, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                    .when(has_session, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.core.set_rule(value);
                            this.apply_sample(cx);
                            cx.notify();
                        }))
                    }),
            );
        }

        let status = match (&self.core.sample, &self.core.session) {
            (Some(sample), Some(session)) => format!(
                "{:.3} / {:.3} s  \u{00B7}  source {:.3} s  \u{00B7}  sample {}  \u{00B7}  {}  \u{00B7}  {}  \u{00B7}  {:.2}x",
                sample.clip_time,
                duration,
                sample.source_time,
                sample.source_sample,
                state,
                if sample.interpolated {
                    "smooth"
                } else {
                    "stored"
                },
                session.speed(),
            ),
            _ => match &self.core.clip {
                Some(clip) => format!(
                    "{:.3} s of clip time  \u{00B7}  {}  \u{00B7}  attach a target to sample",
                    clip.slice.duration(),
                    clip.label
                ),
                None => "No clip selected.".to_string(),
            },
        };

        let bar_color = rgb(theme::SURFACE);
        let progress_color = rgb(theme::ACCENT);
        let tick_color = rgb(theme::BORDER);
        let playhead_color = rgb(theme::TEXT);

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
                    .child(if self.core.target_name.is_empty() {
                        "PLAYBACK".to_string()
                    } else {
                        format!("PLAYBACK \u{00B7} {}", self.core.target_name)
                    }),
            )
            .child(transport)
            .child(speeds)
            .child(rules)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_DISABLED))
                    .child("Stored evaluates stored samples; Smooth interpolates with the crate's generic policy, which is not verified native playback."),
            )
            .child(
                div()
                    .id("anim-timeline")
                    .relative()
                    .h(px(22.))
                    .w_full()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            let Some(fraction) = this.fraction_at(event.position) else {
                                return;
                            };
                            // Dragging suspends playback and resumes it on
                            // release only when it was playing before.
                            this.resume_after_scrub = this.is_playing();
                            if this.resume_after_scrub {
                                let now = this.now();
                                this.core.pause(now);
                            }                            this.scrubbing = true;
                            this.seek_fraction(fraction, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if !this.scrubbing {
                            return;
                        }
                        if let Some(fraction) = this.fraction_at(event.position) {
                            this.seek_fraction(fraction, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.finish_scrub(cx)),
                    )
                    .child(
                        canvas(
                            {
                                let panel = panel.clone();
                                move |bounds, _, cx| {
                                    // The bar's window bounds are what maps a
                                    // pointer position onto clip time.
                                    panel.update(cx, |panel, _| {
                                        panel.timeline_bounds = Some(bounds);
                                    });
                                }
                            },
                            move |bounds, _, window, _| {
                                let track = Bounds::new(
                                    Point {
                                        x: bounds.left(),
                                        y: bounds.top() + px(8.),
                                    },
                                    size(bounds.size.width, px(6.)),
                                );
                                window.paint_quad(fill(track, bar_color));
                                for tick in &sample_ticks {
                                    let x = track.left() + track.size.width * *tick;
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            Point {
                                                x,
                                                y: track.top(),
                                            },
                                            size(px(1.), px(6.)),
                                        ),
                                        tick_color,
                                    ));
                                }
                                window.paint_quad(fill(
                                    Bounds::new(
                                        track.origin,
                                        size(track.size.width * scrub_fraction, track.size.height),
                                    ),
                                    progress_color,
                                ));
                                let head = track.left() + track.size.width * scrub_fraction;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        Point {
                                            x: head - px(1.),
                                            y: bounds.top() + px(2.),
                                        },
                                        size(px(2.), px(18.)),
                                    ),
                                    playhead_color,
                                ));
                                // A release outside the bar still ends the scrub.
                                let panel = panel.clone();
                                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                                    if phase == DispatchPhase::Bubble {
                                        panel.update(cx, |panel, cx| panel.finish_scrub(cx));
                                    }
                                });
                            },
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(status),
            )
            .child({
                // The work this panel did. A paused panel leaves these numbers
                // where they are, which is the idle claim in one line.
                let counters = self.core.counters();
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_DISABLED))
                    .child(format!(
                        "work: {} session build(s) \u{00B7} {} sample(s) \u{00B7} {} upload(s) \u{00B7} {} frame request(s)",
                        counters.session_builds,
                        counters.sample_requests,
                        counters.uploads,
                        counters.frame_requests
                    ))
            });
        if let Some(error) = self.error() {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::ERROR))
                    .child(error.to_string()),
            );
        }
        section
    }
}

#[cfg(test)]
mod tests;
