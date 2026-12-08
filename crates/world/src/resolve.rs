use std::cell::Cell;
use std::collections::HashMap;
use std::sync::OnceLock;

use lforge_rage9::rpf::names::{Builtin, Key, joaat};

use crate::archetype::{Archetype, ArchetypeDefinition, AssetType};
use crate::identity::ResourceId;
use crate::{Resolution, UnresolvedReason, UnsupportedReason};

/// One candidate observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub resource: Option<ResourceId>,
    pub name: Option<String>,
}

impl Candidate {
    pub fn of(resource: &ResourceId, name: Option<&str>) -> Self {
        Self {
            resource: Some(resource.clone()),
            name: name.map(str::to_string),
        }
    }
}

/// One entry that can satisfy an asset reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetEntry {
    pub resource: ResourceId,
    pub name: Option<String>,
    pub type_id: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
    Fragment,
    Drawable,
    DrawableDictionary,
}

impl AssetKind {
    pub fn expected_type(self) -> u8 {
        match self {
            Self::Fragment => 3,
            Self::Drawable => 2,
            Self::DrawableDictionary => 4,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Fragment => "fragment",
            Self::Drawable => "drawable",
            Self::DrawableDictionary => "drawable_dictionary",
        }
    }
}

/// A resolved asset reference. For a drawable dictionary the reference names
/// the dictionary resource and carries the key of the member to select.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReference {
    pub kind: AssetKind,
    pub hash64: u64,
    pub resource: ResourceId,
    pub name: Option<String>,
    /// The dictionary key table entry that selects the member.
    ///
    /// A dictionary placement's archetype names one member: the archetype's own
    /// 32-bit name hash is the key the dictionary stores for it. The key is not
    /// a position, so it stays meaningful when the dictionary orders its
    /// members differently, and it is not an archive row hash.
    pub dictionary_member_key: Option<u32>,
}

/// Resolves metadata names through the existing built-in indexed table.
///
/// The index already exists for archive-name resolution; querying it directly
/// avoids building the much larger schema catalog on every probe. Local
/// `.names.txt` candidates are not overlaid.
pub struct NameIndex;

impl NameIndex {
    pub fn builtin() -> Self {
        builtin_names();
        Self
    }

    pub fn resolve(&self, hash: u32) -> Resolution<String> {
        let mut names: Vec<String> = builtin_names()
            .get(&hash)
            .into_iter()
            .flatten()
            .map(|name| (*name).to_string())
            .collect();
        names.sort();
        names.dedup();
        match names.as_slice() {
            [] => Resolution::Unresolved(UnresolvedReason::NameUnresolved),
            [name] => Resolution::Resolved(name.clone()),
            many => Resolution::Ambiguous(
                many.iter()
                    .map(|name| Candidate {
                        resource: None,
                        name: Some(name.clone()),
                    })
                    .collect(),
            ),
        }
    }
}

fn builtin_names() -> &'static HashMap<u32, Vec<&'static str>> {
    static NAMES: OnceLock<HashMap<u32, Vec<&'static str>>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let table = Builtin::shared().table();
        let mut names: HashMap<u32, Vec<&'static str>> = HashMap::new();
        for entry in table.entries() {
            let computed = joaat(entry.name.as_bytes());
            names.entry(computed).or_default().push(entry.name.as_ref());
            if let Some(Key::Key32(value)) | Some(Key::Metadata32(value)) = entry.declared
                && value != computed
            {
                names.entry(value).or_default().push(entry.name.as_ref());
            }
        }
        names
    })
}

/// An index of every asset entry seen during bounded discovery.
#[derive(Debug, Default)]
pub struct AssetIndex {
    entries: Vec<AssetEntry>,
    by64: HashMap<u64, Vec<usize>>,
    by32: HashMap<u32, Vec<usize>>,
    seen: HashMap<String, usize>,
    duplicate_observations: usize,
}

impl AssetIndex {
    pub fn insert(&mut self, entry: AssetEntry) {
        let identity = entry.resource.identity();
        if let Some(&index) = self.seen.get(&identity) {
            if self.entries[index].name == entry.name
                && self.entries[index].type_id == entry.type_id
            {
                self.duplicate_observations += 1;
            }
            return;
        }
        let index = self.entries.len();
        if let Some(key) = entry.resource.key64 {
            self.by64.entry(key).or_default().push(index);
        }
        if let Some(key) = entry.resource.key32 {
            self.by32.entry(key).or_default().push(index);
        }
        self.seen.insert(identity, index);
        self.entries.push(entry);
    }

