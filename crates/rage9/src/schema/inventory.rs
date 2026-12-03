//! The identifiers a set of decoded metadata documents actually stores.
//!
//! Only positions the decoder establishes as name-bearing are collected:
//!
//! | Category | Position |
//! | -------- | -------- |
//! | [`Category::Structure`] | `LSCH` structure name |
//! | [`Category::Field`] | `LSCH` field name, the `0x100` element descriptor excluded |
//! | [`Category::Enumeration`] | `LENM` enumeration name |
//! | [`Category::EnumMember`] | `LENM` member name |
//! | [`Category::StructureReference`] | a field's auxiliary word, when the field's type is a structure and that structure is defined by the same document |
//! | [`Category::EnumerationReference`] | the same for an enumeration |
//!
//! Everything else stays out. A structure signature word, an enumeration
//! signature word, a `Hash32` pool element, a type code, an array element count
//! and a descriptor index are all 32-bit words, and none of them is known to
//! be a name hash. A candidate name is never allowed to promote one of them
//! into the inventory: the inventory is what the decoder establishes, not what
//! a hash match suggests.
//!
//! Generated helper structures are numbered from `0x100` rather than hashed,
//! so they are counted but not collected; [`Inventory::generated`] reports how
//! many were seen.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::psin::pso::{AuxiliaryKind, Enumeration, Field, Structure};

/// The most distinct identifiers one inventory holds.
pub const MAX_IDENTIFIERS: usize = 1 << 20;
/// The most resources one inventory names.
pub const MAX_RESOURCES: usize = 1 << 18;
/// Owner and resource lists switch from a linear scan to a set at this length.
/// It is an implementation detail of duplicate rejection, not a limit on what
/// an identifier records.
const DEDUPE_SET_THRESHOLD: usize = 16;
/// The low end of the range generated helper structures are numbered from.
pub const GENERATED_LOW: u32 = 0x100;
/// The high end of the range generated helper structures are numbered from.
/// Measured on the decoded population; see `docs/metadata-names.md`.
pub const GENERATED_HIGH: u32 = 0x1000;

/// Why an inventory is incomplete.
///
/// Every variant is an admission bound this build still enforces. A caller
/// that reports a truncated inventory names these reasons, so a reader can
/// tell a cut identifier table from a cut resource table or from an upstream
/// source that was already incomplete when it was stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Truncation {
    /// [`MAX_IDENTIFIERS`] was reached.
    Identifiers,
    /// [`MAX_RESOURCES`] was reached.
    Resources,
    /// The stored inventory this one was restored from was already cut short.
    Source,
}

impl Truncation {
    /// The stable name a report uses.
    pub fn name(self) -> &'static str {
        match self {
            Truncation::Identifiers => "identifiers",
            Truncation::Resources => "resources",
            Truncation::Source => "source",
        }
    }
}

/// Whether a name is a generated helper ordinal rather than a hash.
pub fn generated(name: u32) -> bool {
    (GENERATED_LOW..GENERATED_HIGH).contains(&name)
}

/// What kind of schema position an identifier occupies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Structure,
    Field,
    Enumeration,
    EnumMember,
    StructureReference,
    EnumerationReference,
}

impl Category {
    /// Every category, in report order.
    pub const ALL: [Category; 6] = [
        Category::Structure,
        Category::Field,
        Category::Enumeration,
        Category::EnumMember,
        Category::StructureReference,
        Category::EnumerationReference,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Category::Structure => "structure",
            Category::Field => "field",
            Category::Enumeration => "enumeration",
            Category::EnumMember => "enum-member",
            Category::StructureReference => "structure-reference",
            Category::EnumerationReference => "enumeration-reference",
        }
    }

    /// The category a document *defines*; a reference points at a definition
    /// elsewhere in the same document.
    pub fn is_definition(self) -> bool {
        matches!(
            self,
            Category::Structure | Category::Field | Category::Enumeration | Category::EnumMember
        )
    }
}

