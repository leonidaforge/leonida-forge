//! The clip dictionary resource family and the animation blocks it holds.
//!
//! A `.zcd` row (type 67) and a `.zpm` row (type 70) are RAGE resources whose
//! system segment holds a named dictionary of clips. The `.zcd` form also holds
//! animation dictionaries whose `crAnimation` records carry the sampled tracks.
//! Everything below is a structure walk over observed GTA VI rows; the reported
//! evidence index names the rows.
//!
//! Observed dictionary head, system-relative:
//!
//! | Offset | Size | Observation                                              |
//! | -----: | ---: | -------------------------------------------------------- |
//! | `+0x00` |  8 | Zero in every sample                                       |
//! | `+0x08` |  8 | System pointer to the page map                             |
//! | `+0x38` |  8 | System pointer to the dictionary name                      |
//! | `+0x40` |  2 | Name length                                               |
//! | `+0x42` |  2 | Name capacity                                             |
//! | `+0x48` |  8 | System pointer to the clip map bucket array                |
//! | `+0x50` |  4 | Bucket count                                              |
//! | `+0x58` |  4 | Clip count                                                |
//! | `+0x68` |  4 | Dictionary key                                            |
//! | `+0x6C` |  4 | The constant `2` in every `.zcd` sample                    |
//! | `+0x70` |  8 | System pointer to the animation dictionary array           |
//! | `+0x78` |  2 | Animation dictionary count                                |
//! | `+0x7A` |  2 | Animation dictionary capacity                             |
//!
//! A map bucket holds a system pointer to a 24-byte node `{u32 key, u32 zero,
//! u64 value, u64 next}`; the value points at a clip record. A `.zcd` clip
//! record carries its path at `+0x28`, its duration at `+0x78` and its animation
//! bindings through the holder at `+0x68`. A `.zpm` clip stores a key where the
//! path pointer sits and its path at `+0x30`; its animation array holds keys
//! without inline animations, so this decoder reports those clips as
//! unsupported rather than reading the wrong field.
//!
//! An animation dictionary record is 16 bytes `{u64 dictionary, u32 key,
//! u32 one}` and the dictionary it names repeats the clip dictionary head: a
//! name at `+0x38` and a map at `+0x48` whose values are `crAnimation` records.
//!
//! Observed `crAnimation` record:
//!
//! | Offset | Size | Observation                                              |
//! | -----: | ---: | -------------------------------------------------------- |
//! | `+0x20` |  2 | Flags                                                     |
//! | `+0x24` |  2 | Stored sample count                                       |
//! | `+0x26` |  2 | Sequence frame limit                                      |
//! | `+0x28` |  4 | Duration in seconds                                       |
//! | `+0x2C` |  4 | Signature                                                 |
//! | `+0x30` |  8 | System pointer to the animation name                      |
//! | `+0x48` |  4 | Largest block size                                        |
//! | `+0x50` |  8 | System pointer to the block pointer array                 |
//! | `+0x58` |  2 | Block count                                               |
//! | `+0x60` |  8 | System pointer to the 12-byte track descriptors            |
//! | `+0x68` |  2 | Track count                                               |
//!
//! One track descriptor is `{u32 target key, u32 channel key, u32 value type}`.
//! A target key equals the skeleton bone identifier, which equals
//! [`crate::rpf::names::joaat`] of the stored bone name: `SKEL_ROOT` identifies
//! as `0x6686685C` on the sampled skeleton and the animation targeting it stores
//! the same word. The channel key `0x98E1750C` hashes `bonerotation` and always
//! carries value type `0` (quaternion); `0xF791A95F` hashes `bonetranslation` and
//! always carries value type `2` (three components). A track whose channel key
//! is neither is kept with its key and value type, not interpreted.
//!
//! A block is a `crAnimSequence`: a 0x20-byte header, a descriptor region, a
//! per-frame bit stream, eleven class counts, and one target-slot table per
//! non-empty class. Slots are four `f32` per track, so track `i` owns
//! `4i .. 4i + 3`. The header, from `+0x00`: `{u32 signature, u32 payload size,
//! u32 zero, u32 descriptor bytes, u32 index table end, u16 version = 2,
//! u16 frame count, u16 frame stride, u16 setup words, u16 frame bits,
//! u8 class count = 11, u8 fast-seek flag}`.
//!
//! The class decoder implements the encodings the corpus shows. Classes 0, 1
//! and 2 store constant samples; class 4 stores `{bits, quantum, offset}` per
//! channel and reads one unsigned integer per frame; class 5 stores an index
//! into a quantized table; class 7 reconstructs the omitted quaternion
//! component as the non-negative root and renormalises; class 8 normalises four
//! stored components; class 10 is a 64-frame superblock curve over eight lanes
//! whose superblock anchors and cumulative bit offsets are checked before a
//! value is accepted. Classes 3, 6 and 9 are expected empty and any other
//! declared class rejects the block.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fmt;

use crate::resource::Pointer;

/// Bytes of the dictionary head this module reads.
pub const HEADER_LEN: usize = 0x80;
/// Bytes of one map node.
pub const NODE_LEN: usize = 24;
/// Bytes of one animation dictionary record.
pub const ANIMATION_DICTIONARY_LEN: usize = 16;
/// Bytes of one clip animation binding.
pub const BINDING_LEN: usize = 0x38;
/// Bytes of one track descriptor.
pub const TRACK_LEN: usize = 12;
/// Bytes of a block header.
pub const BLOCK_HEADER_LEN: usize = 0x20;
/// The channel class count every sampled block declares.
pub const CLASS_COUNT: usize = 11;
/// Floats one track occupies in a block's slot array.
pub const SLOTS_PER_TRACK: usize = 4;
/// The channel key of a bone rotation track (`joaat("bonerotation")`).
pub const CHANNEL_BONE_ROTATION: u32 = 0x98E1_750C;
/// The channel key of a bone translation track (`joaat("bonetranslation")`).
pub const CHANNEL_BONE_TRANSLATION: u32 = 0xF791_A95F;
/// The block version every sampled block carries.
pub const BLOCK_VERSION: u16 = 2;
/// The most map buckets one map may declare.
pub const MAX_MAP_BUCKETS: usize = 1 << 16;
/// The most clips one dictionary may declare.
pub const MAX_CLIPS: usize = 1 << 13;
/// The most animation dictionaries one dictionary may declare.
pub const MAX_ANIMATION_DICTIONARIES: usize = 1 << 10;
/// The most animations one animation dictionary may declare.
pub const MAX_ANIMATIONS: usize = 1 << 13;
/// The most map nodes one map walk may visit.
pub const MAX_MAP_NODES: usize = 1 << 16;
/// The most tracks one animation may declare.
pub const MAX_TRACKS: usize = 1 << 12;
/// The most blocks one animation may declare.
pub const MAX_BLOCKS: usize = 1 << 10;
/// The most samples one animation may decode: 16 MiB of `f32` values.
pub const MAX_DECODED_VALUES: usize = 4 << 20;
/// Longest dictionary, clip or bone name accepted, including its terminator.
const MAX_NAME: usize = 512;
/// The decoded value count of one block is bounded separately, so a malformed
/// frame count cannot reserve more than one block's worth first.
const MAX_BLOCK_VALUES: usize = MAX_DECODED_VALUES;
/// Bits a quantized descriptor may declare per value.
const MAX_SAMPLE_BITS: u32 = 32;

