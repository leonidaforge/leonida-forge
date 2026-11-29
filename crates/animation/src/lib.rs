//! Reusable animation data, skeleton binding and time-dependent sampling.
//!
//! The crate holds no viewport, device or GPUI dependency. `lforge-rage9`
//! decodes a native resource into [`lforge_rage9::clip::Animation`] values;
//! [`SourceAnimation::from_native`] copies the decoded channels into a
//! representation that no longer references native bytes.
//!
//! Three things a caller can mean by "an animation" are kept apart:
//!
//! - A [`SourceAnimation`] is one decoded native animation record: a complete,
//!   shared timeline with its own duration and sample rate.
//! - A [`ClipSlice`] is the interval of that timeline one native clip binding
//!   selects, plus the rate that maps clip-local time onto it.
//! - A [`Sampler`] is a slice bound to a skeleton and evaluates clip-local
//!   time into a [`Pose`].
//!
//! What the sampled rows establish, and what this crate therefore implements:
//!
//! - A binding stores `start`, `end` and `rate`. Its clip duration is
//!   `(end - start) / rate`, and `source_time = start + clip_time * rate`. On
//!   every sampled binding both ends sit exactly on a source sample index, and
//!   one source animation is shared by many clips that select different
//!   intervals from it.
//! - A bone rotation channel stores the bone's absolute local rotation. At the
//!   first sample of a track the value equals the skeleton's stored local
//!   rotation on most bones; the tracks that differ are posed bones of the
//!   clip, so the reading is not "every clip starts in the bind pose".
//! - A bone translation channel stores the absolute local translation in the
//!   parent's space.
//! - A bone without a track keeps its stored local transform. No default table
//!   was found in the animation record, so the reference pose is the only
//!   behaviour the data supports.
//! - Samples are uniform in time at `duration / (frame_count - 1)`.
//! - A target key equals the skeleton bone identifier, which equals
//!   [`lforge_rage9::rpf::names::joaat`] of the stored bone name.
//!
//! Interpolation between stored samples is not established. [`SampleRule`]
//! keeps exact stored sample evaluation as one choice and names the smoothing
//! rule separately, so no caller mistakes it for native playback.

#[cfg(test)]
mod tests;

mod playback;
mod session;

pub use playback::{MAX_SPEED, MIN_SPEED, PlaybackController, PlaybackState};
pub use session::{AnimationSession, SessionSummary};

use glam::{Quat, Vec3};

use lforge_rage9::clip::{self, Channel as NativeChannel, TrackValues, ValueType};
use lforge_scene::{Pose, PoseError, Skeleton};

/// The largest deviation from unit length a stored quaternion may carry before
/// it is treated as malformed rather than as rounding.
const QUATERNION_TOLERANCE: f32 = 0.05;
/// Frame-index slack when a slice boundary is matched to a stored sample. The
/// sampled bindings align exactly; the slack only absorbs the stored `f32`
/// division.
const SLICE_INDEX_TOLERANCE: f32 = 1e-3;
/// Time slack for the same comparison, in seconds.
const SLICE_TIME_TOLERANCE: f32 = 1e-4;

/// Why a decoded source animation or a slice of one is unusable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipError {
    /// The animation carries no usable duration or frame count.
    Timing { detail: String },
    /// A channel value was not finite.
    NonFinite { track: usize, sample: usize },
    /// A quaternion was too far from unit length to be a rotation.
    NotARotation {
        track: usize,
        sample: usize,
        length_bits: u32,
    },
    /// A binding does not describe a positive, finite clip interval.
    Slice { detail: String },
    /// A slice selects no stored sample of its source animation.
    EmptySlice { detail: String },
}

impl std::fmt::Display for ClipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClipError::Timing { detail } => write!(f, "the animation timing is unusable: {detail}"),
            ClipError::NonFinite { track, sample } => {
                write!(f, "track {track} sample {sample} is not finite")
            }
            ClipError::NotARotation {
                track,
                sample,
                length_bits,
            } => write!(
                f,
                "track {track} sample {sample} stores a quaternion of length {}",
                f32::from_bits(*length_bits)
            ),
            ClipError::Slice { detail } => write!(f, "the clip slice is unusable: {detail}"),
            ClipError::EmptySlice { detail } => {
                write!(f, "the clip slice selects no sample: {detail}")
            }
        }
    }
}