    pub fn duplicates(&self) -> usize {
        self.duplicate_observations
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn resolve(&self, kind: AssetKind, hash64: u64) -> Resolution<AssetReference> {
        let indices: Vec<usize> = self
            .by64
            .get(&hash64)
            .into_iter()
            .flatten()
            .copied()
            .filter(|index| self.entries[*index].type_id == Some(kind.expected_type()))
            .collect();
        match indices.as_slice() {
            [] => Resolution::Unresolved(UnresolvedReason::NoAsset),
            [only] => {
                let entry = &self.entries[*only];
                Resolution::Resolved(AssetReference {
                    kind,
                    hash64,
                    resource: entry.resource.clone(),
                    name: entry.name.clone(),
                    dictionary_member_key: None,
                })
            }
            many => {
                let first = &self.entries[many[0]];
                let same = many.iter().all(|index| {
                    let entry = &self.entries[*index];
                    entry.name == first.name && entry.type_id == first.type_id
                });
                if same {
                    let chosen = many
                        .iter()
                        .map(|index| &self.entries[*index])
                        .min_by(|left, right| {
                            left.resource.identity().cmp(&right.resource.identity())
                        })
                        .expect("at least one asset");
                    Resolution::Resolved(AssetReference {
                        kind,
                        hash64,
                        resource: chosen.resource.clone(),
                        name: chosen.name.clone(),
                        dictionary_member_key: None,
                    })
                } else {
                    Resolution::Ambiguous(
                        many.iter()
                            .map(|index| {
                                let entry = &self.entries[*index];
                                Candidate::of(&entry.resource, entry.name.as_deref())
                            })
                            .collect(),
                    )
                }
            }
        }
    }
}

/// An index of every archetype definition seen during bounded discovery.
#[derive(Debug, Default)]
pub struct ArchetypeIndex {
    definitions: Vec<ArchetypeDefinition>,
    by_hash: HashMap<u32, Vec<usize>>,
    duplicate_observations: Cell<usize>,
}

impl ArchetypeIndex {
    pub fn insert(&mut self, definition: ArchetypeDefinition) {
        let index = self.definitions.len();
        self.by_hash
            .entry(definition.name_hash32)
            .or_default()
            .push(index);
        self.definitions.push(definition);
    }

    pub fn duplicates(&self) -> usize {
        self.duplicate_observations.get()
    }