/// A structural problem with a clip dictionary or animation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    /// The head does not have the shape of a clip dictionary.
    NotClipDictionary,
    /// A pointer that does not decode to a system offset inside the segment.
    Pointer {
        field: &'static str,
        at: usize,
        value: u64,
    },
    /// A record that would end outside the segment.
    Bounds {
        field: &'static str,
        at: usize,
        len: u64,
        size: u64,
    },
    /// A declared count that was reduced to what the segment can hold.
    Clamped {
        field: &'static str,
        declared: u64,
        used: u64,
    },
    /// A record whose fields contradict each other.
    Malformed { field: &'static str, detail: String },
    /// A representation this decoder does not interpret.
    Unsupported { field: &'static str, detail: String },
    /// A read or allocation limit was reached.
    Limit { field: &'static str, detail: String },
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Issue::NotClipDictionary => f.write_str("not a clip dictionary resource"),
            Issue::Pointer { field, at, value } => {
                write!(f, "{field} at +{at:#x} is not a system pointer: {value:#x}")
            }
            Issue::Bounds {
                field,
                at,
                len,
                size,
            } => write!(f, "{field} at +{at:#x} spans {len} bytes past {size}"),
            Issue::Clamped {
                field,
                declared,
                used,
            } => write!(f, "{field} declares {declared}, using {used}"),
            Issue::Malformed { field, detail } => write!(f, "{field}: {detail}"),
            Issue::Unsupported { field, detail } => {
                write!(f, "{field} is not supported: {detail}")
            }
            Issue::Limit { field, detail } => write!(f, "{field} exceeds a limit: {detail}"),
        }
    }
}

impl std::error::Error for Issue {}

type Result<T> = std::result::Result<T, Issue>;

/// A system pointer, or `None` for a word that is null or reaches another
/// segment. Used where a field may legitimately be a key instead of a pointer.
fn system_pointer(value: u64) -> Option<u32> {
    match Pointer::decode(value) {
        Some(Pointer::System(offset)) => Some(offset),
        _ => None,
    }
}

/// A system pointer that may be null. A word that is neither null nor a
/// system offset into the segment is reported.
fn optional_pointer_at(system: &[u8], at: usize, field: &'static str) -> Result<Option<u32>> {
    let value = u64_at(system, at, field)?;
    if value == 0 {
        return Ok(None);
    }
    match Pointer::decode(value) {
        Some(Pointer::System(offset)) if (offset as usize) < system.len() => Ok(Some(offset)),
        _ => Err(Issue::Pointer { field, at, value }),
    }
}

fn slice_at<'a>(system: &'a [u8], at: u32, len: u64, field: &'static str) -> Result<&'a [u8]> {
    let end = u64::from(at).checked_add(len).ok_or(Issue::Bounds {
        field,
        at: at as usize,
        len,
        size: system.len() as u64,
    })?;
    if end > system.len() as u64 {
        return Err(Issue::Bounds {
            field,
            at: at as usize,
            len,
            size: system.len() as u64,
        });
    }
    Ok(&system[at as usize..end as usize])
}

fn u16_at(system: &[u8], at: usize, field: &'static str) -> Result<u16> {
    let bytes = slice_at(system, at as u32, 2, field)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(system: &[u8], at: usize, field: &'static str) -> Result<u32> {
    let bytes = slice_at(system, at as u32, 4, field)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn u64_at(system: &[u8], at: usize, field: &'static str) -> Result<u64> {
    let bytes = slice_at(system, at as u32, 8, field)?;
    Ok(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn f32_at(system: &[u8], at: usize, field: &'static str) -> Result<f32> {
    u32_at(system, at, field).map(f32::from_bits)
}

fn name_at(system: &[u8], at: u32, field: &'static str) -> Result<String> {
    let tail = system.get(at as usize..).ok_or(Issue::Bounds {
        field,
        at: at as usize,
        len: 0,
        size: system.len() as u64,
    })?;
    let end = tail
        .iter()
        .take(MAX_NAME)
        .position(|&byte| byte == 0)
        .ok_or(Issue::Malformed {
            field,
            detail: format!("no terminator within {MAX_NAME} bytes at +{at:#x}"),
        })?;
    std::str::from_utf8(&tail[..end])
        .map(str::to_owned)
        .map_err(|_| Issue::Malformed {
            field,
            detail: format!("the name at +{at:#x} is not UTF-8"),
        })
}

/// How a clip record stores its identity and bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipForm {
    /// A `.zcd` clip: a path at `+0x28`, a duration at `+0x78`, and animation
    /// bindings whose entries name an animation.
    Path,
    /// A `.zpm` clip: a key at `+0x28`, a path at `+0x30`, and bindings that
    /// hold animation keys without an inline animation array. This decoder
    /// enumerates the record but does not sample it.
    Motion,
}

impl ClipForm {
    pub fn name(self) -> &'static str {
        match self {
            ClipForm::Path => "clip",
            ClipForm::Motion => "motion",
        }
    }
}

/// One animation slice a clip plays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Binding {
    /// The animation the slice reads, when the record names one.
    pub animation: Option<u32>,
    /// The animation key.
    pub animation_key: u32,
    /// Start time inside the animation, seconds.
    pub start_time: f32,
    /// End time inside the animation, seconds.
    pub end_time: f32,
    /// Playback rate the slice applies.
    pub rate: f32,
}

impl Binding {
    /// The clip time this slice spans: `(end - start) / rate`.
    ///
    /// On the sampled rows this equals the clip record's duration to within the
    /// stored `f32` precision, which is what ties the clip and its slices
    /// together.
    pub fn duration(&self) -> f32 {
        (self.end_time - self.start_time) / self.rate
    }
}

/// One clip record of a dictionary.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    /// The map key.
    pub key: u32,
    /// The record offset in the system segment.
    pub at: u32,
    pub form: ClipForm,
    pub name: Option<String>,
    /// The stored duration in seconds; `None` for a form this decoder does not
    /// read the duration of.
    pub duration: Option<f32>,
    /// The stored type word at `+0x10`.
    pub clip_type: u32,
    /// The stored parent dictionary key at `+0x5C`, when the record carries it.
    pub dictionary_key: Option<u32>,
    pub bindings: Vec<Binding>,
}

impl Clip {
    /// Whether a sampler may read samples for this clip through its bindings.
    pub fn sampling_eligible(&self) -> bool {
        self.form == ClipForm::Path && self.bindings.iter().any(|b| b.animation.is_some())
    }
}

/// One `crAnimation` record an animation dictionary names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimationRef {
    pub key: u32,
    pub at: u32,
    /// Index into [`Dictionary::animation_dictionaries`].
    pub dictionary: usize,
}

/// One animation dictionary inside a clip dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimationDictionary {
    pub key: u32,
    /// The dictionary record offset; `None` when it holds no inline animations.
    pub at: Option<u32>,
    pub name: Option<String>,
    /// The number of animations the map holds.
    pub animation_count: usize,
}

/// A parsed clip dictionary. Structurally complete does not imply that a clip's
/// animation is decoded or supported.
#[derive(Debug, Clone, PartialEq)]
pub struct Dictionary {
    pub name: Option<String>,
    pub key: Option<u32>,
    pub clips: Vec<Clip>,
    pub animations: Vec<AnimationRef>,
    pub animation_dictionaries: Vec<AnimationDictionary>,
    /// Problems that did not prevent the walk from continuing.
    pub issues: Vec<Issue>,
    /// Whether every declared record was read and no issue was recorded.
    pub complete: bool,
}