impl std::error::Error for ClipError {}

/// What a track animates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// A bone's absolute local rotation.
    BoneRotation,
    /// A bone's absolute local translation in the parent's space.
    BoneTranslation,
    /// A channel key whose meaning this crate does not establish.
    Other(u32),
}

impl Channel {
    /// A short name for a channel, for diagnostics and viewers.
    pub fn name(self) -> &'static str {
        match self {
            Channel::BoneRotation => "bone rotation",
            Channel::BoneTranslation => "bone translation",
            Channel::Other(_) => "other",
        }
    }
}

/// The samples of one track.
#[derive(Debug, Clone, PartialEq)]
pub enum Samples {
    /// Absolute local bone rotations, one per stored sample.
    Rotations(Vec<Quat>),
    /// Absolute local translations, one per stored sample.
    Translations(Vec<Vec3>),
    /// Scalar channels, kept as numbers without a bone meaning.
    Scalars(Vec<f32>),
    /// A value type this crate does not interpret.
    Undecoded { value_type: u32 },
}

impl Samples {
    pub fn len(&self) -> usize {
        match self {
            Samples::Rotations(values) => values.len(),
            Samples::Translations(values) => values.len(),
            Samples::Scalars(values) => values.len(),
            Samples::Undecoded { .. } => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One decoded channel of a source animation.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceTrack {
    /// The stored target key.
    pub target: u32,
    /// The stored channel key.
    pub channel_key: u32,
    pub channel: Channel,
    pub samples: Samples,
}

/// Where a source animation came from. Diagnostics only; sampling does not use
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Provenance {
    /// The animation key inside the dictionary that owns it. The key is not
    /// globally unique: several dictionaries can store different animations
    /// under one key and name.
    pub key: u32,
    /// The animation record offset in the owning resource.
    pub at: u32,
    /// The animation name, when the record carries one.
    pub name: Option<String>,
    /// The block encodings the animation used.
    pub encodings: Vec<u8>,
}

/// One complete decoded source animation, independent of native bytes.
///
/// This is the whole shared timeline, not one clip's interval in it. Use
/// [`ClipSlice`] and [`Sampler`] to evaluate a clip.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceAnimation {
    pub provenance: Provenance,
    /// Duration of the whole source timeline in seconds.
    pub duration: f32,
    /// The stored sample count.
    pub frame_count: u32,
    /// Seconds between two stored samples.
    pub sample_interval: f32,
    pub tracks: Vec<SourceTrack>,
    /// Tracks whose value type was not interpreted.
    pub undecoded_tracks: usize,
    /// Whether the native blocks stitched to the declared sample count.
    pub timing_consistent: bool,
    /// Issues the native decode recorded.
    pub issues: Vec<String>,
}

impl SourceAnimation {
    /// Copies a decoded native animation into the reusable representation.
    pub fn from_native(animation: &clip::Animation) -> Result<Self, ClipError> {
        let interval = animation
            .sample_interval()
            .ok_or_else(|| ClipError::Timing {
                detail: format!(
                    "{} frame(s) over {} s",
                    animation.frame_count, animation.duration
                ),
            })?;
        let mut tracks = Vec::with_capacity(animation.tracks.len());
        let mut undecoded_tracks = 0usize;
        for (index, track) in animation.tracks.iter().enumerate() {
            let channel = match track.channel {
                NativeChannel::BoneRotation => Channel::BoneRotation,
                NativeChannel::BoneTranslation => Channel::BoneTranslation,
                NativeChannel::Other(key) => Channel::Other(key),
            };
            let values = animation
                .samples
                .get(index)
                .cloned()
                .unwrap_or(TrackValues::Undecoded {
                    value_type: match track.value {
                        ValueType::Other(value) => value,
                        ValueType::Quaternion => 0,
                        ValueType::Vector3 => 2,
                        ValueType::Float => 4,
                    },
                });
            let samples = match values {
                TrackValues::Quaternion(values) => {
                    let mut quaternions = Vec::with_capacity(values.len());
                    for (sample, value) in values.iter().enumerate() {
                        if !value.iter().all(|component| component.is_finite()) {
                            return Err(ClipError::NonFinite {
                                track: index,
                                sample,
                            });
                        }
                        let quaternion = Quat::from_xyzw(value[0], value[1], value[2], value[3]);
                        let length = quaternion.length();
                        if !length.is_finite() || (length - 1.0).abs() > QUATERNION_TOLERANCE {
                            return Err(ClipError::NotARotation {
                                track: index,
                                sample,
                                length_bits: length.to_bits(),
                            });
                        }
                        quaternions.push(quaternion.normalize());
                    }
                    Samples::Rotations(quaternions)
                }
                TrackValues::Vector3(values) => {
                    let mut translations = Vec::with_capacity(values.len());
                    for (sample, value) in values.iter().enumerate() {
                        if !value.iter().all(|component| component.is_finite()) {
                            return Err(ClipError::NonFinite {
                                track: index,
                                sample,
                            });
                        }
                        translations.push(Vec3::from_array(*value));
                    }
                    Samples::Translations(translations)
                }
                TrackValues::Float(values) => {
                    for (sample, value) in values.iter().enumerate() {
                        if !value.is_finite() {
                            return Err(ClipError::NonFinite {
                                track: index,
                                sample,
                            });
                        }
                    }
                    Samples::Scalars(values)
                }
                TrackValues::Undecoded { value_type } => {
                    undecoded_tracks += 1;
                    Samples::Undecoded { value_type }
                }
            };
            tracks.push(SourceTrack {
                target: track.target,
                channel_key: track.channel_key,
                channel,
                samples,
            });
        }
        let encodings = animation
            .blocks
            .iter()
            .flat_map(|block| block.encodings.iter().copied())
            .collect::<std::collections::BTreeSet<u8>>()
            .into_iter()
            .collect();
        Ok(Self {
            provenance: Provenance {
                key: animation.key,
                at: animation.at,
                name: animation.name.clone(),
                encodings,
            },
            duration: animation.duration,
            frame_count: u32::from(animation.frame_count),
            sample_interval: interval,
            tracks,
            undecoded_tracks,
            timing_consistent: animation.timing_consistent,
            issues: animation.issues.iter().map(ToString::to_string).collect(),
        })
    }

    /// The samples every track holds, which is the stitched frame count.
    pub fn sample_count(&self) -> usize {
        self.tracks.first().map_or(0, |track| track.samples.len())
    }

    /// Seconds between two stored samples, as a positive value.
    pub fn interval(&self) -> Option<f32> {
        (self.sample_interval.is_finite() && self.sample_interval > 0.0)
            .then_some(self.sample_interval)
    }
}

/// The interval of one source animation a native clip binding selects.
///
/// The sampled bindings store an interval whose ends sit exactly on source
/// sample indices, and `rate` is the source seconds per clip second:
///
/// ```text
/// source_time = source_start + clip_time * rate
/// clip_duration = (source_end - source_start) / rate
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipSlice {
    /// Source-local time the clip starts at, seconds.
    pub source_start: f32,
    /// Source-local time the clip ends at, seconds.
    pub source_end: f32,
    /// Source seconds per clip second.
    pub rate: f32,
}

impl ClipSlice {
    /// Reads a native binding's interval.
    pub fn from_binding(binding: &clip::Binding) -> Result<Self, ClipError> {
        Self::new(binding.start_time, binding.end_time, binding.rate)
    }

    pub fn new(source_start: f32, source_end: f32, rate: f32) -> Result<Self, ClipError> {
        if !source_start.is_finite() || !source_end.is_finite() || !rate.is_finite() {
            return Err(ClipError::Slice {
                detail: format!("start {source_start}, end {source_end}, rate {rate}"),
            });
        }
        if rate <= 0.0 {
            return Err(ClipError::Slice {
                detail: format!("rate {rate} is not positive"),
            });
        }
        if source_end <= source_start {
            return Err(ClipError::Slice {
                detail: format!("start {source_start} is not before end {source_end}"),
            });
        }
        Ok(Self {
            source_start,
            source_end,
            rate,
        })
    }

    /// The clip-local duration in seconds.
    pub fn duration(&self) -> f32 {
        (self.source_end - self.source_start) / self.rate
    }

    /// Source time for a clip-local time.
    pub fn source_time(&self, clip_time: f32) -> f32 {
        self.source_start + clip_time * self.rate
    }

    /// Clip-local time for a source time.
    pub fn clip_time(&self, source_time: f32) -> f32 {
        (source_time - self.source_start) / self.rate
    }

    /// Seconds between two stored samples measured in clip-local time.
    pub fn clip_sample_interval(&self, source: &SourceAnimation) -> Option<f32> {
        source.interval().map(|interval| interval / self.rate)
    }

    /// The stored sample indices this slice covers, inclusive.
    ///
    /// An interval that reaches outside the source animation is rejected rather
    /// than clamped: clamping would report a sample the binding never named.
    pub fn sample_range(
        &self,
        source: &SourceAnimation,
    ) -> Result<std::ops::RangeInclusive<usize>, ClipError> {
        let interval = source.interval().ok_or_else(|| ClipError::EmptySlice {
            detail: "the source animation has no usable sample interval".to_string(),
        })?;
        let count = source.sample_count();
        if count == 0 || source.duration <= 0.0 {
            return Err(ClipError::EmptySlice {
                detail: "the source animation holds no sample".to_string(),
            });
        }
        let duration = source.duration;
        if self.source_start < -SLICE_TIME_TOLERANCE
            || self.source_end > duration + SLICE_TIME_TOLERANCE
        {
            return Err(ClipError::Slice {
                detail: format!(
                    "interval {:.6}..{:.6} s is outside the source's 0..{duration:.6} s",
                    self.source_start, self.source_end
                ),
            });
        }
        let last_sample = (count - 1) as f32;
        let first = (self.source_start / interval - SLICE_INDEX_TOLERANCE)
            .ceil()
            .max(0.0);
        let last = (self.source_end / interval + SLICE_INDEX_TOLERANCE).floor();
        if !first.is_finite() || !last.is_finite() {
            return Err(ClipError::Slice {
                detail: format!("indices {first}..{last}"),
            });
        }
        let first = first as usize;
        let last = last as usize;
        if last > last_sample as usize {
            return Err(ClipError::Slice {
                detail: format!(
                    "the interval ends after the last stored sample {}",
                    last_sample
                ),
            });
        }
        if first > last {
            return Err(ClipError::EmptySlice {
                detail: format!("the slice covers no sample of {last_sample}"),
            });
        }
        Ok(first..=last)
    }
}

/// The namespace a track target is resolved in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetNamespace {
    /// The target is a skeleton bone identifier, which the sampled skeletons
    /// store as the JOAAT of the bone name.
    SkeletonIdentifier,
}

/// How a binding was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BindingProvenance {
    /// Bones whose stored identifier equals the JOAAT of their stored name.
    pub name_hash_matches: usize,
    /// Bones whose stored identifier disagrees with the JOAAT of their name.
    pub name_hash_mismatches: usize,
    /// Bones that carry no identifier.
    pub missing_identifiers: usize,
}