    pub fn resolve(&self, hash: u32) -> Resolution<Archetype> {
        let indices = match self.by_hash.get(&hash) {
            Some(indices) => indices.clone(),
            None => return Resolution::Unresolved(UnresolvedReason::NoArchetype),
        };
        match indices.as_slice() {
            [only] => Resolution::Resolved(to_archetype(self.definitions[*only].clone())),
            many => {
                let first = &self.definitions[many[0]];
                let same = many
                    .iter()
                    .all(|index| semantic_eq(first, &self.definitions[*index]));
                if same {
                    self.duplicate_observations
                        .set(self.duplicate_observations.get() + many.len() - 1);
                    let chosen = many
                        .iter()
                        .map(|index| &self.definitions[*index])
                        .min_by(|left, right| {
                            left.resource.identity().cmp(&right.resource.identity())
                        })
                        .expect("at least one archetype");
                    Resolution::Resolved(to_archetype(chosen.clone()))
                } else {
                    Resolution::Ambiguous(
                        many.iter()
                            .map(|index| {
                                let definition = &self.definitions[*index];
                                Candidate::of(&definition.resource, None)
                            })
                            .collect(),
                    )
                }
            }
        }
    }
}

fn to_archetype(definition: ArchetypeDefinition) -> Archetype {
    let asset_hash64 = match definition.asset_type {
        AssetType::Fragment => definition.fragment_asset64,
        AssetType::Drawable => definition.drawable_asset64,
        AssetType::DrawableDictionary => definition.drawable_dictionary64,
        _ => None,
    };
    Archetype {
        resource: definition.resource,
        name_hash32: definition.name_hash32,
        name: definition.name,
        asset_type: definition.asset_type,
        bounds: definition.bounds,
        lod_dist: definition.lod_dist,
        asset_hash64,
        dictionary_hash64: definition.drawable_dictionary64,
    }
}

fn semantic_eq(left: &ArchetypeDefinition, right: &ArchetypeDefinition) -> bool {
    left.asset_type == right.asset_type
        && left.bounds.min.map(f32::to_bits) == right.bounds.min.map(f32::to_bits)
        && left.bounds.max.map(f32::to_bits) == right.bounds.max.map(f32::to_bits)
        && left.fragment_asset64 == right.fragment_asset64
        && left.drawable_asset64 == right.drawable_asset64
        && left.drawable_dictionary64 == right.drawable_dictionary64
}

/// Resolves the asset named by an archetype.
///
/// A dictionary-backed archetype resolves to its dictionary resource plus the
/// member key the archetype name implies, so the caller can select one member
/// instead of treating the dictionary as one drawable.
pub fn resolve_asset(archetype: &Archetype, assets: &AssetIndex) -> Resolution<AssetReference> {
    let kind = match archetype.asset_type {
        AssetType::Fragment => AssetKind::Fragment,
        AssetType::Drawable => AssetKind::Drawable,
        AssetType::DrawableDictionary => AssetKind::DrawableDictionary,
        AssetType::Assetless => return Resolution::Unsupported(UnsupportedReason::AssetType(4)),
        AssetType::Uninitialized => return Resolution::Unresolved(UnresolvedReason::NoAsset),
        AssetType::Unknown(value) => {
            return Resolution::Unsupported(UnsupportedReason::AssetType(value));
        }
    };
    let Some(hash64) = archetype.asset_hash64.filter(|value| *value != 0) else {
        return Resolution::Unresolved(UnresolvedReason::NoAsset);
    };
    match assets.resolve(kind, hash64) {
        Resolution::Resolved(mut asset) => {
            if kind == AssetKind::DrawableDictionary {
                asset.dictionary_member_key = Some(archetype.name_hash32);
            }
            Resolution::Resolved(asset)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bounds;
    use lforge_core::resource::{EntryId, ResourcePath};
    use lforge_rage9::rpf::names::Key;

    fn resource(name: &str, key64: Option<u64>, type_id: u8) -> ResourceId {
        ResourceId {
            path: ResourcePath::root("levels.rpf").push(EntryId::new(
                key64.map(Key::Hash64),
                Some(type_id),
                Some(name.to_string()),
            )),
            row: 0,
            key32: None,
            key64,
            type_id: Some(type_id),
        }
    }

    fn asset(name: &str, key64: u64, type_id: u8) -> AssetEntry {
        AssetEntry {
            resource: resource(name, Some(key64), type_id),
            name: Some(name.to_string()),
            type_id: Some(type_id),
        }
    }

    fn asset_in(archive: &str, name: &str, key64: u64, type_id: u8) -> AssetEntry {
        let path = ResourcePath::root("levels.rpf")
            .push(EntryId::new(
                Some(Key::Hash64(0x9000 + u64::from(archive.as_bytes()[0]))),
                Some(0),
                Some(archive.to_string()),
            ))
            .push(EntryId::new(
                Some(Key::Hash64(key64)),
                Some(type_id),
                Some(name.to_string()),
            ));
        AssetEntry {
            resource: ResourceId {
                path,
                row: 0,
                key32: None,
                key64: Some(key64),
                type_id: Some(type_id),
            },
            name: Some(name.to_string()),
            type_id: Some(type_id),
        }
    }

    fn definition(
        name: &str,
        resource_key: u64,
        hash32: u32,
        asset64: u64,
        bounds: [f32; 6],
    ) -> ArchetypeDefinition {
        ArchetypeDefinition {
            resource: resource(name, Some(resource_key), 74),
            name_hash32: hash32,
            name: None,
            asset_type: AssetType::Fragment,
            bounds: Bounds {
                min: [bounds[0], bounds[1], bounds[2]],
                max: [bounds[3], bounds[4], bounds[5]],
            },
            lod_dist: 60.0,
            fragment_asset64: Some(asset64),
            drawable_asset64: None,
            drawable_dictionary64: None,
        }
    }

    #[test]
    fn duplicate_asset_observations_are_not_ambiguous() {
        let mut index = AssetIndex::default();
        let entry = asset("prop.zft", 0x1234, 3);
        index.insert(entry.clone());
        index.insert(entry);
        assert_eq!(index.duplicates(), 1);
        assert_eq!(index.len(), 1);
        assert!(index.resolve(AssetKind::Fragment, 0x1234).is_resolved());
    }

    #[test]
    fn colliding_keys_in_different_type_namespaces_do_not_cross_match() {
        let mut index = AssetIndex::default();
        index.insert(asset("fragment.zft", 0x1234, 3));
        index.insert(asset("drawable.zdr", 0x1234, 2));
        let fragment = index.resolve(AssetKind::Fragment, 0x1234);
        let drawable = index.resolve(AssetKind::Drawable, 0x1234);
        assert_eq!(
            fragment.as_resolved().map(|value| value.name.as_deref()),
            Some(Some("fragment.zft"))
        );
        assert_eq!(
            drawable.as_resolved().map(|value| value.name.as_deref()),
            Some(Some("drawable.zdr"))
        );
    }

    #[test]
    fn conflicting_asset_candidates_stay_ambiguous() {
        let mut index = AssetIndex::default();
        index.insert(asset_in("a.rpf", "a.zft", 0x1234, 3));
        index.insert(asset_in("b.rpf", "b.zft", 0x1234, 3));
        let result = index.resolve(AssetKind::Fragment, 0x1234);
        assert!(matches!(result, Resolution::Ambiguous(candidates) if candidates.len() == 2));
    }

    #[test]
    fn semantically_equal_duplicate_archetypes_choose_identity_order() {
        let mut index = ArchetypeIndex::default();
        let bounds = [0.0, 0.0, 0.0, 1.0, 1.0, 1.0];
        index.insert(definition("z.ztyp", 0x20, 0x55, 0xABC, bounds));
        index.insert(definition("a.ztyp", 0x10, 0x55, 0xABC, bounds));
        let result = index.resolve(0x55);
        assert_eq!(
            result.as_resolved().map(|value| value.resource.display()),
            Some("levels.rpf!a.ztyp".to_string())
        );
        assert_eq!(index.duplicates(), 1);
    }

    #[test]
    fn conflicting_archetypes_stay_ambiguous() {
        let mut index = ArchetypeIndex::default();
        index.insert(definition(
            "a.ztyp",
            0x10,
            0x55,
            0xABC,
            [0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
        ));
        index.insert(definition(
            "b.ztyp",
            0x20,
            0x55,
            0xABC,
            [0.0, 0.0, 0.0, 2.0, 2.0, 2.0],
        ));
        let result = index.resolve(0x55);
        assert!(matches!(result, Resolution::Ambiguous(candidates) if candidates.len() == 2));
    }

    fn dictionary_archetype(name_hash32: u32, dictionary64: u64) -> Archetype {
        let mut archetype = to_archetype(definition(
            "a.ztyp",
            0x10,
            name_hash32,
            0,
            [0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
        ));
        archetype.asset_type = AssetType::DrawableDictionary;
        archetype.asset_hash64 = Some(dictionary64);
        archetype.dictionary_hash64 = Some(dictionary64);
        archetype
    }

    #[test]
    fn a_dictionary_archetype_resolves_to_its_own_member_key() {
        let mut index = AssetIndex::default();
        index.insert(asset("bridge.zdd", 0xD1C7, 4));
        let archetype = dictionary_archetype(0xECBE_7F60, 0xD1C7);
        let asset = resolve_asset(&archetype, &index)
            .as_resolved()
            .cloned()
            .expect("the dictionary asset resolves");
        assert_eq!(asset.kind, AssetKind::DrawableDictionary);
        // The member key is the archetype's name hash, not the dictionary hash
        // and not a position.
        assert_eq!(asset.dictionary_member_key, Some(0xECBE_7F60));
        assert_eq!(asset.hash64, 0xD1C7);
    }

    #[test]
    fn two_archetypes_of_one_dictionary_select_different_members() {
        let mut index = AssetIndex::default();
        index.insert(asset("children.zdd", 0x5EED, 4));
        let first = resolve_asset(&dictionary_archetype(0x89F3_67D1, 0x5EED), &index)
            .as_resolved()
            .cloned()
            .expect("first member");
        let second = resolve_asset(&dictionary_archetype(0xA825_B289, 0x5EED), &index)
            .as_resolved()
            .cloned()
            .expect("second member");
        assert_eq!(first.resource.identity(), second.resource.identity());
        assert_ne!(first.dictionary_member_key, second.dictionary_member_key);
    }

    #[test]
    fn a_drawable_archetype_carries_no_member_key() {
        let mut index = AssetIndex::default();
        index.insert(asset("prop.zdr", 0x1234, 2));
        let mut archetype = to_archetype(definition(
            "a.ztyp",
            0x10,
            0x99,
            0,
            [0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
        ));
        archetype.asset_type = AssetType::Drawable;
        archetype.asset_hash64 = Some(0x1234);
        let asset = resolve_asset(&archetype, &index)
            .as_resolved()
            .cloned()
            .expect("the drawable resolves");
        assert_eq!(asset.kind, AssetKind::Drawable);
        assert_eq!(asset.dictionary_member_key, None);
    }
}