fn walk_map(
    system: &[u8],
    buckets: u32,
    bucket_count: usize,
    field: &'static str,
) -> Result<Vec<(u32, u32)>> {
    let mut nodes = 0usize;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for bucket in 0..bucket_count {
        let slot = buckets as usize + bucket * 8;
        let mut node = optional_pointer_at(system, slot, field)?;
        while let Some(at) = node {
            nodes += 1;
            if nodes > MAX_MAP_NODES {
                return Err(Issue::Limit {
                    field,
                    detail: format!("more than {MAX_MAP_NODES} map nodes"),
                });
            }
            if !seen.insert(at) {
                return Err(Issue::Malformed {
                    field,
                    detail: format!("the chain revisits node +{at:#x}"),
                });
            }
            let key = u32_at(system, at as usize, field)?;
            let value = optional_pointer_at(system, at as usize + 8, field)?;
            if let Some(value) = value {
                out.push((key, value));
                if out.len() > MAX_CLIPS {
                    return Err(Issue::Limit {
                        field,
                        detail: format!("more than {MAX_CLIPS} entries"),
                    });
                }
            }
            let next = u64_at(system, at as usize + 16, field)?;
            node = if next == 0 {
                None
            } else {
                let at = at as usize + 16;
                match Pointer::decode(next) {
                    Some(Pointer::System(offset)) if (offset as usize) < system.len() => {
                        Some(offset)
                    }
                    _ => {
                        return Err(Issue::Pointer {
                            field,
                            at,
                            value: next,
                        });
                    }
                }
            };
        }
    }
    Ok(out)
}

fn read_binding(system: &[u8], at: u32) -> Result<Binding> {
    Ok(Binding {
        animation: optional_pointer_at(system, at as usize, "binding animation")?,
        animation_key: u32_at(system, at as usize + 8, "binding key")?,
        start_time: f32_at(system, at as usize + 0x28, "binding start")?,
        end_time: f32_at(system, at as usize + 0x2C, "binding end")?,
        rate: f32_at(system, at as usize + 0x30, "binding rate")?,
    })
}

fn read_clip(system: &[u8], key: u32, at: u32) -> Result<Clip> {
    slice_at(system, at, HEADER_LEN as u64, "clip record")?;
    let clip_type = u32_at(system, at as usize + 0x10, "clip type")?;
    let path = system_pointer(u64_at(system, at as usize + 0x28, "clip path")?)
        .filter(|offset| (*offset as usize) < system.len());
    let form = if path.is_some() {
        ClipForm::Path
    } else {
        ClipForm::Motion
    };
    let (name, duration, dictionary_key, bindings_at, bindings_count) = match form {
        ClipForm::Path => {
            let name = match path {
                Some(path) => Some(name_at(system, path, "clip path")?),
                None => None,
            };
            let holder = optional_pointer_at(system, at as usize + 0x68, "clip bindings")?;
            let (bindings_at, bindings_count) = match holder {
                Some(holder) => {
                    let array = optional_pointer_at(system, holder as usize, "binding array")?;
                    let count = u16_at(system, holder as usize + 8, "binding count")? as usize;
                    (array, count)
                }
                None => (None, 0),
            };
            (
                name,
                Some(f32_at(system, at as usize + 0x78, "clip duration")?),
                Some(u32_at(system, at as usize + 0x5C, "clip dictionary key")?),
                bindings_at,
                bindings_count,
            )
        }
        ClipForm::Motion => {
            let name = optional_pointer_at(system, at as usize + 0x30, "motion path")?
                .map(|path| name_at(system, path, "motion path"))
                .transpose()?;
            (name, None, None, None, 0)
        }
    };
    let mut bindings = Vec::new();
    if let (Some(array), true) = (bindings_at, bindings_count > 0) {
        if bindings_count > MAX_CLIPS {
            return Err(Issue::Limit {
                field: "clip bindings",
                detail: format!("{bindings_count} bindings"),
            });
        }
        slice_at(
            system,
            array,
            (bindings_count as u64) * BINDING_LEN as u64,
            "binding array",
        )?;
        for index in 0..bindings_count {
            let entry = array + (index * BINDING_LEN) as u32;
            bindings.push(read_binding(system, entry)?);
        }
    }
    Ok(Clip {
        key,
        at,
        form,
        name,
        duration,
        clip_type,
        dictionary_key,
        bindings,
    })
}

/// Which component of a track sample the value type names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    /// Four components, a quaternion.
    Quaternion,
    /// Three components.
    Vector3,
    /// One component.
    Float,
    /// A stored value type this decoder does not interpret.
    Other(u32),
}

impl ValueType {
    pub fn from_stored(value: u32) -> Self {
        match value {
            0 => ValueType::Quaternion,
            2 => ValueType::Vector3,
            4 => ValueType::Float,
            other => ValueType::Other(other),
        }
    }

    pub fn components(self) -> usize {
        match self {
            ValueType::Quaternion => 4,
            ValueType::Vector3 => 3,
            ValueType::Float => 1,
            ValueType::Other(_) => 0,
        }
    }
}

/// What a track animates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// A bone's local rotation, absolute.
    BoneRotation,
    /// A bone's local translation, absolute.
    BoneTranslation,
    /// A channel key this decoder does not interpret.
    Other(u32),
}

impl Channel {
    pub fn from_key(key: u32) -> Self {
        match key {
            CHANNEL_BONE_ROTATION => Channel::BoneRotation,
            CHANNEL_BONE_TRANSLATION => Channel::BoneTranslation,
            other => Channel::Other(other),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Channel::BoneRotation => "bone rotation",
            Channel::BoneTranslation => "bone translation",
            Channel::Other(_) => "other",
        }
    }
}

/// One track descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Track {
    /// The target key: a skeleton bone identifier for a bone channel.
    pub target: u32,
    pub channel_key: u32,
    pub channel: Channel,
    pub value: ValueType,
}

/// The decoded samples of one track, one entry per stored sample.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackValues {
    Quaternion(Vec<[f32; 4]>),
    Vector3(Vec<[f32; 3]>),
    Float(Vec<f32>),
    /// The value type was not interpreted, so no samples are exposed.
    Undecoded {
        value_type: u32,
    },
}

impl TrackValues {
    pub fn len(&self) -> usize {
        match self {
            TrackValues::Quaternion(values) => values.len(),
            TrackValues::Vector3(values) => values.len(),
            TrackValues::Float(values) => values.len(),
            TrackValues::Undecoded { .. } => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One decoded block, kept for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Block offset in the system segment.
    pub at: u32,
    pub signature: u32,
    pub payload_size: u32,
    pub frame_count: u16,
    pub frame_stride: u16,
    pub bits_per_frame: u16,
    pub class_counts: [u16; CLASS_COUNT],
    /// Bytes after the index table, which the fast-seek flag marks as records
    /// this decoder does not read.
    pub trailer_bytes: u32,
    /// Whether the header's fast-seek byte is non-zero.
    pub fast_seek: bool,
    /// The class encodings the block used.
    pub encodings: Vec<u8>,
}

/// A decoded `crAnimation`.
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    pub key: u32,
    pub at: u32,
    pub name: Option<String>,
    pub flags: u16,
    /// The stored sample count the record declares.
    pub frame_count: u16,
    /// The per-block sample limit the record declares.
    pub sequence_frames: u16,
    /// Duration in seconds.
    pub duration: f32,
    pub signature: u32,
    pub tracks: Vec<Track>,
    /// One entry per track, in track order.
    pub samples: Vec<TrackValues>,
    pub blocks: Vec<Block>,
    /// Whether the blocks stitch to exactly `frame_count` samples.
    pub timing_consistent: bool,
    /// Problems recorded while decoding; empty means the decode matches the
    /// limits and checks this module applies.
    pub issues: Vec<Issue>,
}

impl Animation {
    /// Seconds between two stored samples.
    ///
    /// The samples are stored uniformly; the sampled rows name 30, 15 and 10 Hz
    /// slices of one source and their `(frame_count - 1) / duration` equals the
    /// rate in their names. `None` when the timing is not usable.
    pub fn sample_interval(&self) -> Option<f32> {
        if self.frame_count < 2 {
            return None;
        }
        let interval = self.duration / f32::from(self.frame_count - 1);
        (interval.is_finite() && interval > 0.0).then_some(interval)
    }