/// One resource a document was decoded from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Resource {
    /// The archive's label, `/`-separated, with the rows it was reached
    /// through.
    pub archive: String,
    /// The row inside that archive.
    pub row: u32,
    /// What the payload decoded as: `pso`, `rbf0` or `0drp`.
    pub format: &'static str,
}

/// One distinct identifier and what the corpus showed of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identifier {
    pub hash: u32,
    pub occurrences: u64,
    pub categories: BTreeMap<Category, u64>,
    /// Owning structure or enumeration name hashes, in first-seen order.
    pub owners: Vec<u32>,
    /// Indices into [`Inventory::resources`], in first-seen order.
    pub resources: Vec<u32>,
    /// Membership for `owners` once it is long enough that a linear scan
    /// would dominate. It never changes the order or the contents.
    owner_set: Option<HashSet<u32>>,
    /// The same for `resources`.
    resource_set: Option<HashSet<u32>>,
}

impl Identifier {
    /// The categories this identifier was seen in.
    pub fn category_list(&self) -> Vec<Category> {
        self.categories.keys().copied().collect()
    }

    fn add_owner(&mut self, owner: u32) {
        push_unique(&mut self.owners, &mut self.owner_set, owner);
    }

    fn add_resource(&mut self, resource: u32) {
        push_unique(&mut self.resources, &mut self.resource_set, resource);
    }
}

/// Appends `value` unless it is already present. A short list scans linearly;
/// a long one uses a set so a shared name with thousands of owners or
/// resources stays linear rather than quadratic. First-seen order is kept.
fn push_unique(values: &mut Vec<u32>, set: &mut Option<HashSet<u32>>, value: u32) {
    if values.len() < DEDUPE_SET_THRESHOLD {
        if !values.contains(&value) {
            values.push(value);
        }
        return;
    }
    let seen = set.get_or_insert_with(|| values.iter().copied().collect());
    if seen.insert(value) {
        values.push(value);
    }
}

/// The names a table defines exactly once. A name defined twice resolves
/// nowhere, so it is not a reference target either.
fn unique_names(names: impl Iterator<Item = u32>) -> HashSet<u32> {
    let mut seen: HashMap<u32, usize> = HashMap::new();
    for name in names {
        if generated(name) {
            continue;
        }
        *seen.entry(name).or_default() += 1;
    }
    seen.into_iter()
        .filter_map(|(name, count)| (count == 1).then_some(name))
        .collect()
}

/// The identifiers a corpus of decoded documents stores.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inventory {
    identifiers: BTreeMap<u32, Identifier>,
    resources: Vec<Resource>,
    /// Position of each resource, so a corpus of tens of thousands of
    /// documents does not cost a linear scan per row.
    positions: HashMap<Resource, u32>,
    occurrences: u64,
    generated: u64,
    generated_min: Option<u32>,
    generated_max: Option<u32>,
    documents: u64,
    truncations: BTreeSet<Truncation>,
}

impl Inventory {
    pub fn new() -> Self {
        Self::default()
    }

    /// The documents collected so far.
    pub fn documents(&self) -> u64 {
        self.documents
    }

    /// The distinct identifiers.
    pub fn len(&self) -> usize {
        self.identifiers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.identifiers.is_empty()
    }

    /// Every occurrence of every identifier.
    pub fn occurrences(&self) -> u64 {
        self.occurrences
    }

    /// Generated helper structures seen, which are not identifiers.
    pub fn generated(&self) -> u64 {
        self.generated
    }

    /// The lowest and highest generated helper name seen, so the range the
    /// corpus uses is measured rather than assumed.
    pub fn generated_range(&self) -> Option<(u32, u32)> {
        Some((self.generated_min?, self.generated_max?))
    }

    /// The lowest identifier hash collected. A value at or below the generated
    /// range would mean the range is wrong.
    pub fn lowest_hash(&self) -> Option<u32> {
        self.identifiers.keys().next().copied()
    }

    /// Whether a read limit cut the inventory short.
    pub fn truncated(&self) -> bool {
        !self.truncations.is_empty()
    }

