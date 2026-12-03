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

/// A resolved asset reference. The dictionary resource and a dictionary member
/// are distinct values; member selection is not implemented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReference {
    pub kind: AssetKind,
    pub hash64: u64,
    pub resource: ResourceId,
    pub name: Option<String>,
    pub dictionary_member: Option<u32>,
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
                    dictionary_member: None,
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
                        dictionary_member: None,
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

/// Resolves the asset named by an archetype, without selecting a dictionary
/// member.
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
    assets.resolve(kind, hash64)
}