    /// The time of one stored sample.
    pub fn sample_time(&self, sample: usize) -> Option<f32> {
        let interval = self.sample_interval()?;
        let sample = u16::try_from(sample).ok()?;
        (sample < self.frame_count).then(|| f32::from(sample) * interval)
    }

    /// The sample count every decoded track holds.
    pub fn decoded_samples(&self) -> usize {
        self.samples.first().map_or(0, TrackValues::len)
    }
}

/// Parses the dictionary head, the clip map and the animation dictionary array.
///
/// Animations are not decoded here: [`read_animation`] decodes one on demand so
/// enumerating a large container never inflates every block.
pub fn read_dictionary(system: &[u8]) -> Result<Dictionary> {
    if system.len() < HEADER_LEN || crate::resource::page_map_offset(system).is_none() {
        return Err(Issue::NotClipDictionary);
    }
    let mut issues = Vec::new();
    let name = match optional_pointer_at(system, 0x38, "dictionary name") {
        Ok(Some(at)) => match name_at(system, at, "dictionary name") {
            Ok(name) => Some(name),
            Err(issue) => {
                issues.push(issue);
                None
            }
        },
        Ok(None) => None,
        Err(issue) => {
            issues.push(issue);
            None
        }
    };
    let key = u32_at(system, 0x68, "dictionary key").ok();
    let bucket_pointer = optional_pointer_at(system, 0x48, "clip map")?;
    let bucket_count = u32_at(system, 0x50, "clip map buckets")? as usize;
    if bucket_count > MAX_MAP_BUCKETS {
        return Err(Issue::Limit {
            field: "clip map buckets",
            detail: format!("{bucket_count}"),
        });
    }
    let declared_clips = u32_at(system, 0x58, "clip count")? as usize;

    let mut clips = Vec::new();
    if let Some(buckets) = bucket_pointer {
        for (key, at) in walk_map(system, buckets, bucket_count, "clip map")? {
            if clips.len() >= MAX_CLIPS {
                break;
            }
            match read_clip(system, key, at) {
                Ok(clip) => clips.push(clip),
                Err(issue) => issues.push(issue),
            }
        }
    } else if declared_clips > 0 {
        issues.push(Issue::Malformed {
            field: "clip map",
            detail: format!("{declared_clips} clips declared without a map"),
        });
    }
    if clips.len() != declared_clips {
        issues.push(Issue::Clamped {
            field: "clip count",
            declared: declared_clips as u64,
            used: clips.len() as u64,
        });
    }

    let mut animations = Vec::new();
    let mut animation_dictionaries = Vec::new();
    if let Some(array) = optional_pointer_at(system, 0x70, "animation dictionaries")? {
        let count = u16_at(system, 0x78, "animation dictionary count")? as usize;
        if count > MAX_ANIMATION_DICTIONARIES {
            return Err(Issue::Limit {
                field: "animation dictionaries",
                detail: format!("{count}"),
            });
        }
        slice_at(
            system,
            array,
            (count * ANIMATION_DICTIONARY_LEN) as u64,
            "animation dictionary array",
        )?;
        for index in 0..count {
            let record = array + (index * ANIMATION_DICTIONARY_LEN) as u32;
            let key = u32_at(system, record as usize + 8, "animation dictionary key")?;
            let pointer = optional_pointer_at(system, record as usize, "animation dictionary")?;
            let (at, name, animation_count) = match pointer {
                Some(at) => {
                    let name = match optional_pointer_at(
                        system,
                        at as usize + 0x38,
                        "animation dictionary name",
                    ) {
                        Ok(Some(pointer)) => {
                            match name_at(system, pointer, "animation dictionary name") {
                                Ok(name) => Some(name),
                                Err(issue) => {
                                    issues.push(issue);
                                    None
                                }
                            }
                        }
                        Ok(None) => None,
                        Err(issue) => {
                            issues.push(issue);
                            None
                        }
                    };
                    let mut animation_count = 0usize;
                    if let Ok(Some(buckets)) =
                        optional_pointer_at(system, at as usize + 0x48, "animation map")
                    {
                        let bucket_count =
                            u32_at(system, at as usize + 0x50, "animation map buckets")? as usize;
                        if bucket_count <= MAX_MAP_BUCKETS {
                            for (animation_key, animation_at) in
                                walk_map(system, buckets, bucket_count, "animation map")?
                            {
                                if animations.len() >= MAX_ANIMATIONS {
                                    break;
                                }
                                animations.push(AnimationRef {
                                    key: animation_key,
                                    at: animation_at,
                                    dictionary: animation_dictionaries.len(),
                                });
                                animation_count += 1;
                            }
                        } else {
                            issues.push(Issue::Limit {
                                field: "animation map buckets",
                                detail: format!("{bucket_count}"),
                            });
                        }
                    }
                    (Some(at), name, animation_count)
                }
                None => (None, None, 0),
            };
            animation_dictionaries.push(AnimationDictionary {
                key,
                at,
                name,
                animation_count,
            });
        }
    }

    let complete = issues.is_empty();
    Ok(Dictionary {
        name,
        key,
        clips,
        animations,
        animation_dictionaries,
        issues,
        complete,
    })
}

/// Reads a little-endian unsigned integer of at most 32 bits from a byte slice.
struct Bits<'a> {
    bytes: &'a [u8],
}

impl Bits<'_> {
    fn read(&self, bit: usize, count: usize) -> Option<u32> {
        if count == 0 {
            return Some(0);
        }
        if count > 32 {
            return None;
        }
        let last_bit = bit.checked_add(count)?;
        if last_bit > self.bytes.len() * 8 {
            return None;
        }
        let mut acc = 0u64;
        let first = bit / 8;
        let take = last_bit.div_ceil(8) - first;
        if take > 8 {
            return None;
        }
        for index in 0..take {
            acc |= u64::from(self.bytes[first + index]) << (index * 8);
        }
        Some(((acc >> (bit % 8)) & ((1u64 << count) - 1)) as u32)
    }

    /// The bit index one past the highest set bit, as the class-10 unary run
    /// reader needs.
    fn high_bit(&self) -> usize {
        for index in (0..self.bytes.len()).rev() {
            let byte = self.bytes[index];
            if byte != 0 {
                return index * 8 + (8 - byte.leading_zeros() as usize);
            }
        }
        0
    }
}

fn zigzag(value: u32) -> i32 {
    ((value >> 1) as i32) ^ -((value & 1) as i32)
}