/// The resolved mapping from clip tracks to skeleton bones.
#[derive(Debug, Clone, PartialEq)]
pub struct Binding {
    /// The namespace the targets were read in.
    pub namespace: TargetNamespace,
    /// One entry per clip track: the skeleton bone it drives.
    pub bones: Vec<Option<usize>>,
    /// Targets more than one skeleton bone carries.
    pub ambiguous: Vec<u32>,
    /// Targets no skeleton bone carries.
    pub unresolved: Vec<u32>,
    /// Tracks whose target resolved to a bone another track already drives.
    pub duplicate_bones: Vec<u32>,
    pub provenance: BindingProvenance,
}

impl Binding {
    /// Whether every track with a skeletal channel resolved to one bone.
    pub fn complete(&self) -> bool {
        self.ambiguous.is_empty() && self.unresolved.is_empty()
    }

    /// The number of tracks that drive a bone.
    pub fn resolved(&self) -> usize {
        self.bones.iter().filter(|bone| bone.is_some()).count()
    }
}

/// Binds a clip's rotation and translation tracks to the skeleton bones whose
/// identifiers they name.
///
/// A target is never matched by name similarity: the stored identifier either
/// equals a bone identifier or the track stays unresolved. A target two bones
/// carry stays unresolved and is reported as ambiguous.
pub fn bind(source: &SourceAnimation, skeleton: &Skeleton) -> Binding {
    let mut targets: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    let mut provenance = BindingProvenance {
        name_hash_matches: 0,
        name_hash_mismatches: 0,
        missing_identifiers: 0,
    };
    for (index, bone) in skeleton.bones.iter().enumerate() {
        match bone.identifier {
            Some(identifier) => {
                targets.entry(identifier).or_default().push(index);
                match bone.name.as_deref() {
                    Some(name)
                        if lforge_rage9::rpf::names::joaat(name.as_bytes()) == identifier =>
                    {
                        provenance.name_hash_matches += 1;
                    }
                    Some(_) => provenance.name_hash_mismatches += 1,
                    None => {}
                }
            }
            None => provenance.missing_identifiers += 1,
        }
    }
    let mut bones = Vec::with_capacity(source.tracks.len());
    let mut ambiguous = Vec::new();
    let mut unresolved = Vec::new();
    let mut duplicate_bones = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for track in &source.tracks {
        let skeletal = matches!(
            track.channel,
            Channel::BoneRotation | Channel::BoneTranslation
        );
        let resolved = if skeletal {
            match targets.get(&track.target) {
                Some(hits) if hits.len() == 1 => Some(hits[0]),
                Some(_) => {
                    ambiguous.push(track.target);
                    None
                }
                None => {
                    unresolved.push(track.target);
                    None
                }
            }
        } else {
            None
        };
        if let Some(bone) = resolved
            && !seen.insert((bone, track.channel_key))
        {
            duplicate_bones.push(track.target);
        }
        bones.push(resolved);
    }
    Binding {
        namespace: TargetNamespace::SkeletonIdentifier,
        bones,
        ambiguous,
        unresolved,
        duplicate_bones,
        provenance,
    }
}

