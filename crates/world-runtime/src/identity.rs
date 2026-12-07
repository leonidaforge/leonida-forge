//! Whether two texture descriptors describe the same texture.
//!
//! A key that several stores index is only one texture when everything the
//! consumer can observe of the candidates agrees. The world resolver uploads
//! one source level per material, but the descriptor also states the
//! dimensions, the pixel format, the subresource shape and the levels the
//! range holds, and a later mip or LOD reader would see those too. Equal level
//! 0 bytes alone therefore do not make two descriptors interchangeable.
//!
//! The comparison covers what interpretation depends on and skips what it does
//! not: the descriptor index, key, container name, allocation offset and
//! encoded lengths describe where the bytes sit, not what they mean.

use std::sync::atomic::{AtomicBool, Ordering};

use lforge_texture::{PixelFormat, SourceLevel, TextureInfo};

/// The most candidates one key may present before the comparison is refused.
/// Each candidate costs a descriptor pass per level, so the cap bounds work.
pub(crate) const MAX_CANDIDATES: usize = 8;

/// The most descriptor and level bytes one comparison may read, even when the
/// request's own byte limit would allow more.
pub(crate) const MAX_WORK_BYTES: u64 = 256 * 1024 * 1024;

/// The result of comparing the candidate descriptors of one key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Every candidate is the same texture.
    Identical,
    /// A field or a subresource differs.
    Different(&'static str),
    /// A candidate cannot be read, so the pair cannot be proven equal.
    Unreadable(String),
    /// The caller cancelled the load.
    Cancelled,
    /// The comparison would read more than its work limit allows.
    OverBudget,
    /// The key presents more candidates than the cap allows.
    TooMany,
}

impl Verdict {
    /// A short reason for the opt-in diagnostic trace.
    pub(crate) fn reason(&self) -> Option<String> {
        match self {
            Verdict::Identical => None,
            Verdict::Different(what) => Some(format!("the candidates differ in {what}")),
            Verdict::Unreadable(why) => Some(format!("a candidate cannot be read: {why}")),
            Verdict::Cancelled => Some("the load was cancelled".into()),
            Verdict::OverBudget => Some(format!(
                "the comparison would read more than {MAX_WORK_BYTES} bytes"
            )),
            Verdict::TooMany => Some(format!(
                "the key is indexed by more than {MAX_CANDIDATES} descriptors"
            )),
        }
    }
}

/// One level's declared shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LevelShape {
    level: u32,
    width: u32,
    height: u32,
}

/// The descriptor fields that decide how the payload is interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Interpretation {
    width: u32,
    height: u32,
    format: PixelFormat,
    kind: u8,
    array_size: u32,
    levels: Vec<LevelShape>,
}

impl Interpretation {
    fn of(info: &TextureInfo) -> Result<Self, Verdict> {
        if !info.status.is_decodable() {
            return Err(Verdict::Unreadable(
                info.status
                    .reason()
                    .unwrap_or("the descriptor is not decodable")
                    .to_string(),
            ));
        }
        // The stores expose one array layer. Further layers would be part of
        // the texture and cannot be compared, so the pair stays unresolved
        // instead of being called equal on the layer that happens to be
        // readable.
        if info.array_size > 1 {
            return Err(Verdict::Unreadable(format!(
                "the descriptor declares {} array slices and only one is readable",
                info.array_size
            )));
        }
        Ok(Self {
            width: info.width,
            height: info.height,
            format: info.format,
            kind: info.kind,
            array_size: info.array_size,
            levels: info
                .levels
                .iter()
                .map(|level| LevelShape {
                    level: level.level,
                    width: level.width,
                    height: level.height,
                })
                .collect(),
        })
    }

    fn difference(&self, other: &Self) -> Option<&'static str> {
        if self.width != other.width || self.height != other.height {
            return Some("the dimensions");
        }
        if self.format != other.format {
            return Some("the pixel format");
        }
        if self.kind != other.kind {
            return Some("the texture kind");
        }
        if self.array_size != other.array_size {
            return Some("the array size");
        }
        if self.levels != other.levels {
            return Some("the level shapes");
        }
        None
    }
}