    /// Every reason the inventory is incomplete, in a stable order. Empty when
    /// [`Inventory::truncated`] is false.
    pub fn truncation_reasons(&self) -> Vec<&'static str> {
        self.truncations
            .iter()
            .map(|reason| reason.name())
            .collect()
    }

    fn mark_truncated(&mut self, reason: Truncation) {
        self.truncations.insert(reason);
    }

    /// Restores a reason a stored inventory named. An unknown spelling is
    /// recorded as an incomplete source rather than silently dropped.
    pub fn restore_truncation(&mut self, reason: &str) {
        match reason {
            "identifiers" => self.mark_truncated(Truncation::Identifiers),
            "resources" => self.mark_truncated(Truncation::Resources),
            _ => self.mark_truncated(Truncation::Source),
        }
    }

    /// The resources the corpus named.
    pub fn resources(&self) -> &[Resource] {
        &self.resources
    }

    /// Identifiers in hash order, which is the order every report uses.
    pub fn identifiers(&self) -> impl Iterator<Item = &Identifier> {
        self.identifiers.values()
    }

    pub fn get(&self, hash: u32) -> Option<&Identifier> {
        self.identifiers.get(&hash)
    }

    pub fn contains(&self, hash: u32) -> bool {
        self.identifiers.contains_key(&hash)
    }

    /// Identifiers and occurrences per category. An identifier seen in more
    /// than one category counts in each, so the categories do not sum to
    /// [`Inventory::len`].
    pub fn by_category(&self) -> BTreeMap<Category, (usize, u64)> {
        let mut totals: BTreeMap<Category, (usize, u64)> = BTreeMap::new();
        for identifier in self.identifiers.values() {
            for (category, count) in &identifier.categories {
                let entry = totals.entry(*category).or_default();
                entry.0 += 1;
                entry.1 += count;
            }
        }
        totals
    }

    /// Restores what a stored inventory was built from. The identifiers are
    /// added with [`Inventory::insert`]; this records the corpus they came from
    /// so a reloaded inventory reports the same figures as the run that wrote
    /// it.
    ///
    /// The resource index is rebuilt rather than adopted, so a restored
    /// inventory never reports an index that points at a resource it no longer
    /// holds.
    pub fn restore(&mut self, documents: u64, resources: Vec<Resource>) {
        self.documents = documents;
        self.resources.clear();
        self.positions.clear();
        for resource in resources {
            if self.resources.len() >= MAX_RESOURCES {
                self.mark_truncated(Truncation::Resources);
                break;
            }
            if self.positions.contains_key(&resource) {
                continue;
            }
            self.positions
                .insert(resource.clone(), self.resources.len() as u32);
            self.resources.push(resource);
        }
    }

    /// Restores the figures a stored inventory recorded for the names the
    /// container generates, and whether its own pass was cut short.
    pub fn restore_totals(&mut self, generated: u64, range: Option<(u32, u32)>, truncated: bool) {
        self.generated = generated;
        self.generated_min = range.map(|(low, _)| low);
        self.generated_max = range.map(|(_, high)| high);
        if truncated {
            self.mark_truncated(Truncation::Source);
        }
    }

    /// Records a resource and returns its index for [`Inventory::collect`].
    /// `None` means the corpus is full: the identifier is still counted, but it
    /// is not attributed to a resource it never came from.
    pub fn note_resource(&mut self, resource: Resource) -> Option<u32> {
        if let Some(index) = self.positions.get(&resource) {
            return Some(*index);
        }
        if self.resources.len() >= MAX_RESOURCES {
            self.mark_truncated(Truncation::Resources);
            return None;
        }
        self.resources.push(resource.clone());
        let index = (self.resources.len() - 1) as u32;
        self.positions.insert(resource, index);
        Some(index)
    }

    /// Collects every identifier a pair of schema tables stores.
    ///
    /// `structures` and `enums` are the tables of one document, which is why a
    /// reference only counts when its target is defined by the same document.
    pub fn collect(
        &mut self,
        structures: &[Structure],
        enums: &[Enumeration],
        resource: Option<u32>,
    ) {
        self.documents += 1;
        // The decoder resolves a target with `unique`, so a name a document
        // defines twice is not one. References follow the same rule.
        let structure_names = unique_names(structures.iter().map(|structure| structure.name));
        let enum_names = unique_names(enums.iter().map(|enumeration| enumeration.name));
        for structure in structures {
            self.record_definition(structure.name, Category::Structure, None, resource);
            for field in &structure.fields {
                self.collect_field(
                    field,
                    structure.name,
                    resource,
                    &structure_names,
                    &enum_names,
                );
            }
        }
        for enumeration in enums {
            self.record_definition(enumeration.name, Category::Enumeration, None, resource);
            for value in &enumeration.values {
                self.record(
                    value.name,
                    Category::EnumMember,
                    Some(enumeration.name),
                    resource,
                );
            }
        }
    }

    /// Collects every identifier a `PMAP` document stores.
    ///
    /// The document keys its schema by type id and hashes its field names in
    /// the same domain as the `LSCH` family, so the categories are the same: a
    /// type id is a structure or an enumeration, a field name a field, and an
    /// enumeration member name an enum member. A field's `reference` is also a
    /// type id, so it counts as a reference only when this document defines it.
    /// A zero `reference` names nothing and is skipped.
    ///
    /// A type id in the generated helper range is treated as the `LSCH` family
    /// treats one: it is an ordinal, not a name, so it is counted as generated
    /// and never recorded. The verdict the decoder prints for such a type is the
    /// same, which is what makes the two passes agree.
    pub fn collect_pmap(&mut self, document: &crate::psin::pmap::Document, resource: Option<u32>) {
        self.documents += 1;
        let structure_ids = unique_names(document.structures().map(|(entry, _)| entry.id));
        let enum_ids = unique_names(document.enumerations().map(|(entry, _)| entry.id));
        for (entry, structure) in document.structures() {
            self.record_definition(entry.id, Category::Structure, None, resource);
            for field in &structure.fields {
                if !field.is_descriptor() {
                    self.record(field.name, Category::Field, Some(entry.id), resource);
                }
                if field.reference == 0 {
                    continue;
                }
                if structure_ids.contains(&field.reference) {
                    self.record(
                        field.reference,
                        Category::StructureReference,
                        Some(entry.id),
                        resource,
                    );
                } else if enum_ids.contains(&field.reference) {
                    self.record(
                        field.reference,
                        Category::EnumerationReference,
                        Some(entry.id),
                        resource,
                    );
                }
            }
        }
        for (entry, enumeration) in document.enumerations() {
            self.record_definition(entry.id, Category::Enumeration, None, resource);
            for member in &enumeration.members {
                self.record(member.name, Category::EnumMember, Some(entry.id), resource);
            }
        }
    }

    fn collect_field(
        &mut self,
        field: &Field,
        owner: u32,
        resource: Option<u32>,
        structures: &HashSet<u32>,
        enums: &HashSet<u32>,
    ) {
        if !field.is_descriptor() {
            self.record(field.name, Category::Field, Some(owner), resource);
        }
        match field.auxiliary_kind() {
            AuxiliaryKind::Structure if structures.contains(&field.auxiliary) => self.record(
                field.auxiliary,
                Category::StructureReference,
                Some(owner),
                resource,
            ),
            AuxiliaryKind::Enumeration if enums.contains(&field.auxiliary) => self.record(
                field.auxiliary,
                Category::EnumerationReference,
                Some(owner),
                resource,
            ),
            _ => {}
        }
    }

    /// Records an identifier that was loaded from a stored inventory rather
    /// than decoded. The occurrences are added, not replaced.
    pub fn insert(&mut self, hash: u32, category: Category, occurrences: u64) {
        self.record_count(hash, category, None, None, occurrences);
    }

    /// Restores one identifier from a stored inventory: its counts per
    /// category, the structures that own it and the resources it appeared in.
    /// A reloaded inventory therefore reports and filters exactly like the one
    /// the run wrote.
    pub fn restore_identifier(
        &mut self,
        hash: u32,
        categories: &[(Category, u64)],
        owners: &[u32],
        resources: &[u32],
    ) {
        if categories.is_empty() {
            return;
        }
        for (category, occurrences) in categories {
            self.record_count(hash, *category, None, None, *occurrences);
        }
        let Some(entry) = self.identifiers.get_mut(&hash) else {
            return;
        };
        for owner in owners {
            entry.add_owner(*owner);
        }
        for resource in resources {
            entry.add_resource(*resource);
        }
    }

    fn record_definition(
        &mut self,
        hash: u32,
        category: Category,
        owner: Option<u32>,
        resource: Option<u32>,
    ) {
        if generated(hash) {
            self.generated += 1;
            self.generated_min = Some(self.generated_min.map_or(hash, |low| low.min(hash)));
            self.generated_max = Some(self.generated_max.map_or(hash, |high| high.max(hash)));
            return;
        }
        self.record(hash, category, owner, resource);
    }

    fn record(&mut self, hash: u32, category: Category, owner: Option<u32>, resource: Option<u32>) {
        self.record_count(hash, category, owner, resource, 1);
    }

    fn record_count(
        &mut self,
        hash: u32,
        category: Category,
        owner: Option<u32>,
        resource: Option<u32>,
        count: u64,
    ) {
        if !self.identifiers.contains_key(&hash) && self.identifiers.len() >= MAX_IDENTIFIERS {
            self.mark_truncated(Truncation::Identifiers);
            return;
        }
        let entry = self.identifiers.entry(hash).or_insert_with(|| Identifier {
            hash,
            occurrences: 0,
            categories: BTreeMap::new(),
            owners: Vec::new(),
            resources: Vec::new(),
            owner_set: None,
            resource_set: None,
        });
        entry.occurrences += count;
        *entry.categories.entry(category).or_default() += count;
        if let Some(owner) = owner {
            entry.add_owner(owner);
        }
        if let Some(resource) = resource {
            entry.add_resource(resource);
        }
        self.occurrences += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::psin::pmap;
    use crate::psin::pso::{EnumValue, Field};

    fn field(name: u32, type_word: u32, auxiliary: u32) -> Field {
        Field {
            name,
            offset: 0,
            type_word,
            auxiliary,
        }
    }

    fn structure(name: u32, fields: Vec<Field>) -> Structure {
        Structure {
            name,
            signature: 0,
            flags: 0x200,
            size: 4,
            fields,
        }
    }

    fn enumeration(name: u32, members: &[u32]) -> Enumeration {
        Enumeration {
            name,
            signature: 0,
            values: members
                .iter()
                .map(|member| EnumValue {
                    value: 1,
                    name: *member,
                })
                .collect(),
        }
    }

    #[test]
    fn collects_the_established_name_positions() {
        let mut inventory = Inventory::new();
        let structures = vec![structure(
            0xAAAA_AAAA,
            vec![
                field(0x6098_a50e, 0x0015, 0),
                field(0x100, 0x0005, 0xBBBB_BBBB),
            ],
        )];
        let enums = vec![enumeration(0xCCCC_CCCC, &[0xDDDD_DDDD])];
        let resource = inventory.note_resource(Resource {
            archive: "data.rpf".to_string(),
            row: 7,
            format: "psin",
        });
        inventory.collect(&structures, &enums, resource);
        assert_eq!(inventory.documents(), 1);
        assert!(inventory.contains(0xAAAA_AAAA));
        assert!(inventory.contains(0x6098_a50e));
        assert!(inventory.contains(0xCCCC_CCCC));
        assert!(inventory.contains(0xDDDD_DDDD));
        // The descriptor marker is not an identifier of its own.
        assert!(!inventory.contains(0x100));
    }

    #[test]
    fn a_reference_counts_only_when_it_binds_in_the_same_document() {
        let mut inventory = Inventory::new();
        let structures = vec![
            structure(0xAAAA_AAAA, vec![field(0x1111_1111, 0x0005, 0xBBBB_BBBB)]),
            structure(0xBBBB_BBBB, Vec::new()),
        ];
        inventory.collect(&structures, &[], None);
        // The embedded structure is defined, so the auxiliary word is a name.
        assert_eq!(
            inventory
                .get(0xBBBB_BBBB)
                .unwrap()
                .categories
                .get(&Category::Structure),
            Some(&1)
        );
        assert_eq!(
            inventory
                .get(0xBBBB_BBBB)
                .unwrap()
                .categories
                .get(&Category::StructureReference),
            Some(&1)
        );

        let mut dangling = Inventory::new();
        dangling.collect(
            &[structure(
                0xAAAA_AAAA,
                vec![field(0x1111_1111, 0x0005, 0xEEEE_EEEE)],
            )],
            &[],
            None,
        );
        assert!(!dangling.contains(0xEEEE_EEEE));
    }

    #[test]
    fn an_array_count_and_a_descriptor_index_are_not_hashes() {
        let mut inventory = Inventory::new();
        inventory.collect(
            &[structure(
                0xAAAA_AAAA,
                vec![
                    field(0x1111_1111, 0x0050, 4),
                    field(0x2222_2222, 0x0052, 0x0001_0002),
                ],
            )],
            &[],
            None,
        );
        assert!(!inventory.contains(4));
        assert!(!inventory.contains(0x0001_0002));
        assert_eq!(inventory.get(0x1111_1111).unwrap().occurrences, 1);
    }

    #[test]
    fn generated_helper_structures_are_counted_not_collected() {
        let mut inventory = Inventory::new();
        inventory.collect(&[structure(0x100, Vec::new())], &[], None);
        assert_eq!(inventory.len(), 0);
        assert_eq!(inventory.generated(), 1);
        assert!(generated(0x100));
        assert!(!generated(0x1000));
        assert!(!generated(0x0C92_8991));
    }

    #[test]
    fn an_identifier_seen_twice_counts_twice_and_keeps_one_owner() {
        let mut inventory = Inventory::new();
        inventory.collect(
            &[
                structure(0xAAAA_AAAA, vec![field(0x6098_a50e, 0x0015, 0)]),
                structure(0xAAAA_AAAA, vec![field(0x6098_a50e, 0x0015, 0)]),
            ],
            &[],
            None,
        );
        let identifier = inventory.get(0x6098_a50e).unwrap();
        assert_eq!(identifier.occurrences, 2);
        assert_eq!(identifier.owners, [0xAAAA_AAAA]);
        // The two structure definitions are occurrences of the structure name.
        assert_eq!(inventory.get(0xAAAA_AAAA).unwrap().occurrences, 2);
        assert_eq!(inventory.occurrences(), 4);
    }

    #[test]
    fn every_owner_and_every_resource_is_kept() {
        let mut inventory = Inventory::new();
        let mut expected_owners = Vec::new();
        for index in 0..8u32 {
            let owner = 0x2000_0000 + index;
            expected_owners.push(owner);
            let resource = inventory
                .note_resource(Resource {
                    archive: "data.rpf".to_string(),
                    row: 100 + index,
                    format: "pso",
                })
                .expect("the resource table is not full");
            inventory.collect(
                &[structure(owner, vec![field(0x6098_a50e, 0x0015, 0)])],
                &[],
                Some(resource),
            );
        }
        let identifier = inventory.get(0x6098_a50e).unwrap();
        assert_eq!(identifier.owners, expected_owners);
        assert_eq!(identifier.resources, (0..8).collect::<Vec<u32>>());
        assert!(!inventory.truncated());
    }

    #[test]
    fn a_repeated_owner_and_resource_is_recorded_once() {
        let mut inventory = Inventory::new();
        let resource = inventory.note_resource(resource(7)).unwrap();
        let structures = vec![structure(0xAAAA_AAAA, vec![field(0x6098_a50e, 0x0015, 0)])];
        inventory.collect(&structures, &[], Some(resource));
        inventory.collect(&structures, &[], Some(resource));
        let identifier = inventory.get(0x6098_a50e).unwrap();
        assert_eq!(identifier.owners, [0xAAAA_AAAA]);
        assert_eq!(identifier.resources, [resource]);
        assert_eq!(identifier.occurrences, 2);
    }

    #[test]
    fn a_large_fan_out_keeps_first_seen_order_and_rejects_duplicates() {
        let mut inventory = Inventory::new();
        let mut expected_owners = Vec::new();
        let mut expected_resources = Vec::new();
        for index in 0..512u32 {
            let owner = 0x3000_0000 + index;
            expected_owners.push(owner);
            let resource = inventory
                .note_resource(Resource {
                    archive: "data.rpf".to_string(),
                    row: index,
                    format: "pso",
                })
                .expect("the resource table is not full");
            expected_resources.push(resource);
            inventory.collect(
                &[structure(owner, vec![field(0x6098_a50e, 0x0015, 0)])],
                &[],
                Some(resource),
            );
        }
        let identifier = inventory.get(0x6098_a50e).unwrap();
        assert_eq!(identifier.owners, expected_owners);
        assert_eq!(identifier.resources, expected_resources);

        for index in (0..512u32).rev() {
            let owner = 0x3000_0000 + index;
            inventory.collect(
                &[structure(owner, vec![field(0x6098_a50e, 0x0015, 0)])],
                &[],
                Some(index),
            );
        }
        let identifier = inventory.get(0x6098_a50e).unwrap();
        assert_eq!(identifier.owners, expected_owners);
        assert_eq!(identifier.resources, expected_resources);
        assert!(!inventory.truncated());
    }

    #[test]
    fn restoring_an_identifier_keeps_every_owner_and_resource() {
        let mut inventory = Inventory::new();
        let owners: Vec<u32> = (0..8).collect();
        let resources: Vec<u32> = (0..8).collect();
        inventory.restore_identifier(0x6098_a50e, &[(Category::Field, 9)], &owners, &resources);
        let identifier = inventory.get(0x6098_a50e).unwrap();
        assert_eq!(identifier.owners, owners);
        assert_eq!(identifier.resources, resources);
        assert_eq!(identifier.occurrences, 9);
    }

    #[test]
    fn a_restored_source_reports_why_it_is_incomplete() {
        let mut inventory = Inventory::new();
        inventory.restore_totals(34_004, Some((0x100, 0x120)), true);
        assert!(inventory.truncated());
        assert_eq!(inventory.truncation_reasons(), ["source"]);
    }

    #[test]
    fn a_full_resource_table_reports_its_reason() {
        let resources = (0..=MAX_RESOURCES)
            .map(|row| Resource {
                archive: "data.rpf".to_string(),
                row: u32::try_from(row).expect("a row fits a u32"),
                format: "pso",
            })
            .collect();
        let mut inventory = Inventory::new();
        inventory.restore(0, resources);
        assert_eq!(inventory.resources().len(), MAX_RESOURCES);
        assert!(inventory.truncated());
        assert_eq!(inventory.truncation_reasons(), ["resources"]);
    }

    #[test]
    fn the_identifier_order_is_the_hash_order() {
        let mut inventory = Inventory::new();
        inventory.insert(0xFFFF_FFFF, Category::Field, 1);
        inventory.insert(0x0000_0001, Category::Structure, 1);
        let order: Vec<u32> = inventory.identifiers().map(|id| id.hash).collect();
        assert_eq!(order, [0x0000_0001, 0xFFFF_FFFF]);
    }

    fn resource(row: u32) -> Resource {
        Resource {
            archive: "data.rpf".to_string(),
            row,
            format: "pso",
        }
    }

    #[test]
    fn restoring_a_corpus_rebuilds_the_index_it_replaces() {
        let mut inventory = Inventory::new();
        assert_eq!(inventory.note_resource(resource(1)), Some(0));
        inventory.restore(1, vec![resource(2)]);
        // The index must not still point at the resource the restore dropped.
        assert_eq!(inventory.note_resource(resource(1)), Some(1));
        assert_eq!(inventory.note_resource(resource(2)), Some(0));
        assert_eq!(inventory.resources().len(), 2);
    }

    #[test]
    fn a_restored_corpus_keeps_the_totals_it_was_written_with() {
        let mut inventory = Inventory::new();
        inventory.restore_totals(34_004, Some((0x100, 0x120)), true);
        assert_eq!(inventory.generated(), 34_004);
        assert_eq!(inventory.generated_range(), Some((0x100, 0x120)));
        assert!(inventory.truncated());
    }

    /// A `PMAP` document whose field refers to a type the same document
    /// defines, and to one it does not.
    fn pmap_document() -> crate::psin::pmap::Document {
        pmap::Document {
            mode: 3,
            second: 0,
            types: vec![
                pmap::TypeEntry {
                    id: 0x0010_0000,
                    signature: 0,
                    definition: pmap::Definition::Structure(pmap::Structure {
                        subtype: 0,
                        size: 8,
                        fields: vec![
                            pmap::Field {
                                reference: 0x2000_0000,
                                name: 0xAAAA_0001,
                                kind: 0x0B,
                                qualifier: 7,
                                offset: 0,
                            },
                            pmap::Field {
                                reference: 0x0000_0100,
                                name: 0x100,
                                kind: 0x00,
                                qualifier: 0,
                                offset: 4,
                            },
                            pmap::Field {
                                reference: 0x3000_0000,
                                name: 0xAAAA_0002,
                                kind: 0x0B,
                                qualifier: 7,
                                offset: 6,
                            },
                        ],
                        trailer: 0,
                    }),
                },
                pmap::TypeEntry {
                    id: 0x2000_0000,
                    signature: 0,
                    definition: pmap::Definition::Enumeration(pmap::Enumeration {
                        subtype: 0,
                        members: vec![pmap::EnumMember {
                            name: 0xBBBB_0001,
                            value: 1,
                        }],
                    }),
                },
            ],
            blocks: Vec::new(),
            identifiers: Vec::new(),
            truncated: false,
            issues: Vec::new(),
        }
    }

    #[test]
    fn a_pmap_document_contributes_the_same_categories() {
        let mut inventory = Inventory::new();
        inventory.collect_pmap(&pmap_document(), Some(0));
        assert_eq!(inventory.documents(), 1);
        let has = |hash: u32, category: Category| {
            inventory
                .get(hash)
                .is_some_and(|identifier| identifier.categories.contains_key(&category))
        };
        assert!(has(0x0010_0000, Category::Structure));
        assert!(has(0x2000_0000, Category::Enumeration));
        assert!(has(0xAAAA_0001, Category::Field));
        assert!(has(0xBBBB_0001, Category::EnumMember));
        // The descriptor field carries no identifier of its own.
        assert!(!inventory.contains(0x100));
        // A reference to a type defined here counts; one that is not does not.
        assert!(has(0x2000_0000, Category::EnumerationReference));
        assert!(!inventory.contains(0x3000_0000));
    }

    #[test]
    fn a_pmap_zero_reference_is_not_a_reference() {
        let mut document = pmap_document();
        let pmap::Definition::Structure(structure) = &mut document.types[0].definition else {
            panic!("a structure type");
        };
        structure.fields.push(pmap::Field {
            reference: 0,
            name: 0xAAAA_0003,
            kind: 0x0B,
            qualifier: 7,
            offset: 8,
        });
        let mut inventory = Inventory::new();
        inventory.collect_pmap(&document, None);
        assert!(!inventory.contains(0));
        // The field name is still a field.
        assert!(inventory.contains(0xAAAA_0003));
    }

    #[test]
    fn a_pmap_type_id_in_the_generated_range_is_counted_and_not_recorded() {
        let mut document = pmap_document();
        // A generated helper type: an ordinal, not a name.
        document.types[0].id = 0x100;
        let pmap::Definition::Structure(structure) = &mut document.types[0].definition else {
            panic!("a structure type");
        };
        structure.fields[0].reference = 0x100;
        let mut inventory = Inventory::new();
        inventory.collect_pmap(&document, None);
        assert!(!inventory.contains(0x100));
        assert_eq!(inventory.generated(), 1);
        // The enumeration is still a definition, but nothing references it.
        let enumeration = inventory.get(0x2000_0000).expect("the enumeration");
        assert!(enumeration.categories.contains_key(&Category::Enumeration));
        assert!(
            !enumeration
                .categories
                .contains_key(&Category::EnumerationReference)
        );
    }
}