/// How a sample time that falls between stored samples is evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SampleRule {
    /// The nearest stored sample. This is the default because interpolation
    /// between samples is not established by the data.
    #[default]
    Stored,
    /// Normalised linear interpolation for translations and shortest-path
    /// spherical interpolation for rotations. A viewer choice, not a claim
    /// about the engine.
    Smooth,
}

/// How a requested time outside the clip is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeOutside {
    /// Reject the request.
    #[default]
    Reject,
    /// Clamp to the first or last stored time.
    Clamp,
    /// Wrap the time into the clip, which a caller asks for explicitly. The
    /// native format does not state looping behaviour.
    Loop,
}

/// A caller's sampling choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SamplePolicy {
    pub rule: SampleRule,
    pub outside: TimeOutside,
}

/// Why a sample could not be produced.
#[derive(Debug, Clone, PartialEq)]
pub enum SampleError {
    /// The time is not finite.
    NonFiniteTime,
    /// The time is before the first sample and the policy rejects it.
    BeforeStart { time: f32 },
    /// The time is past the last sample and the policy rejects it.
    PastEnd { time: f32, duration: f32 },
    /// The source animation holds no sample.
    Empty,
    /// The slice is unusable for this source animation.
    Slice(ClipError),
    /// A stored sample is missing for a bound track.
    MissingSample { track: usize },
    /// The pose rejected a value.
    Pose(PoseError),
}

