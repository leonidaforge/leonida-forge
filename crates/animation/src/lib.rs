//! Reusable animation data, skeleton binding and time-dependent sampling.
//!
//! The crate holds no viewport, device or GPUI dependency. `lforge-rage9`
//! decodes a native resource into [`lforge_rage9::clip::Animation`] values;
//! [`Clip::from_native`] copies the decoded channels into a representation that
//! no longer references native bytes; [`Sampler`] binds the clip to a decoded
//! [`Skeleton`] and evaluates a [`Pose`] at a requested time.
//!
//! What the sampled rows establish, and what this crate therefore implements:
//!
//! - A bone rotation channel stores the bone's absolute local rotation. The
//!   first sample of a track equals the skeleton's stored local rotation on
//!   every resolved bone to within a thousandth of a degree.
//! - A bone translation channel stores the absolute local translation in the
//!   parent's space.
//! - A bone without a track keeps its stored local transform. No default table
//!   was found in the animation record, so the reference pose is the only
//!   behaviour the data supports.
//! - Samples are uniform in time at `duration / (frame_count - 1)`. The rows
//!   name 30, 15 and 10 Hz slices of one source, and each slice's
//!   `(frame_count - 1) / duration` equals the rate the binding applies.
//! - A target key equals the skeleton bone identifier, which equals
//!   [`lforge_rage9::rpf::names::joaat`] of the stored bone name.
//!
//! Interpolation between stored samples is not established. [`SampleRule`]
//! keeps exact stored sample evaluation as one choice and names the smoothing
//! rule separately, so no caller mistakes it for native playback.

#[cfg(test)]
mod tests;

use glam::{Quat, Vec3};

use lforge_rage9::clip::{self, Channel as NativeChannel, TrackValues, ValueType};
use lforge_scene::{Pose, PoseError, Skeleton};

/// The largest deviation from unit length a stored quaternion may carry before
/// it is treated as malformed rather than as rounding.
const QUATERNION_TOLERANCE: f32 = 0.05;

/// Why a decoded channel could not be turned into a clip.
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

/// One decoded channel.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipTrack {
    /// The stored target key.
    pub target: u32,
    /// The stored channel key.
    pub channel_key: u32,
    pub channel: Channel,
    pub samples: Samples,
}

/// Where a clip came from. Diagnostics only; sampling does not use it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Provenance {
    /// The animation key the dictionary stores.
    pub key: u32,
    /// The animation name, when the record carries one.
    pub name: Option<String>,
    /// The block encodings the animation used.
    pub encodings: Vec<u8>,
}

/// Decoded animation channels, independent of native bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub provenance: Provenance,
    /// Duration in seconds.
    pub duration: f32,
    /// The stored sample count.
    pub frame_count: u32,
    /// Seconds between two stored samples.
    pub sample_interval: f32,
    pub tracks: Vec<ClipTrack>,
    /// Tracks whose value type was not interpreted.
    pub undecoded_tracks: usize,
    /// Whether the native blocks stitched to the declared sample count.
    pub timing_consistent: bool,
    /// Issues the native decode recorded.
    pub issues: Vec<String>,
}

impl Clip {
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
            tracks.push(ClipTrack {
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
pub fn bind(clip: &Clip, skeleton: &Skeleton) -> Binding {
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
    let mut bones = Vec::with_capacity(clip.tracks.len());
    let mut ambiguous = Vec::new();
    let mut unresolved = Vec::new();
    let mut duplicate_bones = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for track in &clip.tracks {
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
    /// The clip holds no samples.
    Empty,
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
                write!(f, "time {time} is before the first sample")
            }
            SampleError::PastEnd { time, duration } => {
                write!(f, "time {time} is past the clip duration {duration}")
            }
            SampleError::Empty => f.write_str("the clip holds no samples"),
            SampleError::MissingSample { track } => {
                write!(f, "track {track} holds no sample at this time")
            }
            SampleError::Pose(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SampleError {}

/// One evaluated pose and what produced it.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// The time that was evaluated, after the outside policy.
    pub time: f32,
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

/// A clip bound to a skeleton, ready to be sampled repeatedly.
#[derive(Debug, Clone)]
pub struct Sampler<'a> {
    clip: &'a Clip,
    binding: Binding,
}

impl<'a> Sampler<'a> {
    pub fn new(clip: &'a Clip, skeleton: &Skeleton) -> Self {
        let binding = bind(clip, skeleton);
        Self { clip, binding }
    }

    pub fn clip(&self) -> &'a Clip {
        self.clip
    }

    pub fn binding(&self) -> &Binding {
        &self.binding
    }

    pub fn duration(&self) -> f32 {
        self.clip.duration
    }

    /// Evaluates the clip at `time`.
    ///
    /// Every call starts from the reference pose, so sampling at A, then B,
    /// then A again returns the same pose for each A. Nothing is accumulated.
    pub fn sample(
        &self,
        skeleton: &Skeleton,
        time: f32,
        policy: SamplePolicy,
    ) -> Result<Sample, SampleError> {
        if !time.is_finite() {
            return Err(SampleError::NonFiniteTime);
        }
        if self.clip.frame_count == 0 || self.clip.sample_count() == 0 {
            return Err(SampleError::Empty);
        }
        let duration = self.clip.duration;
        let time = match policy.outside {
            TimeOutside::Reject => {
                if time < 0.0 {
                    return Err(SampleError::BeforeStart { time });
                }
                if time > duration {
                    return Err(SampleError::PastEnd { time, duration });
                }
                time
            }
            TimeOutside::Clamp => time.clamp(0.0, duration),
            TimeOutside::Loop => {
                if duration <= 0.0 {
                    return Err(SampleError::Empty);
                }
                time.rem_euclid(duration)
            }
        };
        let interval = self.clip.sample_interval;
        let position = if interval > 0.0 { time / interval } else { 0.0 };
        let last = self.clip.sample_count().saturating_sub(1);
        let (first, second, blend) = match policy.rule {
            SampleRule::Stored => {
                let index = position.round().clamp(0.0, last as f32) as usize;
                (index, index, 0.0)
            }
            SampleRule::Smooth => {
                let floor = position.floor().clamp(0.0, last as f32);
                let index = floor as usize;
                let blend = (position - floor).clamp(0.0, 1.0);
                (index, (index + 1).min(last), blend)
            }
        };

        let mut pose = Pose::reference(skeleton);
        let mut affected = Vec::new();
        let mut unsupported = Vec::new();
        for (index, track) in self.clip.tracks.iter().enumerate() {
            let Some(bone) = self.binding.bones[index] else {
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
            time,
            pose,
            affected_bones: affected,
            unresolved_targets: self.binding.unresolved.clone(),
            unsupported_channels: unsupported,
        })
    }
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