/// One decoded block: four float slots per track, one sample per frame.
struct DecodedBlock {
    frames: usize,
    slots: Vec<Vec<f32>>,
    report: Block,
}

fn decode_class10(frames: usize, raw: &[u8], field: &'static str) -> Result<Vec<f32>> {
    if raw.len() < 16 {
        return Err(Issue::Malformed {
            field,
            detail: "class 10 channel shorter than its header".to_string(),
        });
    }
    let view = Bits { bytes: raw };
    let dwords = view.read(0, 32).ok_or(Issue::Malformed {
        field,
        detail: "class 10 dword count".to_string(),
    })? as usize;
    let dword_bytes = dwords.checked_mul(4).ok_or(Issue::Malformed {
        field,
        detail: "class 10 dword count overflows".to_string(),
    })?;
    if dwords < 4 || dword_bytes > raw.len() {
        return Err(Issue::Malformed {
            field,
            detail: format!("class 10 declares {dwords} dwords in {} bytes", raw.len()),
        });
    }
    let offset_bits = raw[4] as usize;
    let anchor_bits = raw[5] as usize;
    let lane_dwords = raw[6] as usize;
    if offset_bits > 32 || anchor_bits > 32 {
        return Err(Issue::Malformed {
            field,
            detail: format!("class 10 prefix widths {offset_bits} and {anchor_bits}"),
        });
    }
    let quantum = f32::from_bits(u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]));
    let offset = f32::from_bits(u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]));
    if !quantum.is_finite() || !offset.is_finite() {
        return Err(Issue::Malformed {
            field,
            detail: "class 10 quantum or offset is not finite".to_string(),
        });
    }
    if 4 + 8 * lane_dwords > dwords {
        return Err(Issue::Malformed {
            field,
            detail: "class 10 lane storage exceeds the channel".to_string(),
        });
    }
    let prefix_dwords = dwords - 4 - 8 * lane_dwords;
    let prefix_bytes = prefix_dwords.checked_mul(4).ok_or(Issue::Malformed {
        field,
        detail: "class 10 prefix length overflows".to_string(),
    })?;
    let prefix = &raw[16..16 + prefix_bytes];
    let prefix_bits = Bits { bytes: prefix };
    let lane_base = 16 + prefix_bytes;

    let superblocks = frames.div_ceil(64).max(1);
    let groups = frames.saturating_sub(1).div_ceil(8);
    let header_bits =
        superblocks
            .checked_mul(offset_bits + anchor_bits)
            .ok_or(Issue::Malformed {
                field,
                detail: "class 10 prefix size overflows".to_string(),
            })?;
    if header_bits > prefix.len() * 8 {
        return Err(Issue::Malformed {
            field,
            detail: "class 10 superblock tables exceed the prefix".to_string(),
        });
    }
    let mut offsets = Vec::with_capacity(superblocks);
    for index in 0..superblocks {
        offsets.push(
            prefix_bits
                .read(index * offset_bits, offset_bits)
                .ok_or(Issue::Malformed {
                    field,
                    detail: "class 10 superblock offset".to_string(),
                })? as usize,
        );
    }
    let anchor_base = superblocks * offset_bits;
    let mut anchors = Vec::with_capacity(superblocks);
    for index in 0..superblocks {
        anchors.push(
            prefix_bits
                .read(anchor_base + index * anchor_bits, anchor_bits)
                .ok_or(Issue::Malformed {
                    field,
                    detail: "class 10 superblock anchor".to_string(),
                })? as i32,
        );
    }
    let high = prefix_bits.high_bit();
    let mut runs = Vec::with_capacity(groups);
    let mut position = header_bits;
    while position < high {
        let mut zeros = 0usize;
        while position < high && prefix_bits.read(position, 1) == Some(0) {
            zeros += 1;
            position += 1;
        }
        if position < high {
            position += 1;
            runs.push(zeros);
        }
    }
    if runs.len() != groups {
        return Err(Issue::Malformed {
            field,
            detail: format!(
                "class 10 declares {groups} width runs but the prefix holds {}",
                runs.len()
            ),
        });
    }
    for superblock in 0..superblocks {
        let expected: usize = runs[..(superblock * 8).min(runs.len())].iter().sum();
        if expected != offsets[superblock] {
            return Err(Issue::Malformed {
                field,
                detail: format!(
                    "class 10 superblock {superblock} stores bit offset {} but the runs give {expected}",
                    offsets[superblock]
                ),
            });
        }
    }

    let lane_bytes = lane_dwords * 4;
    let mut lanes: Vec<Vec<u8>> = Vec::with_capacity(8);
    for lane in 0..8 {
        // Lane words are interleaved by slice: lane_l_words[s * 8 + lane].
        let mut owned = vec![0u8; lane_bytes];
        for slice in 0..lane_dwords {
            let at = lane_base + (slice * 8 + lane) * 4;
            owned[slice * 4..slice * 4 + 4].copy_from_slice(&raw[at..at + 4]);
        }
        lanes.push(owned);
    }
    let runs_total: usize = runs.iter().sum();
    if runs_total > lane_bytes * 8 {
        return Err(Issue::Malformed {
            field,
            detail: format!("class 10 consumes {runs_total} bits per lane from {lane_bytes} bytes"),
        });
    }
    let mut deltas = Vec::with_capacity(runs.len() * 8);
    let mut bit = 0usize;
    for &width in &runs {
        for lane in &lanes {
            let view = Bits { bytes: lane };
            let value = view.read(bit, width).ok_or(Issue::Malformed {
                field,
                detail: "class 10 delta read".to_string(),
            })?;
            deltas.push(zigzag(value));
        }
        bit += width;
    }

    let mut integers = vec![0i32; frames];
    for superblock in 0..superblocks {
        let start = superblock * 64;
        let mut position = anchors[superblock];
        let mut velocity = 0i32;
        if start < frames {
            integers[start] = position;
        }
        let end = frames.min(start + 64);
        for (frame, slot) in integers.iter_mut().enumerate().take(end).skip(start + 1) {
            velocity = velocity.wrapping_add(deltas.get(frame - 1).copied().unwrap_or(0));
            position = position.wrapping_add(velocity);
            *slot = position;
        }
        if superblock + 1 < superblocks {
            velocity = velocity.wrapping_add(deltas.get(start + 63).copied().unwrap_or(0));
            position = position.wrapping_add(velocity);
            if position != anchors[superblock + 1] {
                return Err(Issue::Malformed {
                    field,
                    detail: format!(
                        "class 10 superblock {superblock} ends at {position}, not at its anchor {}",
                        anchors[superblock + 1]
                    ),
                });
            }
        }
    }
    Ok(integers
        .into_iter()
        .map(|value| offset + value as f32 * quantum)
        .collect())
}

