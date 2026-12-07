use lforge_rage9::odrp::Document;
use lforge_rage9::psin::pso::{ArrayElements, Content, FieldValue, Record, Scalar, Value};

use crate::{Bounds, ResourceId};

pub const CMAP_DATA: u32 = 0xD359_3FA6;
pub const CENTITY_DEF: u32 = 0xCE50_1483;

/// The `CMapData` entity array offset.
pub const ROOT_ENTITIES: u32 = 208;
/// The `CMapData` entity-set array offset.
pub const ROOT_ENTITY_SETS: u32 = 224;
/// The `CMapData` default entity-set array offset.
pub const ROOT_DEFAULT_ENTITY_SETS: u32 = 240;
/// `flags` bit 0. Every map that sets it also stores a content-set name, and
/// no map without it stores one, across the sampled area.
pub const MAP_FLAG_CONTENT_SET: u32 = 1;

/// A placement map's tier, read from the resource name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MapTier {
    Hd,
    Lod,
    Slod,
    Long,
    Other,
}

impl MapTier {
    pub fn name(self) -> &'static str {
        match self {
            Self::Hd => "HD",
            Self::Lod => "LOD",
            Self::Slod => "SLOD",
            Self::Long => "LONG",
            Self::Other => "OTHER",
        }
    }
}

/// One placement map and its source-record accounting.
#[derive(Debug, Clone)]
pub struct SourceMap {
    pub resource: ResourceId,
    pub entry_name: String,
    pub cell: String,
    pub tier: MapTier,
    pub name_hash32: Option<u32>,
    pub bounds: Bounds,
    pub source_entities: usize,
    pub placements: Vec<RawPlacement>,
    pub invalid: Vec<String>,
    pub composition: MapComposition,
}

/// One decoded entity record before archetype or asset resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct RawPlacement {
    pub index: u32,
    pub id: Option<u64>,
    pub position: [f32; 3],
    /// The stored `(x, y, z, w)` quaternion, before conjugation.
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub archetype_hash32: u32,
    pub archetype_hash64: Option<u64>,
    pub parent_index: i16,
    pub parent_instance: i16,
    pub lod_dist: f32,
    pub child_lod_dist: f32,
    pub num_children: u32,
    pub lod_level: u8,
    pub flags: u32,
}

/// One entity set declared by a map. `name` is the stored set-name hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntitySet {
    pub name: Option<u32>,
    pub members: Vec<EntitySetMember>,
    /// Members that name a record of this map's `entities` array.
    pub entity_members: usize,
    /// Members that name a `CEntityDef` record the map stores beside the array
    /// and that decode as a placement.
    pub decoded_records: usize,
    /// Members that name a record of another structure.
    pub foreign_records: usize,
    /// Members whose record exists but does not decode as a `CEntityDef`.
    pub invalid_records: usize,
    /// Members whose reference binds to no record at all.
    pub unresolved_members: usize,
}

/// What one entity-set member reference names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntitySetMember {
    /// Index into the map's entity array.
    Entity(u32),
    /// A `CEntityDef` record the map stores outside its entity array, such as
    /// an instanced prop. The record is named, not resolved to an index.
    Record { block: u32, record: u32 },
    /// The stored reference binds to no record.
    Unresolved,
}

/// The composition fields a `CMapData` root stores beside its entities.
///
/// The fields are raw observations. `content_set` is the stored `setName`
/// hash; [`MapComposition::is_conditional`] is the typed reading used by the
/// resolver. The light-set fields are three unnamed hashes between `parent`
/// and `override`; their grouping is Probable, so they are kept as a triple.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapComposition {
    pub flags: u32,
    pub content_flags: u32,
    pub content_set: Option<u32>,
    pub content_set64: Option<u64>,
    pub override_name: Option<u32>,
    pub parent: Option<u32>,
    pub parent64: Option<u64>,
    pub parents: Vec<u32>,
    pub parents64: Vec<u64>,
    pub light_set: [Option<u32>; 3],
    pub light_set64: [Option<u64>; 3],
    pub entity_sets: Vec<EntitySet>,
    pub default_entity_sets: Vec<u32>,
    pub issues: Vec<String>,
}