impl std::fmt::Display for SampleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SampleError::NonFiniteTime => f.write_str("the sample time is not finite"),
            SampleError::BeforeStart { time } => {
                write!(f, "time {time} is before the clip start")
            }
            SampleError::PastEnd { time, duration } => {
                write!(f, "time {time} is past the clip duration {duration}")
            }
            SampleError::Empty => f.write_str("the source animation holds no sample"),
            SampleError::Slice(error) => write!(f, "{error}"),
            SampleError::MissingSample { track } => {
                write!(f, "track {track} holds no sample at this time")
            }
            SampleError::Pose(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SampleError {}

/// One evaluated pose and the times it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// The clip-local time that was evaluated, after the outside policy.
    pub clip_time: f32,
    /// The source-animation time the clip time maps to.
    pub source_time: f32,
    /// The stored source sample the evaluation starts from: the rounded sample
    /// under [`SampleRule::Stored`], the lower sample of the pair under
    /// [`SampleRule::Smooth`].
    pub source_sample: usize,
    /// The pose over the bound skeleton. Bones the clip does not drive keep
    /// their stored local transform.
    pub pose: Pose,
    /// Skeleton bones the clip drove.
    pub affected_bones: Vec<usize>,
    /// Targets that resolved to no bone and were not applied.
    pub unresolved_targets: Vec<u32>,
    /// Channel keys that were not interpreted and were not applied.
    pub unsupported_channels: Vec<u32>,
}