fn decode_block(system: &[u8], at: u32, track_count: usize) -> Result<DecodedBlock> {
    let header = slice_at(system, at, BLOCK_HEADER_LEN as u64, "block header")?;
    let word = |offset: usize| -> u32 {
        u32::from_le_bytes([
            header[offset],
            header[offset + 1],
            header[offset + 2],
            header[offset + 3],
        ])
    };
    let signature = word(0x00);
    let payload_size = word(0x04);
    let descriptor_bytes = word(0x0C);
    let index_end = word(0x10);
    let version = u16::from_le_bytes([header[0x14], header[0x15]]);
    let frames = u16::from_le_bytes([header[0x16], header[0x17]]) as usize;
    let stride = u16::from_le_bytes([header[0x18], header[0x19]]) as usize;
    let bits_per_frame = u16::from_le_bytes([header[0x1C], header[0x1D]]) as usize;
    let classes = header[0x1E];
    let seek = header[0x1F];
    if version != BLOCK_VERSION {
        return Err(Issue::Unsupported {
            field: "block version",
            detail: format!("{version}"),
        });
    }
    if classes as usize != CLASS_COUNT {
        return Err(Issue::Unsupported {
            field: "block channel classes",
            detail: format!("{classes}"),
        });
    }
    if frames == 0 {
        return Err(Issue::Malformed {
            field: "block frame count",
            detail: "zero".to_string(),
        });
    }
    if track_count > MAX_TRACKS {
        return Err(Issue::Limit {
            field: "track count",
            detail: format!("{track_count}"),
        });
    }
    let descriptor_end = (BLOCK_HEADER_LEN as u64)
        .checked_add(u64::from(descriptor_bytes))
        .and_then(|value| value.checked_add(u64::from(at)))
        .ok_or(Issue::Malformed {
            field: "block descriptor extent",
            detail: "overflows".to_string(),
        })?;
    let frame_bytes = (frames as u64)
        .checked_mul(stride as u64)
        .ok_or(Issue::Malformed {
            field: "block frame bytes",
            detail: "overflows".to_string(),
        })?;
    let counts_at = descriptor_end
        .checked_add(frame_bytes)
        .ok_or(Issue::Malformed {
            field: "block counts",
            detail: "overflows".to_string(),
        })?;
    let counts = slice_at(
        system,
        counts_at as u32,
        (CLASS_COUNT * 2) as u64,
        "block class counts",
    )?;
    let mut class_counts = [0u16; CLASS_COUNT];
    for (index, slot) in class_counts.iter_mut().enumerate() {
        *slot = u16::from_le_bytes([counts[index * 2], counts[index * 2 + 1]]);
    }
    let index_limit = u64::from(at) + u64::from(index_end);
    if index_limit > system.len() as u64 || index_limit < counts_at + CLASS_COUNT as u64 * 2 {
        return Err(Issue::Malformed {
            field: "block index table",
            detail: format!("ends at +{index_limit:#x}"),
        });
    }
    let mut position = counts_at + CLASS_COUNT as u64 * 2;
    let mut targets: Vec<Vec<usize>> = vec![Vec::new(); CLASS_COUNT];
    for (class, &count) in class_counts.iter().enumerate() {
        let count = count as usize;
        if count == 0 {
            continue;
        }
        let padded = (count + 3) & !3;
        let bytes = (padded * 2) as u64;
        if position + bytes > index_limit {
            return Err(Issue::Malformed {
                field: "block target table",
                detail: format!("class {class} run ends past the index table"),
            });
        }
        let table = slice_at(system, position as u32, bytes, "block target table")?;
        let mut list = Vec::with_capacity(count);
        for entry in 0..count {
            let value = u16::from_le_bytes([table[entry * 2], table[entry * 2 + 1]]) as usize;
            list.push(value);
        }
        targets[class] = list;
        position += bytes;
    }
    if position != index_limit {
        return Err(Issue::Malformed {
            field: "block target table",
            detail: format!("ends at +{position:#x}, index table at +{index_limit:#x}"),
        });
    }
    let trailer_bytes = u64::from(at) + BLOCK_HEADER_LEN as u64 + u64::from(payload_size);
    if trailer_bytes > system.len() as u64 {
        return Err(Issue::Bounds {
            field: "block payload",
            at: at as usize,
            len: u64::from(payload_size),
            size: system.len() as u64,
        });
    }
    let trailer = trailer_bytes.saturating_sub(index_limit) as u32;

    let max_slot = targets
        .iter()
        .flat_map(|list| list.iter().copied())
        .max()
        .unwrap_or(0);
    let slots_needed = (max_slot + SLOTS_PER_TRACK).max(track_count * SLOTS_PER_TRACK);
    let slots_needed = (slots_needed + 3) & !3;
    if slots_needed > MAX_TRACKS * SLOTS_PER_TRACK {
        return Err(Issue::Limit {
            field: "block target slots",
            detail: format!("{slots_needed}"),
        });
    }
    let values = slots_needed.checked_mul(frames).ok_or(Issue::Limit {
        field: "block values",
        detail: "overflow".to_string(),
    })?;
    if values > MAX_BLOCK_VALUES {
        return Err(Issue::Limit {
            field: "block values",
            detail: format!("{values} samples"),
        });
    }
    let mut slots = vec![vec![0.0f32; frames]; slots_needed];

    let mut encodings = BTreeSet::new();
    let mut cursor = u64::from(at) + BLOCK_HEADER_LEN as u64;
    let take = |cursor: &mut u64, need: u64, field: &'static str| -> Result<u32> {
        let start = *cursor;
        if start + need > descriptor_end {
            return Err(Issue::Malformed {
                field,
                detail: format!(
                    "descriptor at +{start:#x} needs {need} bytes past +{descriptor_end:#x}"
                ),
            });
        }
        *cursor += need;
        Ok(start as u32)
    };

    for &slot in &targets[0] {
        let at = take(&mut cursor, 12, "class 0 descriptor")?;
        let x = f32_at(system, at as usize, "class 0")?;
        let y = f32_at(system, at as usize + 4, "class 0")?;
        let z = f32_at(system, at as usize + 8, "class 0")?;
        let w = (1.0 - (x * x + y * y + z * z)).max(0.0).sqrt();
        if slot + 3 < slots.len() {
            slots[slot].fill(x);
            slots[slot + 1].fill(y);
            slots[slot + 2].fill(z);
            slots[slot + 3].fill(w);
            encodings.insert(0);
        }
    }
    for &slot in &targets[1] {
        let at = take(&mut cursor, 12, "class 1 descriptor")?;
        if slot + 2 < slots.len() {
            for component in 0..3 {
                let value = f32_at(system, at as usize + component * 4, "class 1")?;
                slots[slot + component].fill(value);
            }
            encodings.insert(1);
        }
    }
    for &slot in &targets[2] {
        let at = take(&mut cursor, 4, "class 2 descriptor")?;
        if slot < slots.len() {
            slots[slot].fill(f32_at(system, at as usize, "class 2")?);
            encodings.insert(2);
        }
    }
    let mut per_frame: Vec<(usize, usize, f32, f32)> = Vec::new();
    let mut frame_bits = 0usize;
    for &slot in &targets[4] {
        let at = take(&mut cursor, 12, "class 4 descriptor")?;
        let count = u32_at(system, at as usize, "class 4 bit count")?;
        if count > MAX_SAMPLE_BITS {
            return Err(Issue::Malformed {
                field: "class 4 bit count",
                detail: format!("{count}"),
            });
        }
        let quantum = f32_at(system, at as usize + 4, "class 4 quantum")?;
        let offset = f32_at(system, at as usize + 8, "class 4 offset")?;
        if !quantum.is_finite() || !offset.is_finite() {
            return Err(Issue::Malformed {
                field: "class 4 quantum",
                detail: "not finite".to_string(),
            });
        }
        frame_bits += count as usize;
        per_frame.push((slot, count as usize, quantum, offset));
        encodings.insert(4);
    }
    if !per_frame.is_empty() && frame_bits != bits_per_frame {
        return Err(Issue::Malformed {
            field: "class 4 bit budget",
            detail: format!("{frame_bits} bits against the header's {bits_per_frame}"),
        });
    }
    let mut indexed: Vec<(usize, usize, Vec<f32>)> = Vec::new();
    let mut index_bits = 0usize;
    for &slot in &targets[5] {
        let head = take(&mut cursor, 20, "class 5 descriptor")?;
        let entry_bits = u32_at(system, head as usize, "class 5 index width")? as usize;
        let value_bits = u32_at(system, head as usize + 4, "class 5 value width")? as usize;
        let table_dwords = u32_at(system, head as usize + 8, "class 5 table words")? as usize;
        if entry_bits > 32 || value_bits == 0 || value_bits > 32 {
            return Err(Issue::Malformed {
                field: "class 5 widths",
                detail: format!("{entry_bits} and {value_bits}"),
            });
        }
        let table_bytes = table_dwords.checked_mul(4).ok_or(Issue::Limit {
            field: "class 5 table",
            detail: "overflows".to_string(),
        })?;
        let table_at = take(&mut cursor, table_bytes as u64, "class 5 table")?;
        let quantum = f32_at(system, head as usize + 12, "class 5 quantum")?;
        let offset = f32_at(system, head as usize + 16, "class 5 offset")?;
        if !quantum.is_finite() || !offset.is_finite() {
            return Err(Issue::Malformed {
                field: "class 5 quantum",
                detail: "not finite".to_string(),
            });
        }
        let table = slice_at(system, table_at, table_bytes as u64, "class 5 table")?;
        let view = Bits { bytes: table };
        let entries = table_dwords * 32 / value_bits;
        let mut values = Vec::with_capacity(entries);
        for entry in 0..entries {
            let value = view
                .read(entry * value_bits, value_bits)
                .ok_or(Issue::Malformed {
                    field: "class 5 table entry",
                    detail: format!("entry {entry}"),
                })?;
            values.push(offset + value as f32 * quantum);
        }
        index_bits += entry_bits;
        indexed.push((slot, entry_bits, values));
        encodings.insert(5);
    }
    let mut curves: Vec<(usize, Vec<f32>)> = Vec::new();
    for &slot in &targets[10] {
        let dwords = u32_at(system, cursor as usize, "class 10 dwords")? as usize;
        let bytes = dwords.checked_mul(4).ok_or(Issue::Limit {
            field: "class 10 channel",
            detail: "overflows".to_string(),
        })?;
        let at = take(&mut cursor, bytes as u64, "class 10 channel")?;
        let raw = slice_at(system, at, bytes as u64, "class 10 channel")?;
        let values = decode_class10(frames, raw, "class 10")?;
        curves.push((slot, values));
        encodings.insert(10);
    }
    for class in [3usize, 6, 9] {
        if class_counts[class] != 0 {
            return Err(Issue::Unsupported {
                field: "block channel class",
                detail: format!("class {class} carries {} channels", class_counts[class]),
            });
        }
    }
    for class in [7usize, 8] {
        if class_counts[class] != 0 {
            encodings.insert(class as u8);
        }
    }
    if cursor != descriptor_end {
        return Err(Issue::Malformed {
            field: "block descriptors",
            detail: format!(
                "ended at +{cursor:#x}, descriptor region ends at +{descriptor_end:#x}"
            ),
        });
    }

    if !per_frame.is_empty() || !indexed.is_empty() {
        let total_bits = bits_per_frame + index_bits;
        let stride_bits = stride * 8;
        if total_bits > stride_bits {
            return Err(Issue::Malformed {
                field: "block frame stride",
                detail: format!("{total_bits} bits per frame in {stride_bits}"),
            });
        }
        let frame_base = descriptor_end as u32;
        let stream = slice_at(system, frame_base, frame_bytes, "block frame stream")?;
        for frame in 0..frames {
            let start = frame * stride;
            let bytes = &stream[start..start + stride];
            let view = Bits { bytes };
            let mut bit = 0usize;
            for (slot, count, quantum, offset) in &per_frame {
                let value = view.read(bit, *count).ok_or(Issue::Malformed {
                    field: "class 4 sample",
                    detail: format!("frame {frame}"),
                })?;
                bit += count;
                if *slot < slots.len() {
                    slots[*slot][frame] = offset + value as f32 * quantum;
                }
            }
            for (slot, count, table) in &indexed {
                let value = view.read(bit, *count).ok_or(Issue::Malformed {
                    field: "class 5 sample",
                    detail: format!("frame {frame}"),
                })? as usize;
                bit += count;
                let entry = table.get(value).copied().ok_or(Issue::Malformed {
                    field: "class 5 index",
                    detail: format!("entry {value} outside a table of {}", table.len()),
                })?;
                if *slot < slots.len() {
                    slots[*slot][frame] = entry;
                }
            }
        }
    }
    for (slot, values) in curves {
        if slot < slots.len() && values.len() == frames {
            slots[slot] = values;
        }
    }

    // Classes 7 and 8 post-process a whole quaternion slot group.
    for &slot in &targets[7] {
        let base = slot & !3;
        let component = slot & 3;
        if base + 3 >= slots.len() {
            continue;
        }
        for (frame, a) in slots[base].clone().into_iter().enumerate().take(frames) {
            let b = slots[base + 1][frame];
            let c = slots[base + 2][frame];
            let omitted = (1.0 - (a * a + b * b + c * c)).max(0.0).sqrt();
            let stored = [a, b, c];
            let mut quaternion = [0.0f32; 4];
            let mut next = 0;
            for (index, value) in quaternion.iter_mut().enumerate() {
                if index == component {
                    *value = omitted;
                } else {
                    *value = stored[next];
                    next += 1;
                }
            }
            let norm = (quaternion[0] * quaternion[0]
                + quaternion[1] * quaternion[1]
                + quaternion[2] * quaternion[2]
                + quaternion[3] * quaternion[3])
                .sqrt();
            if !norm.is_finite() || norm <= 1e-8 {
                return Err(Issue::Malformed {
                    field: "class 7 quaternion",
                    detail: format!("slot {slot} frame {frame} has length {norm}"),
                });
            }
            for component in 0..4 {
                slots[base + component][frame] = quaternion[component] / norm;
            }
        }
    }
    for &slot in &targets[8] {
        let base = slot & !3;
        if base + 3 >= slots.len() {
            continue;
        }
        for (frame, stored) in slots[base].clone().into_iter().enumerate().take(frames) {
            let quaternion = [
                stored,
                slots[base + 1][frame],
                slots[base + 2][frame],
                slots[base + 3][frame],
            ];
            let norm = (quaternion[0] * quaternion[0]
                + quaternion[1] * quaternion[1]
                + quaternion[2] * quaternion[2]
                + quaternion[3] * quaternion[3])
                .sqrt();
            if !norm.is_finite() || norm <= 1e-8 {
                return Err(Issue::Malformed {
                    field: "class 8 quaternion",
                    detail: format!("slot {slot} frame {frame} has length {norm}"),
                });
            }
            for component in 0..4 {
                slots[base + component][frame] = quaternion[component] / norm;
            }
        }
    }

    let report = Block {
        at,
        signature,
        payload_size,
        frame_count: frames as u16,
        frame_stride: stride as u16,
        bits_per_frame: bits_per_frame as u16,
        class_counts,
        trailer_bytes: trailer,
        fast_seek: seek != 0,
        encodings: encodings.into_iter().collect(),
    };
    Ok(DecodedBlock {
        frames,
        slots,
        report,
    })
}