impl MapComposition {
    /// Whether the map belongs to a named content set. Both the flag and the
    /// set name are checked so a map with either mark is never presented as
    /// unconditional streamed content.
    pub fn is_conditional(&self) -> bool {
        self.flags & MAP_FLAG_CONTENT_SET != 0 || self.content_set.is_some()
    }

    /// Entity-set members stored outside the entity array.
    pub fn entity_set_record_members(&self) -> usize {
        self.entity_sets
            .iter()
            .flat_map(|set| set.members.iter())
            .filter(|member| matches!(member, EntitySetMember::Record { .. }))
            .count()
    }

    /// Entity-set members that resolve to a placement of the map.
    pub fn entity_set_decoded_members(&self) -> usize {
        self.entity_sets
            .iter()
            .map(|set| set.entity_members + set.decoded_records)
            .sum()
    }

    /// Entity-set members that name no record or a record of another kind.
    pub fn entity_set_unknown_members(&self) -> usize {
        self.entity_sets
            .iter()
            .map(|set| set.foreign_records + set.invalid_records + set.unresolved_members)
            .sum()
    }
}

#[derive(Debug, Clone, Default)]
pub struct SourceMapSummary {
    pub source_entities: usize,
    pub valid_entities: usize,
    pub invalid_entities: usize,
    pub distinct_archetypes: usize,
    pub resolved_names: usize,
    pub chairs: usize,
    pub tables: usize,
    pub unresolved_placements: usize,
}

impl SourceMap {
    pub fn summary(&self, resolved: impl Fn(u32) -> Option<String>) -> SourceMapSummary {
        let mut hashes = std::collections::BTreeSet::new();
        let mut names = std::collections::BTreeSet::new();
        let mut chairs = 0;
        let mut tables = 0;
        for placement in &self.placements {
            hashes.insert(placement.archetype_hash32);
            if let Some(name) = resolved(placement.archetype_hash32) {
                names.insert(placement.archetype_hash32);
                if name == "prop_am_chair_wicker_02c" {
                    chairs += 1;
                }
                if name == "prop_am_table_05b" {
                    tables += 1;
                }
            }
        }
        SourceMapSummary {
            source_entities: self.source_entities,
            valid_entities: self.placements.len(),
            invalid_entities: self.invalid.len(),
            distinct_archetypes: hashes.len(),
            resolved_names: names.len(),
            chairs,
            tables,
            unresolved_placements: self.placements.len()
                - self
                    .placements
                    .iter()
                    .filter(|placement| resolved(placement.archetype_hash32).is_some())
                    .count(),
        }
    }
}

/// Decodes the placement records of one ZMAP document.
pub fn decode_source_map(
    document: &Document,
    resource: ResourceId,
    entry_name: String,
) -> Result<SourceMap, String> {
    let root = root_record(document)?;
    let name_hash32 = hash32(root, 8);
    let (placements, invalid, targets) = placements(document, root)?;
    let composition = composition(document, root, &targets);
    let bounds = map_bounds(root).or_else(|| {
        let mut bounds: Option<Bounds> = None;
        for placement in &placements {
            let point = placement.position;
            let next = Bounds {
                min: point,
                max: point,
            };
            match &mut bounds {
                Some(value) => value.union(next),
                None => bounds = Some(next),
            }
        }
        bounds
    });
    let source_entities =
        array_count(root, ROOT_ENTITIES).unwrap_or(placements.len() + invalid.len());
    Ok(SourceMap {
        resource,
        entry_name: entry_name.clone(),
        cell: cell_name(&entry_name),
        tier: tier_of(&entry_name),
        name_hash32,
        bounds: bounds.unwrap_or(Bounds {
            min: [0.0; 3],
            max: [0.0; 3],
        }),
        source_entities,
        placements,
        invalid,
        composition,
    })
}