/// A source-animation slice bound to a skeleton, evaluating clip-local time.
#[derive(Debug, Clone)]
pub struct Sampler<'a> {
    source: &'a SourceAnimation,
    slice: ClipSlice,
    binding: Binding,
    range: std::ops::RangeInclusive<usize>,
}

impl<'a> Sampler<'a> {
    /// Binds `slice` of `source` to `skeleton`.
    ///
    /// A native clip with several bindings yields one sampler per binding.
    /// Selecting or blending between binding slices is not implemented.
    pub fn new(
        source: &'a SourceAnimation,
        slice: ClipSlice,
        skeleton: &Skeleton,
    ) -> Result<Self, SampleError> {
        if source.sample_count() == 0 {
            return Err(SampleError::Empty);
        }
        let range = slice.sample_range(source).map_err(SampleError::Slice)?;
        let binding = bind(source, skeleton);
        Ok(Self {
            source,
            slice,
            binding,
            range,
        })
    }

    pub fn source(&self) -> &'a SourceAnimation {
        self.source
    }

    pub fn slice(&self) -> ClipSlice {
        self.slice
    }

    /// The clip-local duration in seconds.
    pub fn duration(&self) -> f32 {
        self.slice.duration()
    }

    pub fn binding(&self) -> &Binding {
        &self.binding
    }

    /// The stored source sample indices this sampler may evaluate.
    pub fn sample_range(&self) -> std::ops::RangeInclusive<usize> {
        self.range.clone()
    }

    /// The clip-local time of a stored source sample.
    pub fn clip_time_of(&self, source_sample: usize) -> f32 {
        let time = source_sample as f32 * self.source.sample_interval;
        self.slice.clip_time(time)
    }

    /// Evaluates the clip at a clip-local time.
    ///
    /// Every call starts from the reference pose, so sampling at A, then B,
    /// then A again returns the same pose for each A. Nothing is accumulated.
    pub fn sample(
        &self,
        skeleton: &Skeleton,
        clip_time: f32,
        policy: SamplePolicy,
    ) -> Result<Sample, SampleError> {
        sample_bound(
            self.source,
            self.slice,
            &self.range,
            &self.binding,
            skeleton,
            clip_time,
            policy,
        )
    }
}

