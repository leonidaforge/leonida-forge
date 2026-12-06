//! Native RAGE texture dictionaries: a system segment with the dictionary
//! grammar and a graphics segment with one allocation per record.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lforge_binary::{Source, read_at};
use lforge_rage9::dictionary;

use super::{
    Codec, Error, Image, LevelInfo, MAX_EDGE, SourceLevel, Status, TextureInfo, pixel_format,
    swizzle,
};

/// Where a dictionary's graphics segment is held.
#[derive(Debug, Clone)]
enum Graphics {
    File(Source),
    Memory(Arc<[u8]>),
}

/// A type-5 RAGE resource whose system segment passes the dictionary grammar.
#[derive(Debug, Clone)]
pub struct DictionaryStore {
    graphics: Graphics,
    graphics_len: u64,
    system_len: u64,
    textures: Vec<TextureInfo>,
}

impl DictionaryStore {
    /// Parses `system_len` bytes of `source` as the system segment and slices
    /// the rest as the graphics segment. No image data is decoded here.
    pub fn open(source: Source, system_len: u64) -> Result<Self, Error> {
        if system_len == 0 || system_len > source.len() {
            return Err(Error::Invalid(format!(
                "the system segment is {system_len} bytes in a {}-byte resource",
                source.len()
            )));
        }
        let system = read_at(&mut source.clone(), 0, system_len as usize)
            .map_err(|err| Error::Invalid(format!("cannot read the system segment: {err}")))?;
        let graphics_len = source.len() - system_len;
        let report = dictionary::parse(&system, graphics_len, &dictionary::Limits::default())
            .map_err(|err| match err {
                dictionary::Error::NotADictionary(step) => Error::NotDictionary(step.describe()),
                dictionary::Error::Invalid(reason) => Error::Invalid(reason),
            })?;
        let graphics = source
            .slice(system_len, graphics_len)
            .map_err(|err| Error::Invalid(format!("cannot slice the graphics segment: {err}")))?;
        let textures = report.records.iter().map(texture_info).collect::<Vec<_>>();
        Ok(Self {
            graphics: Graphics::File(graphics),
            graphics_len,
            system_len,
            textures,
        })
    }

    /// Opens a decoded resource whose bytes are already in memory. The
    /// graphics segment starts at `system_len`.
    pub fn from_bytes(bytes: Vec<u8>, system_len: u64) -> Result<Self, Error> {
        if system_len == 0 || system_len > bytes.len() as u64 {
            return Err(Error::Invalid(format!(
                "the system segment is {system_len} bytes in a {}-byte resource",
                bytes.len()
            )));
        }
        let graphics_len = bytes.len() as u64 - system_len;
        let system = &bytes[..usize::try_from(system_len).map_err(|_| {
            Error::Invalid("the system segment is not addressable on this platform".into())
        })?];
        let report = dictionary::parse(system, graphics_len, &dictionary::Limits::default())
            .map_err(|err| match err {
                dictionary::Error::NotADictionary(step) => Error::NotDictionary(step.describe()),
                dictionary::Error::Invalid(reason) => Error::Invalid(reason),
            })?;
        let textures = report.records.iter().map(texture_info).collect::<Vec<_>>();
        Ok(Self {
            graphics: Graphics::Memory(bytes.into()),
            graphics_len,
            system_len,
            textures,
        })
    }

    /// Every record whose stored name hash is `hash`.
    pub fn find(&self, hash: u32) -> Vec<u32> {
        self.textures
            .iter()
            .filter(|texture| texture.key == u64::from(hash))
            .map(|texture| texture.index)
            .collect()
    }

    pub fn textures(&self) -> &[TextureInfo] {
        &self.textures
    }

    pub fn system_len(&self) -> u64 {
        self.system_len
    }

    pub fn graphics_len(&self) -> u64 {
        self.graphics_len
    }