fn root_record(document: &Document) -> Result<&Record, String> {
    for root in &document.roots {
        if let Some(block) = document.blocks.iter().find(|block| block.index == *root)
            && let Content::Records { records, .. } = &block.content
            && let Some(record) = records.first()
        {
            return Ok(record);
        }
    }
    for block in &document.blocks {
        if let Content::Records {
            structure, records, ..
        } = &block.content
            && *structure == CMAP_DATA
            && let Some(record) = records.first()
        {
            return Ok(record);
        }
    }
    Err("the document holds no CMapData record".to_string())
}

fn placements(document: &Document, root: &Record) -> Result<Placements, String> {
    let field =
        field_at(root, ROOT_ENTITIES).ok_or_else(|| "the map has no entities field".to_string())?;
    let array = match &field.value {
        Value::Array(array) => array,
        other => {
            return Err(format!(
                "the entities field is {}, not an array",
                other.kind()
            ));
        }
    };
    let elements = array
        .elements
        .as_ref()
        .map_err(|fault| format!("the entities array did not decode: {}", fault.category()))?;
    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    let mut targets = Vec::new();
    match elements {
        ArrayElements::Records { records } => {
            for (index, record) in records.iter().enumerate() {
                match parse_entity(record, index as u32) {
                    Ok(placement) => {
                        valid.push(placement);
                        targets.push(EntityTarget::Offset(record.offset));
                    }
                    Err(reason) => invalid.push(format!("entity {index}: {reason}")),
                }
            }
        }
        ArrayElements::Structure { links, .. } => {
            for (index, link) in links.iter().enumerate() {
                let Some(record) = record_at(document, link.target.block, link.target.record)
                else {
                    invalid.push(format!("entity {index}: target record is missing"));
                    continue;
                };
                match parse_entity(record, index as u32) {
                    Ok(placement) => {
                        valid.push(placement);
                        targets.push(EntityTarget::Record {
                            block: link.target.block,
                            record: link.target.record,
                        });
                    }
                    Err(reason) => invalid.push(format!("entity {index}: {reason}")),
                }
            }
        }
        ArrayElements::Reference { links } => {
            for (index, reference) in links.iter().enumerate() {
                let Some(target) = reference.target else {
                    invalid.push(format!("entity {index}: reference does not bind"));
                    continue;
                };
                let Some(record) = record_at(document, target.block, target.record) else {
                    invalid.push(format!("entity {index}: target record is missing"));
                    continue;
                };
                match parse_entity(record, index as u32) {
                    Ok(placement) => {
                        valid.push(placement);
                        targets.push(EntityTarget::Record {
                            block: target.block,
                            record: target.record,
                        });
                    }
                    Err(reason) => invalid.push(format!("entity {index}: {reason}")),
                }
            }
        }
        other => {
            return Err(format!(
                "the entities array holds {} elements, not entity records",
                other.kind()
            ));
        }
    }
    Ok((valid, invalid, targets))
}

/// How one entity record was stored, so entity-set members can name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntityTarget {
    Record { block: u32, record: u32 },
    Offset(u32),
}

type Placements = (Vec<RawPlacement>, Vec<String>, Vec<EntityTarget>);