/// Decodes one `crAnimation` record.
///
/// The record is read on demand; nothing is cached. A block that uses an
/// encoding this module does not implement fails the whole animation, because a
/// partial track set could be mistaken for a complete pose.
pub fn read_animation(system: &[u8], at: u32, key: u32) -> Result<Animation> {
    let mut issues = Vec::new();
    let flags = u16_at(system, at as usize + 0x20, "animation flags")?;
    let frame_count = u16_at(system, at as usize + 0x24, "animation frames")?;
    let sequence_frames = u16_at(system, at as usize + 0x26, "animation sequence frames")?;
    let duration = f32_at(system, at as usize + 0x28, "animation duration")?;
    let signature = u32_at(system, at as usize + 0x2C, "animation signature")?;
    let name = match optional_pointer_at(system, at as usize + 0x30, "animation name")? {
        Some(name_at_) => match name_at(system, name_at_, "animation name") {
            Ok(name) => Some(name),
            Err(issue) => {
                issues.push(issue);
                None
            }
        },
        None => None,
    };
    let blocks_at = optional_pointer_at(system, at as usize + 0x50, "animation blocks")?;
    let block_count = u16_at(system, at as usize + 0x58, "animation block count")? as usize;
    let tracks_at = optional_pointer_at(system, at as usize + 0x60, "animation tracks")?;
    let track_count = u16_at(system, at as usize + 0x68, "animation track count")? as usize;
    if frame_count == 0 {
        return Err(Issue::Malformed {
            field: "animation frames",
            detail: "zero".to_string(),
        });
    }
    if !duration.is_finite() || duration <= 0.0 {
        return Err(Issue::Malformed {
            field: "animation duration",
            detail: format!("{duration}"),
        });
    }
    if track_count > MAX_TRACKS {
        return Err(Issue::Limit {
            field: "animation tracks",
            detail: format!("{track_count}"),
        });
    }
    if block_count == 0 || block_count > MAX_BLOCKS {
        return Err(Issue::Limit {
            field: "animation blocks",
            detail: format!("{block_count}"),
        });
    }
    let mut tracks = Vec::with_capacity(track_count);
    if track_count > 0 {
        let tracks_at = tracks_at.ok_or(Issue::Malformed {
            field: "animation tracks",
            detail: format!("{track_count} tracks without an array"),
        })?;
        slice_at(
            system,
            tracks_at,
            (track_count * TRACK_LEN) as u64,
            "animation track array",
        )?;
        for index in 0..track_count {
            let record = tracks_at as usize + index * TRACK_LEN;
            let channel_key = u32_at(system, record + 4, "track channel")?;
            let value_type = u32_at(system, record + 8, "track value type")?;
            tracks.push(Track {
                target: u32_at(system, record, "track target")?,
                channel_key,
                channel: Channel::from_key(channel_key),
                value: ValueType::from_stored(value_type),
            });
        }
    }
    let blocks_at = blocks_at.ok_or(Issue::Malformed {
        field: "animation blocks",
        detail: format!("{block_count} blocks without an array"),
    })?;
    slice_at(
        system,
        blocks_at,
        (block_count * 8) as u64,
        "animation block array",
    )?;
    let mut decoded = Vec::with_capacity(block_count);
    let mut total = 0usize;
    let mut block_values = 0usize;
    for index in 0..block_count {
        let pointer =
            optional_pointer_at(system, blocks_at as usize + index * 8, "animation block")?.ok_or(
                Issue::Malformed {
                    field: "animation block",
                    detail: format!("block {index} is null"),
                },
            )?;
        let block = decode_block(system, pointer, track_count)?;
        total = total.checked_add(block.frames).ok_or(Issue::Limit {
            field: "animation samples",
            detail: "sum overflows".to_string(),
        })?;
        // Every block stays live until the stitch, so the sum has to fit the
        // same budget as the stitched samples rather than the cap per block.
        block_values = block_values
            .checked_add(block.slots.len().saturating_mul(block.frames))
            .ok_or(Issue::Limit {
                field: "animation block values",
                detail: "sum overflows".to_string(),
            })?;
        if block_values > MAX_DECODED_VALUES {
            return Err(Issue::Limit {
                field: "animation block values",
                detail: format!("{block_values}"),
            });
        }
        decoded.push(block);
    }
    // The first frame of every later block repeats the last frame of the block
    // before it, so the stitched count is the sum less one per join.
    let stitched = total.saturating_sub(block_count - 1);
    let timing_consistent = stitched == frame_count as usize;
    if !timing_consistent {
        issues.push(Issue::Malformed {
            field: "animation timing",
            detail: format!("{stitched} stitched samples against the record's {frame_count}"),
        });
    }

    let mut samples = Vec::with_capacity(track_count);
    for (index, track) in tracks.iter().enumerate() {
        let slot = index * SLOTS_PER_TRACK;
        match track.value {
            ValueType::Quaternion => {
                let mut values = Vec::with_capacity(stitched);
                for (block_index, block) in decoded.iter().enumerate() {
                    let start = if block_index == 0 { 0 } else { 1 };
                    for frame in start..block.frames {
                        let mut quaternion = [0.0f32; 4];
                        for (component, value) in quaternion.iter_mut().enumerate() {
                            *value = block
                                .slots
                                .get(slot + component)
                                .map_or(0.0, |values| values[frame]);
                        }
                        values.push(quaternion);
                    }
                }
                samples.push(TrackValues::Quaternion(values));
            }
            ValueType::Vector3 => {
                let mut values = Vec::with_capacity(stitched);
                for (block_index, block) in decoded.iter().enumerate() {
                    let start = if block_index == 0 { 0 } else { 1 };
                    for frame in start..block.frames {
                        let mut vector = [0.0f32; 3];
                        for (component, value) in vector.iter_mut().enumerate() {
                            *value = block
                                .slots
                                .get(slot + component)
                                .map_or(0.0, |values| values[frame]);
                        }
                        values.push(vector);
                    }
                }
                samples.push(TrackValues::Vector3(values));
            }
            ValueType::Float => {
                let mut values = Vec::with_capacity(stitched);
                for (block_index, block) in decoded.iter().enumerate() {
                    let start = if block_index == 0 { 0 } else { 1 };
                    for frame in start..block.frames {
                        values.push(block.slots.get(slot).map_or(0.0, |values| values[frame]));
                    }
                }
                samples.push(TrackValues::Float(values));
            }
            ValueType::Other(value_type) => {
                samples.push(TrackValues::Undecoded { value_type });
            }
        }
    }
    let decoded_values = samples
        .iter()
        .map(|values| match values {
            TrackValues::Quaternion(values) => values.len() * 4,
            TrackValues::Vector3(values) => values.len() * 3,
            TrackValues::Float(values) => values.len(),
            TrackValues::Undecoded { .. } => 0,
        })
        .sum::<usize>();
    if decoded_values > MAX_DECODED_VALUES {
        return Err(Issue::Limit {
            field: "animation decoded values",
            detail: format!("{decoded_values}"),
        });
    }

    Ok(Animation {
        key,
        at,
        name,
        flags,
        frame_count,
        sequence_frames,
        duration,
        signature,
        tracks,
        samples,
        blocks: decoded.into_iter().map(|block| block.report).collect(),
        timing_consistent,
        issues,
    })
}