    /// Reconstructs one stored level. Only layer zero exists for the sampled
    /// dictionaries.
    pub fn level(
        &self,
        index: u32,
        level: u32,
        layer: u32,
        cancel: &AtomicBool,
    ) -> Result<SourceLevel, Error> {
        if layer != 0 {
            return Err(Error::Invalid(format!(
                "texture {index} has no array layer {layer}"
            )));
        }
        let info = self
            .textures
            .get(index as usize)
            .ok_or_else(|| Error::Invalid(format!("texture {index} does not exist")))?;
        if !info.status.is_decodable() {
            return Err(Error::Unsupported(
                info.status
                    .reason()
                    .unwrap_or("the texture cannot be decoded")
                    .to_string(),
            ));
        }
        let level_info = info
            .levels
            .iter()
            .find(|candidate| candidate.level == level)
            .ok_or_else(|| Error::Invalid(format!("texture {index} has no mip level {level}")))?;
        let at = info
            .allocation
            .ok_or_else(|| Error::Invalid(format!("texture {index} has no allocation")))?
            .checked_add(level_info.offset)
            .ok_or_else(|| Error::Invalid("the allocation offset overflows".into()))?;
        let end = at
            .checked_add(level_info.encoded_len)
            .ok_or_else(|| Error::Invalid("the level range overflows".into()))?;
        if end > self.graphics_len {
            return Err(Error::Invalid(format!(
                "level {level} of texture {index} ends at {end:#x}, past the {:#x}-byte graphics segment",
                self.graphics_len
            )));
        }
        let bytes = match &self.graphics {
            Graphics::File(source) => {
                read_at(&mut source.clone(), at, level_info.encoded_len as usize)
                    .map_err(|err| Error::Invalid(format!("cannot read texture {index}: {err}")))?
            }
            Graphics::Memory(bytes) => {
                let start =
                    usize::try_from(self.system_len.saturating_add(at)).unwrap_or(usize::MAX);
                let stop =
                    usize::try_from(self.system_len.saturating_add(end)).unwrap_or(usize::MAX);
                bytes
                    .get(start..stop)
                    .ok_or_else(|| {
                        Error::Invalid(format!(
                            "texture {index} reads {at:#x}..{end:#x}, past the {:#x}-byte graphics segment",
                            self.graphics_len
                        ))
                    })?
                    .to_vec()
            }
        };
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let codec = info
            .format
            .codec
            .ok_or_else(|| Error::Unsupported("the pixel format is not supported".into()))?;
        // A tiled allocation stores a padded 4 KiB tile grid; the renderer
        // and decoder want the unpadded row-major elements.
        let swizzled = info.tile_mode != 0;
        let bytes = if swizzled {
            swizzle::deswizzle(
                swizzle::Swizzle::S4k,
                &bytes,
                level_info.width,
                level_info.height,
                codec,
            )?
        } else {
            bytes
        };
        Ok(SourceLevel {
            width: level_info.width,
            height: level_info.height,
            level,
            format: info.format,
            data: bytes,
            swizzled,
        })
    }

    pub fn decode(
        &self,
        index: u32,
        level: u32,
        layer: u32,
        cancel: &AtomicBool,
    ) -> Result<Image, Error> {
        self.level(index, level, layer, cancel)?.decode()
    }

    pub fn thumbnail(
        &self,
        index: u32,
        max_side: u32,
        cancel: &AtomicBool,
    ) -> Result<Image, Error> {
        Ok(self.decode(index, 0, 0, cancel)?.thumbnail(max_side))
    }
}

fn texture_info(record: &dictionary::Record) -> TextureInfo {
    let format = pixel_format(record.format_id);
    let level0_len = format
        .codec
        .map(|codec| codec.level_len(u32::from(record.width), u32::from(record.height)));
    let extent = record.extent.unwrap_or(0);
    let (status, levels) = classify(record, format, extent, level0_len);
    let name = record
        .name
        .clone()
        .filter(|_| record.name_check == dictionary::NameCheck::Matched)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("Texture {}", record.index));
    TextureInfo {
        index: record.index,
        name,
        key: record
            .name_hash
            .map(u64::from)
            .unwrap_or(u64::from(record.index)),
        container: "RAGE dictionary",
        width: u32::from(record.width),
        height: u32::from(record.height),
        format,
        flags: 0,
        kind: 2,
        tile_mode: record.swizzle,
        array_size: 1,
        mip_field: record.mip_levels.min(255) as u8,
        encoded_len: extent,
        level0_len,
        levels,
        status,
        range_error: None,
        allocation: record.graphics_at.map(u64::from),
    }
}