fn composition(document: &Document, root: &Record, targets: &[EntityTarget]) -> MapComposition {
    let mut composition = MapComposition {
        flags: u32_field(root, 128).unwrap_or(0),
        content_flags: u32_field(root, 132).unwrap_or(0),
        content_set: nonzero32(root, 124),
        content_set64: nonzero64(root, 72),
        override_name: nonzero32(root, 120),
        parent: nonzero32(root, 104),
        parent64: nonzero64(root, 40),
        parents: array_hash32(root, 88),
        parents64: array_hash64(root, 24),
        light_set: [
            nonzero32(root, 108),
            nonzero32(root, 112),
            nonzero32(root, 116),
        ],
        light_set64: [
            nonzero64(root, 48),
            nonzero64(root, 56),
            nonzero64(root, 64),
        ],
        default_entity_sets: array_hash32(root, ROOT_DEFAULT_ENTITY_SETS),
        ..MapComposition::default()
    };
    match field_at(root, ROOT_ENTITY_SETS).map(|field| &field.value) {
        Some(Value::Array(array)) => match &array.elements {
            Ok(ArrayElements::Structure { links, .. }) => {
                for link in links {
                    let Some(record) = record_at(document, link.target.block, link.target.record)
                    else {
                        composition
                            .issues
                            .push(format!("entity set {} names no record", link.index));
                        continue;
                    };
                    composition.entity_sets.push(parse_entity_set(
                        document,
                        record,
                        targets,
                        &mut composition.issues,
                    ));
                }
            }
            Ok(ArrayElements::Records { records }) => {
                for record in records {
                    composition.entity_sets.push(parse_entity_set(
                        document,
                        record,
                        targets,
                        &mut composition.issues,
                    ));
                }
            }
            Ok(ArrayElements::Empty { .. }) => {}
            Ok(other) => composition.issues.push(format!(
                "the entitySets array holds {} elements",
                other.kind()
            )),
            Err(fault) => composition.issues.push(format!(
                "the entitySets array did not decode: {}",
                fault.category()
            )),
        },
        Some(other) => composition.issues.push(format!(
            "the entitySets field is {}, not an array",
            other.kind()
        )),
        None => composition
            .issues
            .push("the map has no entitySets field".to_string()),
    }
    composition
}

fn parse_entity_set(
    document: &Document,
    record: &Record,
    targets: &[EntityTarget],
    issues: &mut Vec<String>,
) -> EntitySet {
    let name = hash32(record, 0).filter(|value| *value != 0);
    let mut set = EntitySet {
        name,
        members: Vec::new(),
        entity_members: 0,
        decoded_records: 0,
        foreign_records: 0,
        invalid_records: 0,
        unresolved_members: 0,
    };
    let Some(field) = field_at(record, 8) else {
        issues.push("an entity set has no member array".to_string());
        return set;
    };
    let mut member_targets = Vec::new();
    match &field.value {
        Value::Array(array) => match &array.elements {
            Ok(ArrayElements::Reference { links }) => {
                for link in links {
                    member_targets.push(link.target);
                }
            }
            Ok(ArrayElements::Structure { links, .. }) => {
                for link in links {
                    member_targets.push(Some(link.target));
                }
            }
            Ok(ArrayElements::Empty { .. }) => {}
            Ok(other) => issues.push(format!(
                "an entity-set member array holds {} elements",
                other.kind()
            )),
            Err(fault) => issues.push(format!(
                "an entity-set member array did not decode: {}",
                fault.category()
            )),
        },
        other => issues.push(format!(
            "an entity-set member field is {}, not an array",
            other.kind()
        )),
    }
    for target in member_targets {
        let Some(target) = target else {
            set.members.push(EntitySetMember::Unresolved);
            set.unresolved_members += 1;
            continue;
        };
        match member(targets, target) {
            EntitySetMember::Entity(index) => {
                set.members.push(EntitySetMember::Entity(index));
                set.entity_members += 1;
            }
            EntitySetMember::Record { block, record } => {
                match record_at(document, block, record) {
                    Some(member_record) if member_record.structure == CENTITY_DEF => {
                        if parse_entity(member_record, 0).is_ok() {
                            set.decoded_records += 1;
                        } else {
                            set.invalid_records += 1;
                        }
                    }
                    Some(_) => set.foreign_records += 1,
                    None => set.unresolved_members += 1,
                }
                set.members.push(EntitySetMember::Record { block, record });
            }
            EntitySetMember::Unresolved => {
                set.members.push(EntitySetMember::Unresolved);
                set.unresolved_members += 1;
            }
        }
    }
    set
}

