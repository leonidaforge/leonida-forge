use lforge_rage9::odrp::Document;
use lforge_rage9::psin::pso::{Content, Record, Scalar, Value};

use crate::{Bounds, ResourceId};

pub const CBASE_ARCHETYPE_DEF: u32 = 0x82D6_FC83;

/// The five values of `rage__fwArchetypeDef__eAssetType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetType {
    Uninitialized,
    Fragment,
    Drawable,
    DrawableDictionary,
    Assetless,
    Unknown(u8),
}

impl AssetType {
    pub fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Uninitialized,
            1 => Self::Fragment,
            2 => Self::Drawable,
            3 => Self::DrawableDictionary,
            4 => Self::Assetless,
            other => Self::Unknown(other),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Uninitialized => "uninitialized",
            Self::Fragment => "fragment",
            Self::Drawable => "drawable",
            Self::DrawableDictionary => "drawable_dictionary",
            Self::Assetless => "assetless",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// One archetype record decoded from a ZTYP table.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchetypeDefinition {
    pub resource: ResourceId,
    pub name_hash32: u32,
    pub name: Option<String>,
    pub asset_type: AssetType,
    pub bounds: Bounds,
    pub lod_dist: f32,
    pub fragment_asset64: Option<u64>,
    pub drawable_asset64: Option<u64>,
    pub drawable_dictionary64: Option<u64>,
}

/// A resolved archetype; the name is only present when the name table
/// uniquely resolves it.
#[derive(Debug, Clone, PartialEq)]
pub struct Archetype {
    pub resource: ResourceId,
    pub name_hash32: u32,
    pub name: Option<String>,
    pub asset_type: AssetType,
    pub bounds: Bounds,
    pub lod_dist: f32,
    pub asset_hash64: Option<u64>,
    pub dictionary_hash64: Option<u64>,
}

/// Decodes every `CBaseArchetypeDef` record in one ZTYP document.
pub fn decode_archetypes(
    document: &Document,
    resource: ResourceId,
) -> (Vec<ArchetypeDefinition>, Vec<String>) {
    let mut definitions = Vec::new();
    let mut invalid = Vec::new();
    for block in &document.blocks {
        let Content::Records {
            structure, records, ..
        } = &block.content
        else {
            continue;
        };
        if *structure != CBASE_ARCHETYPE_DEF {
            continue;
        }
        for (index, record) in records.iter().enumerate() {
            match parse_archetype(record, &resource) {
                Ok(definition) => definitions.push(definition),
                Err(reason) => invalid.push(format!("archetype {index}: {reason}")),
            }
        }
    }
    (definitions, invalid)
}

fn parse_archetype(record: &Record, resource: &ResourceId) -> Result<ArchetypeDefinition, String> {
    let name_hash32 = hash32(record, 120).ok_or_else(|| "name is missing".to_string())?;
    let asset_type = asset_type(record, 132).ok_or_else(|| "assetType is missing".to_string())?;
    let min = vec3(record, 64).ok_or_else(|| "bbMin is missing".to_string())?;
    let max = vec3(record, 76).ok_or_else(|| "bbMax is missing".to_string())?;
    Ok(ArchetypeDefinition {
        resource: resource.clone(),
        name_hash32,
        name: None,
        asset_type: AssetType::from_u8(asset_type),
        bounds: Bounds { min, max },
        lod_dist: f32(record, 56).unwrap_or(-1.0),
        fragment_asset64: u64_field(record, 40),
        drawable_asset64: u64_field(record, 32),
        drawable_dictionary64: u64_field(record, 24),
    })
}

fn field_at(record: &Record, offset: u32) -> Option<&lforge_rage9::psin::pso::FieldValue> {
    record
        .fields
        .iter()
        .find(|field| field.field.offset == offset)
}

fn scalar(record: &Record, offset: u32) -> Option<&Scalar> {
    match &field_at(record, offset)?.value {
        Value::Scalar(value) => Some(value),
        _ => None,
    }
}

fn f32(record: &Record, offset: u32) -> Option<f32> {
    match scalar(record, offset)? {
        Scalar::F32(value) => Some(*value),
        Scalar::F16(value) => Some(*value),
        _ => None,
    }
}

fn hash32(record: &Record, offset: u32) -> Option<u32> {
    match scalar(record, offset)? {
        Scalar::Hash32(value) => Some(*value),
        Scalar::U32(value) => Some(*value),
        _ => None,
    }
}

fn asset_type(record: &Record, offset: u32) -> Option<u8> {
    match &field_at(record, offset)?.value {
        Value::Scalar(Scalar::U8(value)) => Some(*value),
        Value::Enum(value) => Some(value.value as u8),
        _ => None,
    }
}

fn vec3(record: &Record, offset: u32) -> Option<[f32; 3]> {
    match scalar(record, offset)? {
        Scalar::Vector { values, count } if *count >= 3 => Some([values[0], values[1], values[2]]),
        _ => None,
    }
}

fn u64_field(record: &Record, offset: u32) -> Option<u64> {
    match &field_at(record, offset)?.value {
        Value::Scalar(Scalar::Hash64(value)) | Value::Scalar(Scalar::U64(value)) => Some(*value),
        Value::Opaque { raw, .. } if raw.len() == 8 => {
            Some(u64::from_le_bytes(raw.as_slice().try_into().ok()?))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_asset_type_name_is_stable() {
        let names: Vec<_> = (0..=4)
            .map(|value| AssetType::from_u8(value).name())
            .collect();
        assert_eq!(
            names,
            [
                "uninitialized",
                "fragment",
                "drawable",
                "drawable_dictionary",
                "assetless"
            ]
        );
    }
}
