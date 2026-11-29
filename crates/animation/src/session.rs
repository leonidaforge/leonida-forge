//! One animation session: a decoded source, one clip slice, one skeleton and
//! one playhead.
//!
//! The session is UI-independent. Both the Animation Viewer and the Model
//! Viewer's animation workflow drive this type, so the two windows share one
//! clock, one binding and one sampling path rather than each implementing
//! playback.
//!
//! Ownership: the session holds the decoded source and the skeleton behind
//! `Arc`s and resolves the skeleton binding once, when it is created. Sampling
//! then runs through the crate's single sampler without rebuilding the binding
//! or re-reading the source. The borrowed [`Sampler`](crate::Sampler) remains
//! available for callers that hold the source themselves; both reach the same
//! implementation.

use std::ops::RangeInclusive;
use std::sync::Arc;

use lforge_scene::Skeleton;

use crate::playback::{PlaybackController, PlaybackState};
use crate::{
    Binding, ClipSlice, Sample, SampleError, SamplePolicy, SampleRule, SourceAnimation,
    TimeOutside, bind, sample_bound,
};

/// The binding diagnostics a viewer shows for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub total_tracks: usize,
    pub rotation_tracks: usize,
    pub translation_tracks: usize,
    pub unknown_channel_tracks: usize,
    /// Rotation and translation tracks, the only ones the sampler applies.
    pub recognised_skeletal_tracks: usize,
    pub resolved_skeletal_tracks: usize,
    pub unresolved_skeletal_tracks: usize,
    pub distinct_unresolved_targets: usize,
    pub ambiguous_targets: usize,
    pub duplicate_bindings: usize,
    pub unique_driven_bones: usize,
}

impl SessionSummary {
    /// Whether at least one recognised skeletal track resolved to a bone, so a
    /// pose can be shown at all.
    pub fn supported(&self) -> bool {
        self.resolved_skeletal_tracks > 0
    }

    /// Whether some recognised skeletal track did not resolve. Partial binding
    /// is an accepted state: the resolved tracks still play.
    pub fn partial(&self) -> bool {
        self.unresolved_skeletal_tracks > 0 || self.ambiguous_targets > 0
    }
}

/// A source slice bound to a skeleton, with a playhead.
#[derive(Debug, Clone)]
pub struct AnimationSession {
    source: Arc<SourceAnimation>,
    slice: ClipSlice,
    range: RangeInclusive<usize>,
    binding: Binding,
    skeleton: Arc<Skeleton>,
    controller: PlaybackController,
    rule: SampleRule,
}

impl AnimationSession {
    /// Binds `slice` of `source` to `skeleton`.
    ///
    /// The source identity stays with the caller: the session never looks an
    /// animation up by key, so two records that share a key and a name cannot
    /// be confused once they are here.
    pub fn new(
        source: Arc<SourceAnimation>,
        slice: ClipSlice,
        skeleton: Arc<Skeleton>,
    ) -> Result<Self, SampleError> {
        if source.sample_count() == 0 {
            return Err(SampleError::Empty);
        }
        let range = slice.sample_range(&source).map_err(SampleError::Slice)?;
        let binding = bind(&source, &skeleton);
        let mut controller = PlaybackController::new();
        controller.load(slice.duration());
        Ok(Self {
            source,
            slice,
            range,
            binding,
            skeleton,
            controller,
            rule: SampleRule::Stored,
        })
    }

    pub fn source(&self) -> &SourceAnimation {
        &self.source
    }

    pub fn source_arc(&self) -> Arc<SourceAnimation> {
        self.source.clone()
    }

    pub fn slice(&self) -> ClipSlice {
        self.slice
    }

    pub fn skeleton(&self) -> &Skeleton {
        &self.skeleton
    }

    pub fn skeleton_arc(&self) -> Arc<Skeleton> {
        self.skeleton.clone()
    }

    pub fn binding(&self) -> &Binding {
        &self.binding
    }

    /// The stored source sample indices this slice covers, inclusive.
    pub fn sample_range(&self) -> RangeInclusive<usize> {
        self.range.clone()
    }

    /// The clip-local duration, in seconds.
    pub fn duration(&self) -> f32 {
        self.slice.duration()
    }

    /// The clip-local time of one stored source sample.
    pub fn clip_time_of(&self, source_sample: usize) -> f32 {
        let time = source_sample as f32 * self.source.sample_interval;
        self.slice.clip_time(time)
    }

    pub fn controller(&self) -> &PlaybackController {
        &self.controller
    }

    pub fn state(&self) -> PlaybackState {
        self.controller.state()
    }

    pub fn position(&self) -> f32 {
        self.controller.position()
    }

    pub fn speed(&self) -> f32 {
        self.controller.speed()
    }

    pub fn looping(&self) -> bool {
        self.controller.looping()
    }