fn member(targets: &[EntityTarget], target: lforge_rage9::psin::pso::Target) -> EntitySetMember {
    match targets.iter().position(|candidate| match candidate {
        EntityTarget::Record { block, record } => {
            *block == target.block && *record == target.record
        }
        EntityTarget::Offset(offset) => *offset == target.offset,
    }) {
        Some(index) => EntitySetMember::Entity(index as u32),
        None => EntitySetMember::Record {
            block: target.block,
            record: target.record,
        },
    }
}

fn nonzero32(record: &Record, offset: u32) -> Option<u32> {
    hash32(record, offset).filter(|value| *value != 0)
}

fn nonzero64(record: &Record, offset: u32) -> Option<u64> {
    u64_field(record, offset).filter(|value| *value != 0)
}

fn array_hash32(record: &Record, offset: u32) -> Vec<u32> {
    match field_at(record, offset).map(|field| &field.value) {
        Some(Value::Array(array)) => match &array.elements {
            Ok(ArrayElements::Hash32 { values }) => values.clone(),
            Ok(ArrayElements::Enum32 { values, .. }) => values.clone(),
            Ok(ArrayElements::Scalars { values, .. }) => values
                .iter()
                .filter_map(|value| match value {
                    Scalar::Hash32(value) | Scalar::U32(value) => Some(*value),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn array_hash64(record: &Record, offset: u32) -> Vec<u64> {
    match field_at(record, offset).map(|field| &field.value) {
        Some(Value::Array(array)) => match &array.elements {
            Ok(ArrayElements::Kept {
                width: 8, bytes, ..
            }) => bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|chunk| u64::from_le_bytes(*chunk))
                .collect(),
            Ok(ArrayElements::Scalars { values, .. }) => values
                .iter()
                .filter_map(|value| match value {
                    Scalar::Hash64(value) | Scalar::U64(value) => Some(*value),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn parse_entity(record: &Record, index: u32) -> Result<RawPlacement, String> {
    let position = vec3(record, 56).ok_or_else(|| "position is missing".to_string())?;
    let rotation = vec4(record, 16).ok_or_else(|| "rotation is missing".to_string())?;
    let scale_xy = f32(record, 84).ok_or_else(|| "scaleXY is missing".to_string())?;
    let scale_z = f32(record, 88).ok_or_else(|| "scaleZ is missing".to_string())?;
    let archetype_hash32 =
        hash32(record, 68).ok_or_else(|| "archetypeName is missing".to_string())?;
    Ok(RawPlacement {
        index,
        id: u64_field(record, 8),
        position,
        rotation,
        scale: [scale_xy, scale_xy, scale_z],
        archetype_hash32,
        archetype_hash64: u64_field(record, 32),
        parent_index: i16_field(record, 92).unwrap_or(-1),
        parent_instance: i16_field(record, 94).unwrap_or(-1),
        lod_dist: f32(record, 96).unwrap_or(-1.0),
        child_lod_dist: f32(record, 100).unwrap_or(-1.0),
        num_children: u32_field(record, 104).unwrap_or(0),
        lod_level: u8_field(record, 126).unwrap_or(0),
        flags: u32_field(record, 72).unwrap_or(0),
    })
}

fn record_at(document: &Document, block_index: u32, record_index: u32) -> Option<&Record> {
    let block = document
        .blocks
        .iter()
        .find(|block| block.index == block_index)?;
    match &block.content {
        Content::Records { records, .. } => records.get(record_index as usize),
        _ => None,
    }
}

fn array_count(record: &Record, offset: u32) -> Option<usize> {
    match &field_at(record, offset)?.value {
        Value::Array(array) => Some(array.span.count as usize),
        _ => None,
    }
}

fn field_at(record: &Record, offset: u32) -> Option<&FieldValue> {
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

fn u32_field(record: &Record, offset: u32) -> Option<u32> {
    match scalar(record, offset)? {
        Scalar::U32(value) => Some(*value),
        Scalar::I32(value) => Some(*value as u32),
        Scalar::Hash32(value) => Some(*value),
        _ => None,
    }
}

fn i16_field(record: &Record, offset: u32) -> Option<i16> {
    match scalar(record, offset)? {
        Scalar::I16(value) => Some(*value),
        Scalar::U16(value) => Some(*value as i16),
        _ => None,
    }
}

fn u8_field(record: &Record, offset: u32) -> Option<u8> {
    match &field_at(record, offset)?.value {
        Value::Scalar(Scalar::U8(value)) => Some(*value),
        Value::Scalar(Scalar::I8(value)) => Some(*value as u8),
        Value::Enum(value) => Some(value.value as u8),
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

fn u64_field(record: &Record, offset: u32) -> Option<u64> {
    match &field_at(record, offset)?.value {
        Value::Scalar(Scalar::Hash64(value)) | Value::Scalar(Scalar::U64(value)) => Some(*value),
        Value::Opaque { raw, .. } if raw.len() == 8 => {
            Some(u64::from_le_bytes(raw.as_slice().try_into().ok()?))
        }
        _ => None,
    }
}

fn vec3(record: &Record, offset: u32) -> Option<[f32; 3]> {
    match scalar(record, offset)? {
        Scalar::Vector { values, count } if *count >= 3 => Some([values[0], values[1], values[2]]),
        _ => None,
    }
}

fn vec4(record: &Record, offset: u32) -> Option<[f32; 4]> {
    match scalar(record, offset)? {
        Scalar::Vector { values, count } if *count == 4 => Some(*values),
        _ => None,
    }
}

fn map_bounds(root: &Record) -> Option<Bounds> {
    let min = vec4(root, 144).or_else(|| vec4(root, 176))?;
    let max = vec4(root, 160).or_else(|| vec4(root, 192))?;
    Some(Bounds {
        min: [min[0], min[1], min[2]],
        max: [max[0], max[1], max[2]],
    })
}

/// The cell stem (`n03_e04`) found in a resource or archive name.
pub fn cell_name(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut index = 0;
    while index + 6 < bytes.len() {
        let window = &bytes[index..];
        if window[0] == b'n'
            && window[1].is_ascii_digit()
            && window[2].is_ascii_digit()
            && window[3] == b'_'
            && (window[4] == b'e' || window[4] == b'w')
            && window[5].is_ascii_digit()
            && window[6].is_ascii_digit()
        {
            return String::from_utf8_lossy(&window[..7]).into_owned();
        }
        index += 1;
    }
    name.rsplit(['/', '!', '\\'])
        .next()
        .unwrap_or(name)
        .trim_end_matches(".rpf")
        .to_string()
}

pub fn tier_of(name: &str) -> MapTier {
    let lower = name.to_ascii_lowercase();
    if lower.contains("_slod") {
        MapTier::Slod
    } else if lower.contains("_lod") {
        MapTier::Lod
    } else if lower.contains("_hd") {
        MapTier::Hd
    } else if lower.contains("_long") {
        MapTier::Long
    } else {
        MapTier::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_and_tier_are_read_from_names() {
        assert_eq!(cell_name("n03_e04_014_hd"), "n03_e04");
        assert_eq!(cell_name("levels/.../n05_w09_001_hd.zdr"), "n05_w09");
        assert_eq!(tier_of("n03_e04_014_hd"), MapTier::Hd);
        assert_eq!(tier_of("n03_e04_lod_1_450_450"), MapTier::Lod);
        assert_eq!(tier_of("n03_e04_slod1_2_1000_1000"), MapTier::Slod);
        assert_eq!(tier_of("lo_spl_ip_slod_near_0"), MapTier::Slod);
    }
}