pub(crate) fn classify(
    record: &dictionary::Record,
    format: super::PixelFormat,
    extent: u64,
    level0_len: Option<u64>,
) -> (Status, Vec<LevelInfo>) {
    let width = u32::from(record.width);
    let height = u32::from(record.height);
    if width == 0 || height == 0 || width > MAX_EDGE || height > MAX_EDGE {
        return (
            Status::Invalid(format!("the record declares {width} x {height}")),
            Vec::new(),
        );
    }
    let Some(codec) = format.codec else {
        return (
            Status::Unsupported(format!(
                "format id {} has no established pixel layout",
                format.id
            )),
            Vec::new(),
        );
    };
    let Some(level0_len) = level0_len else {
        return (
            Status::Invalid("the level size is unknown".into()),
            Vec::new(),
        );
    };
    if record.graphics_at.is_none() {
        return (
            Status::Invalid("the record has no allocation".into()),
            Vec::new(),
        );
    }
    let stored_len = if record.swizzle != 0 {
        swizzle::padded_len(swizzle::Swizzle::S4k, codec, width, height)
    } else {
        level0_len
    };
    if extent < stored_len {
        return (
            Status::Invalid(format!(
                "the allocation holds {extent} bytes, less than level 0's {stored_len}"
            )),
            Vec::new(),
        );
    }
    let levels = stored_levels(
        codec,
        width,
        height,
        extent,
        record.mip_word as u8,
        record.swizzle != 0,
    );
    if levels.is_empty() {
        return (
            Status::Invalid("no mip level fits the allocation".into()),
            Vec::new(),
        );
    }
    (Status::Decodable, levels)
}

/// Exposes level 0 only. The native mip word is kept in
/// [`TextureInfo::mip_field`], but no sampled dictionary establishes whether
/// it is a level count or a maximum index. Treating allocation padding as
/// another level would fabricate data, so additional levels are not exposed
/// until a real multi-level layout is validated.
pub(crate) fn stored_levels(
    codec: Codec,
    width: u32,
    height: u32,
    extent: u64,
    mip_count: u8,
    swizzled: bool,
) -> Vec<LevelInfo> {
    let padded = swizzle::padded_len(swizzle::Swizzle::S4k, codec, width, height);
    let encoded_len = if swizzled {
        padded
    } else {
        codec.level_len(width, height)
    };
    if encoded_len > extent {
        return Vec::new();
    }
    // Levels are stored smallest first, so level 0 ends the allocation when
    // the descriptor declares more than one level.
    let offset = if mip_count > 1 && extent >= padded {
        extent - padded
    } else {
        0
    };
    if offset.saturating_add(encoded_len) > extent {
        return Vec::new();
    }
    vec![LevelInfo {
        level: 0,
        width,
        height,
        encoded_len,
        offset,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_level_zero_is_exposed() {
        let levels = stored_levels(Codec::Bc7, 1024, 512, 524_288, 1, false);
        assert_eq!(levels.len(), 1);
        assert_eq!(levels[0].encoded_len, 524_288);
        assert_eq!(levels[0].offset, 0);
    }

    #[test]
    fn a_roomy_allocation_does_not_add_unvalidated_levels() {
        // The raw mip word is not used here: 40 bytes never become two levels
        // without an established layout. The allocation could hold padding.
        let levels = stored_levels(Codec::Bc1, 8, 8, 40, 1, false);
        assert_eq!(levels.len(), 1);
        assert_eq!(levels[0].encoded_len, 32);
    }

    #[test]
    fn an_allocation_smaller_than_level_zero_exposes_nothing() {
        assert!(stored_levels(Codec::Bc1, 8, 8, 31, 1, false).is_empty());
    }

    #[test]
    fn a_tiled_level_reads_the_padded_allocation() {
        let levels = stored_levels(Codec::Bc7, 1920, 1080, 2_088_960, 1, true);
        assert_eq!(levels.len(), 1);
        assert_eq!(levels[0].encoded_len, 2_088_960);
        assert_eq!(levels[0].offset, 0);
    }

    #[test]
    fn a_tiled_allocation_smaller_than_its_tiles_exposes_nothing() {
        // 2,073,600 is the unpadded size; the tile grid needs 2,088,960.
        assert!(stored_levels(Codec::Bc7, 1920, 1080, 2_073_600, 1, true).is_empty());
    }

    #[test]
    fn a_multi_level_allocation_right_aligns_level_zero() {
        let levels = stored_levels(Codec::Bc7, 1024, 512, 1_572_864, 2, true);
        assert_eq!(levels.len(), 1);
        assert_eq!(levels[0].encoded_len, 524_288);
        assert_eq!(levels[0].offset, 1_048_576);
    }

    #[test]
    fn a_single_level_allocation_is_not_right_aligned() {
        let levels = stored_levels(Codec::Bc7, 1024, 512, 524_288, 1, true);
        assert_eq!(levels[0].offset, 0);
    }
}