    pub fn rule(&self) -> SampleRule {
        self.rule
    }

    pub fn set_rule(&mut self, rule: SampleRule) {
        self.rule = rule;
    }

    pub fn set_looping(&mut self, looping: bool) {
        self.controller.set_looping(looping);
    }

    pub fn set_speed(&mut self, now: f64, speed: f32) {
        self.controller.set_speed(now, speed);
    }

    pub fn play(&mut self, now: f64) {
        self.controller.play(now);
    }

    pub fn pause(&mut self, now: f64) {
        self.controller.pause(now);
    }

    /// Stops playback and returns the playhead to the clip start. The pose at
    /// the new position still belongs to this clip.
    pub fn stop(&mut self) {
        self.controller.stop();
    }

    pub fn seek(&mut self, now: f64, clip_time: f32) {
        self.controller.seek(now, clip_time);
    }

    /// Re-evaluates the playhead for `now`. Returns whether the position moved.
    pub fn advance(&mut self, now: f64) -> bool {
        self.controller.advance(now)
    }

    /// Samples the pose at the current playhead.
    ///
    /// The controller keeps the playhead inside the clip, so the outside policy
    /// only absorbs float rounding at the exact endpoint; it never selects a
    /// source sample outside the slice.
    pub fn sample(&self) -> Result<Sample, SampleError> {
        self.sample_at(self.controller.position())
    }

    /// Samples the pose at one clip-local time.
    pub fn sample_at(&self, clip_time: f32) -> Result<Sample, SampleError> {
        sample_bound(
            &self.source,
            self.slice,
            &self.range,
            &self.binding,
            &self.skeleton,
            clip_time,
            SamplePolicy {
                rule: self.rule,
                outside: TimeOutside::Clamp,
            },
        )
    }

    /// Moves the playhead one stored source sample forward or backward.
    ///
    /// The step lands on the next stored sample inside the slice. A position
    /// between samples steps to the neighbouring stored sample, so stepping
    /// from an interpolated playhead still yields an exact stored sample. At
    /// either end the playhead stays on the last or first stored sample and the
    /// sample for that position is returned.
    pub fn step_sample(&mut self, now: f64, direction: i32) -> Result<Sample, SampleError> {
        let current = self.controller.position();
        let mut target: Option<f32> = None;
        for index in self.range.clone() {
            let time = self.clip_time_of(index);
            if direction >= 0 {
                if time > current + f32::EPSILON {
                    target = Some(time);
                    break;
                }
            } else if time < current - f32::EPSILON {
                target = Some(time);
            }
        }
        if let Some(time) = target {
            self.controller.seek(now, time);
        }
        self.sample()
    }

    /// The clip-local time of the first and last stored sample of the slice.
    pub fn sample_endpoints(&self) -> (f32, f32) {
        (
            self.clip_time_of(*self.range.start()),
            self.clip_time_of(*self.range.end()),
        )
    }

    /// The binding diagnostics of this session.
    pub fn summary(&self) -> SessionSummary {
        let mut rotation = 0usize;
        let mut translation = 0usize;
        let mut unknown = 0usize;
        for track in &self.source.tracks {
            match track.channel {
                crate::Channel::BoneRotation => rotation += 1,
                crate::Channel::BoneTranslation => translation += 1,
                crate::Channel::Other(_) => unknown += 1,
            }
        }
        let mut driven = std::collections::BTreeSet::new();
        for bone in self.binding.bones.iter().flatten() {
            driven.insert(*bone);
        }
        let mut resolved = 0usize;
        let mut unresolved = 0usize;
        let mut ambiguous = 0usize;
        for (index, track) in self.source.tracks.iter().enumerate() {
            let skeletal = matches!(
                track.channel,
                crate::Channel::BoneRotation | crate::Channel::BoneTranslation
            );
            if !skeletal {
                continue;
            }
            if self.binding.bones[index].is_some() {
                resolved += 1;
            } else if self.binding.unresolved.contains(&track.target) {
                unresolved += 1;
            } else {
                ambiguous += 1;
            }
        }
        let mut distinct_unresolved = self.binding.unresolved.clone();
        distinct_unresolved.sort_unstable();
        distinct_unresolved.dedup();
        let recognised = rotation + translation;
        SessionSummary {
            total_tracks: self.source.tracks.len(),
            rotation_tracks: rotation,
            translation_tracks: translation,
            unknown_channel_tracks: unknown,
            recognised_skeletal_tracks: recognised,
            resolved_skeletal_tracks: resolved,
            unresolved_skeletal_tracks: unresolved,
            distinct_unresolved_targets: distinct_unresolved.len(),
            ambiguous_targets: ambiguous,
            duplicate_bindings: self.binding.duplicate_bones.len(),
            unique_driven_bones: driven.len(),
        }
    }
}

#[cfg(test)]
mod tests;