/// The one sampling implementation.
///
/// [`Sampler`] borrows its source animation, and [`crate::AnimationSession`]
/// owns one; both reach the same code here so the crate has exactly one
/// sampler rather than one per owner.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sample_bound(
    source: &SourceAnimation,
    slice: ClipSlice,
    range: &std::ops::RangeInclusive<usize>,
    binding: &Binding,
    skeleton: &Skeleton,
    clip_time: f32,
    policy: SamplePolicy,
) -> Result<Sample, SampleError> {
    if !clip_time.is_finite() {
        return Err(SampleError::NonFiniteTime);
    }
    let duration = slice.duration();
    if duration <= 0.0 {
        return Err(SampleError::Empty);
    }
    let clip_time = match policy.outside {
        TimeOutside::Reject => {
            if clip_time < 0.0 {
                return Err(SampleError::BeforeStart { time: clip_time });
            }
            if clip_time > duration {
                return Err(SampleError::PastEnd {
                    time: clip_time,
                    duration,
                });
            }
            clip_time
        }
        TimeOutside::Clamp => clip_time.clamp(0.0, duration),
        TimeOutside::Loop => clip_time.rem_euclid(duration),
    };
    let source_time = slice.source_time(clip_time);
    let interval = source.interval().ok_or_else(|| {
        SampleError::Slice(ClipError::EmptySlice {
            detail: "no sample interval".to_string(),
        })
    })?;
    let position = source_time / interval;
    let first_sample = *range.start();
    let last_sample = *range.end();
    let (first, second, blend, nearest) = match policy.rule {
        SampleRule::Stored => {
            let index = (position.round() as isize)
                .clamp(first_sample as isize, last_sample as isize)
                as usize;
            (index, index, 0.0, index)
        }
        SampleRule::Smooth => {
            let floor = (position.floor() as isize)
                .clamp(first_sample as isize, last_sample as isize)
                as usize;
            let blend = (position - floor as f32).clamp(0.0, 1.0);
            let next = (floor + 1).min(last_sample);
            (floor, next, blend, floor)
        }
    };

    let mut pose = Pose::reference(skeleton);
    let mut affected = Vec::new();
    let mut unsupported = Vec::new();
    for (index, track) in source.tracks.iter().enumerate() {
        let Some(bone) = binding.bones[index] else {
            if matches!(track.channel, Channel::Other(_)) {
                unsupported.push(track.channel_key);
            }
            continue;
        };
        let bone_ref = skeleton
            .bones
            .get(bone)
            .ok_or(SampleError::Pose(PoseError::InvalidBone(bone)))?;
        match (&track.channel, &track.samples) {
            (Channel::BoneRotation, Samples::Rotations(values)) => {
                let rotation = interpolate_rotation(values, first, second, blend)
                    .ok_or(SampleError::MissingSample { track: index })?;
                let bind = bone_ref.local_rotation.normalize();
                let delta = bind.inverse() * rotation;
                pose.set_rotation(bone, delta).map_err(SampleError::Pose)?;
                if !affected.contains(&bone) {
                    affected.push(bone);
                }
            }
            (Channel::BoneTranslation, Samples::Translations(values)) => {
                let translation = interpolate_translation(values, first, second, blend)
                    .ok_or(SampleError::MissingSample { track: index })?;
                let delta = translation - bone_ref.local_translation;
                pose.set_translation(bone, delta)
                    .map_err(SampleError::Pose)?;
                if !affected.contains(&bone) {
                    affected.push(bone);
                }
            }
            _ => unsupported.push(track.channel_key),
        }
    }
    affected.sort_unstable();
    Ok(Sample {
        clip_time,
        source_time,
        source_sample: nearest,
        pose,
        affected_bones: affected,
        unresolved_targets: binding.unresolved.clone(),
        unsupported_channels: unsupported,
    })
}

fn interpolate_rotation(values: &[Quat], first: usize, second: usize, blend: f32) -> Option<Quat> {
    let a = *values.get(first)?;
    let b = *values.get(second)?;
    if first == second || blend <= 0.0 {
        return Some(a);
    }
    // Shortest path: a stored sign may differ from its neighbour.
    let b = if a.dot(b) < 0.0 { -b } else { b };
    Some(a.slerp(b, blend))
}

fn interpolate_translation(
    values: &[Vec3],
    first: usize,
    second: usize,
    blend: f32,
) -> Option<Vec3> {
    let a = *values.get(first)?;
    let b = *values.get(second)?;
    if first == second || blend <= 0.0 {
        return Some(a);
    }
    Some(a.lerp(b, blend))
}