/// Compares candidate descriptors, reading levels through `read`.
///
/// `read(candidate, level)` must return the reconstructed source level for that
/// candidate. `work_limit` bounds the sum of descriptor and level bytes read.
pub(crate) fn compare<F>(
    descriptors: &[TextureInfo],
    mut read: F,
    cancel: &AtomicBool,
    work_limit: u64,
) -> Verdict
where
    F: FnMut(usize, u32) -> Result<SourceLevel, String>,
{
    if descriptors.len() < 2 {
        return Verdict::Different("the candidate count");
    }
    if descriptors.len() > MAX_CANDIDATES {
        return Verdict::TooMany;
    }
    let limit = work_limit.min(MAX_WORK_BYTES);
    let mut work = 0u64;
    let mut interpretations = Vec::with_capacity(descriptors.len());
    for descriptor in descriptors {
        match Interpretation::of(descriptor) {
            Ok(interpretation) => interpretations.push(interpretation),
            Err(verdict) => return verdict,
        }
    }
    for interpretation in &interpretations[1..] {
        if let Some(what) = interpretations[0].difference(interpretation) {
            return Verdict::Different(what);
        }
    }
    let shapes = interpretations[0].levels.clone();
    let format = interpretations[0].format;
    for shape in &shapes {
        if cancel.load(Ordering::Relaxed) {
            return Verdict::Cancelled;
        }
        // Every read streams the descriptor, so the descriptor length counts
        // as work even though only the level bytes are kept.
        for descriptor in descriptors {
            work = work.saturating_add(descriptor.encoded_len);
        }
        if work > limit {
            return Verdict::OverBudget;
        }
        let reference = match read(0, shape.level) {
            Ok(level) => level,
            Err(error) => return Verdict::Unreadable(error),
        };
        if !agrees(&reference, shape, format) {
            return Verdict::Unreadable(format!(
                "level {} does not match its descriptor",
                shape.level
            ));
        }
        work = work.saturating_add(reference.data.len() as u64);
        if work > limit {
            return Verdict::OverBudget;
        }
        for candidate in 1..descriptors.len() {
            if cancel.load(Ordering::Relaxed) {
                return Verdict::Cancelled;
            }
            let level = match read(candidate, shape.level) {
                Ok(level) => level,
                Err(error) => return Verdict::Unreadable(error),
            };
            if !agrees(&level, shape, format) {
                return Verdict::Different("a level's shape or format");
            }
            if level.data != reference.data {
                return Verdict::Different("the decoded level bytes");
            }
        }
    }
    Verdict::Identical
}

fn agrees(level: &SourceLevel, shape: &LevelShape, format: PixelFormat) -> bool {
    level.level == shape.level
        && level.width == shape.width
        && level.height == shape.height
        && level.format == format
}

#[cfg(test)]
mod tests {
    use super::*;
    use lforge_texture::{LevelInfo, Status, pixel_format};

    fn info(
        index: u32,
        key: u64,
        format_id: u8,
        size: (u32, u32),
        shapes: &[(u32, u32, u32)],
    ) -> TextureInfo {
        TextureInfo {
            index,
            name: format!("texture {index}"),
            key,
            container: "test",
            width: size.0,
            height: size.1,
            format: pixel_format(format_id),
            flags: 0,
            kind: 2,
            tile_mode: 1,
            array_size: 1,
            mip_field: 0,
            encoded_len: 4_096,
            level0_len: shapes.first().map(|(_, width, _)| u64::from(*width)),
            levels: shapes
                .iter()
                .map(|(level, width, height)| LevelInfo {
                    level: *level,
                    width: *width,
                    height: *height,
                    encoded_len: 16,
                    offset: 0,
                })
                .collect(),
            status: Status::Decodable,
            range_error: None,
            allocation: Some(u64::from(index) * 4_096),
        }
    }

    fn source(shape: (u32, u32, u32), format_id: u8, fill: u8) -> SourceLevel {
        SourceLevel {
            width: shape.1,
            height: shape.2,
            level: shape.0,
            format: pixel_format(format_id),
            data: vec![fill; 16],
            swizzled: true,
        }
    }

    fn shapes() -> Vec<(u32, u32, u32)> {
        vec![(0, 8, 8), (1, 4, 4)]
    }

    fn pair(format_id: u8, size: (u32, u32), shapes: &[(u32, u32, u32)]) -> [TextureInfo; 2] {
        [
            info(3, 0x11, format_id, size, shapes),
            info(9, 0x22, format_id, size, shapes),
        ]
    }

    fn run(
        descriptors: &[TextureInfo],
        cancel: &AtomicBool,
        work_limit: u64,
        read: impl FnMut(usize, u32) -> Result<SourceLevel, String>,
    ) -> Verdict {
        compare(descriptors, read, cancel, work_limit)
    }

    #[test]
    fn identical_descriptors_in_different_stores_agree() {
        let shapes = shapes();
        let candidates = pair(71, (8, 8), &shapes);
        let verdict = run(&candidates, &AtomicBool::new(false), u64::MAX, |_, mip| {
            Ok(source(shapes[mip as usize], 71, mip as u8 + 1))
        });
        assert_eq!(verdict, Verdict::Identical);
    }

    #[test]
    fn a_differing_mip_level_rejects_the_pair() {
        let shapes = shapes();
        let candidates = pair(71, (8, 8), &shapes);
        let verdict = run(
            &candidates,
            &AtomicBool::new(false),
            u64::MAX,
            |candidate, mip| {
                let fill = if candidate == 1 && mip == 1 { 7 } else { 1 };
                Ok(source(shapes[mip as usize], 71, fill))
            },
        );
        assert_eq!(verdict, Verdict::Different("the decoded level bytes"));
    }

    #[test]
    fn equal_bytes_with_another_format_are_rejected() {
        let shapes = shapes();
        let candidates = [
            info(3, 0x11, 71, (8, 8), &shapes),
            info(9, 0x22, 72, (8, 8), &shapes),
        ];
        let verdict = run(&candidates, &AtomicBool::new(false), u64::MAX, |_, mip| {
            Ok(source(shapes[mip as usize], 71, 1))
        });
        assert_eq!(verdict, Verdict::Different("the pixel format"));
    }

    #[test]
    fn equal_bytes_with_another_size_are_rejected() {
        let shapes = shapes();
        let candidates = [
            info(3, 0x11, 71, (8, 8), &shapes),
            info(9, 0x22, 71, (8, 16), &shapes),
        ];
        let verdict = run(&candidates, &AtomicBool::new(false), u64::MAX, |_, mip| {
            Ok(source(shapes[mip as usize], 71, 1))
        });
        assert_eq!(verdict, Verdict::Different("the dimensions"));
    }

    #[test]
    fn a_mip_chain_the_other_candidate_lacks_is_rejected() {
        let long = shapes();
        let short = vec![(0, 8, 8)];
        let candidates = [
            info(3, 0x11, 71, (8, 8), &long),
            info(9, 0x22, 71, (8, 8), &short),
        ];
        let verdict = run(&candidates, &AtomicBool::new(false), u64::MAX, |_, mip| {
            Ok(source(long[mip as usize], 71, 1))
        });
        assert_eq!(verdict, Verdict::Different("the level shapes"));
    }

    #[test]
    fn array_slices_beyond_the_first_keep_the_pair_unresolved() {
        let shapes = shapes();
        let mut candidates = pair(71, (8, 8), &shapes);
        candidates[1].array_size = 2;
        let verdict = run(&candidates, &AtomicBool::new(false), u64::MAX, |_, mip| {
            Ok(source(shapes[mip as usize], 71, 1))
        });
        assert!(matches!(verdict, Verdict::Unreadable(_)));
    }

    #[test]
    fn an_unreadable_mip_keeps_the_pair_unresolved() {
        let shapes = shapes();
        let candidates = pair(71, (8, 8), &shapes);
        let verdict = run(&candidates, &AtomicBool::new(false), u64::MAX, |_, mip| {
            if mip == 1 {
                return Err("the mip range is undecoded".into());
            }
            Ok(source(shapes[0], 71, 1))
        });
        assert_eq!(
            verdict,
            Verdict::Unreadable("the mip range is undecoded".into())
        );
    }

    #[test]
    fn a_level_that_disagrees_with_its_descriptor_is_unreadable() {
        let shapes = shapes();
        let candidates = pair(71, (8, 8), &shapes);
        let verdict = run(&candidates, &AtomicBool::new(false), u64::MAX, |_, _| {
            Ok(SourceLevel {
                width: 16,
                height: 16,
                level: 0,
                format: pixel_format(71),
                data: vec![1; 16],
                swizzled: true,
            })
        });
        assert!(matches!(verdict, Verdict::Unreadable(_)));
    }

    #[test]
    fn too_many_candidates_stay_unresolved() {
        let shapes = shapes();
        let candidates = (0..9)
            .map(|index| info(index, u64::from(index), 71, (8, 8), &shapes))
            .collect::<Vec<_>>();
        let verdict = run(&candidates, &AtomicBool::new(false), u64::MAX, |_, mip| {
            Ok(source(shapes[mip as usize], 71, 1))
        });
        assert_eq!(verdict, Verdict::TooMany);
    }

    #[test]
    fn cancellation_stops_the_comparison() {
        let shapes = shapes();
        let candidates = pair(71, (8, 8), &shapes);
        let verdict = run(&candidates, &AtomicBool::new(true), u64::MAX, |_, mip| {
            Ok(source(shapes[mip as usize], 71, 1))
        });
        assert_eq!(verdict, Verdict::Cancelled);
    }

    #[test]
    fn the_work_limit_stops_the_comparison() {
        let shapes = shapes();
        let candidates = pair(71, (8, 8), &shapes);
        let verdict = run(&candidates, &AtomicBool::new(false), 1_024, |_, mip| {
            Ok(source(shapes[mip as usize], 71, 1))
        });
        assert_eq!(verdict, Verdict::OverBudget);
    }
}
