//! A compact index from a 32-bit metadata identifier hash to the texts of one
//! immutable name table.
//!
//! [`Catalog::from_table`](super::Catalog) derives its candidates by hashing
//! every name, every path component and every stem and storing the texts it
//! finds. Over the million names the application carries that costs seconds
//! and hundreds of megabytes, and the result is rebuilt for every document a
//! reader opens. The same derivation can be stored as ranges into the table
//! that already holds the text: a text costs the hash it reproduces plus a
//! twelve-byte range, no text is copied, and one index serves every catalog
//! derived from the same table.
//!
//! The index is what [`Catalog`](super::Catalog) reads when it is given
//! [`DerivedNames`]; [`Catalog::from_table`](super::Catalog) stays the
//! exhaustive, owned derivation the debug builder and the differential tests
//! use.
//!
//! The index is immutable and holds no reference to its table, so the two are
//! paired explicitly in [`DerivedNames`]. Text is read through the table at
//! lookup time, so an entry position that is stale against a different table
//! would be a defect; the pairing exists to make that impossible to express in
//! [`Catalog`](super::Catalog).

use std::borrow::Cow;

use crate::rpf::names::StringTable;
use crate::rpf::names::table::is_checked_name;

use super::catalog::{MAX_CANDIDATES_PER_HASH, MAX_HASHES};
use super::hash::identifier_hash;

/// One text of the table, as a range into the name of one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextRef {
    entry: u32,
    start: u32,
    len: u32,
}

impl TextRef {
    /// The text this range holds. Embedded names borrow the generated
    /// artifact's pool, so a component of one borrows as well and the
    /// candidate keeps no copy.
    fn text<'a>(&self, table: &'a StringTable) -> Cow<'a, str> {
        let name = &table.entries()[self.entry as usize].name;
        let start = self.start as usize;
        let end = start + self.len as usize;
        match name {
            Cow::Borrowed(text) => Cow::Borrowed(&text[start..end]),
            Cow::Owned(text) => Cow::Owned(text[start..end].to_string()),
        }
    }
}

/// One candidate text under the hash it reproduces.
///
/// `seq` is where the table offered the text. Sorting by it keeps candidates
/// in table order and lets the hash budget be settled in table order after the
/// sort, without a second membership set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IndexEntry {
    hash: u32,
    text: TextRef,
    seq: u32,
}

/// The identifier hashes of one immutable name table, sorted, with the texts
/// that reproduce each one.
///
/// Distinct texts per hash and the same caps
/// [`Catalog`](super::Catalog) applies are settled when the index is built, so
/// a lookup never has to filter.
#[derive(Debug, PartialEq, Eq)]
pub struct NameIndex {
    /// Sorted by hash, then in the order the table offered the texts.
    entries: Vec<IndexEntry>,
    /// The distinct hashes, ascending.
    hashes: Vec<u32>,
    /// Hashes with more than one distinct text.
    ambiguous: usize,
    /// A cap dropped a hash or a candidate, as [`Catalog`](super::Catalog)
    /// would have reported.
    truncated: bool,
}

impl NameIndex {
    /// Indexes `table`. The table is only read; the index keeps positions into
    /// it, not the text.
    ///
    /// The work is one pass over the table's names, then one sort. Each name
    /// contributes itself, its stem, and every path component with its stem,
    /// which is exactly what [`Catalog::from_table`](super::Catalog) indexes.
    pub fn build(table: &StringTable) -> Self {
        let mut texts: Vec<IndexEntry> = Vec::with_capacity(table.entries().len() * 2);
        let mut truncated = false;
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(8);
        for (number, entry) in table.entries().iter().enumerate() {
            let entry_number = u32::try_from(number).expect("a table fits a u32 of entries");
            let name = entry.name.as_ref();
            ranges.clear();
            ranges_of(name, &mut ranges);
            for &(start, len) in &ranges {
                let text = &name[start..start + len];
                if !is_checked_name(text) {
                    continue;
                }
                texts.push(IndexEntry {
                    hash: identifier_hash(text.as_bytes()),
                    text: TextRef {
                        entry: entry_number,
                        start: start as u32,
                        len: len as u32,
                    },
                    seq: u32::try_from(texts.len()).expect("a table fits a u32 of texts"),
                });
            }
        }
        // By hash, and by the order the table offered the texts within one, so
        // a hash that repeats a text keeps the first, as the owned derivation
        // does.
        texts.sort_unstable_by_key(|entry| (entry.hash, entry.seq));
        let mut kept: Vec<IndexEntry> = Vec::new();
        let mut hashes: Vec<u32> = Vec::new();
        let mut first: Vec<u32> = Vec::new();
        let mut ambiguous = 0;
        let mut start = 0;
        while start < texts.len() {
            let hash = texts[start].hash;
            let mut end = start + 1;
            while end < texts.len() && texts[end].hash == hash {
                end += 1;
            }
            let group = kept.len();
            for candidate in &texts[start..end] {
                let repeated = kept[group..]
                    .iter()
                    .any(|existing| same_text(table, existing.text, candidate.text));
                if repeated {
                    continue;
                }
                if kept.len() - group >= MAX_CANDIDATES_PER_HASH {
                    truncated = true;
                    continue;
                }
                kept.push(*candidate);
            }
            hashes.push(hash);
            first.push(texts[start].seq);
            if kept.len() - group > 1 {
                ambiguous += 1;
            }
            start = end;
        }
        if hashes.len() > MAX_HASHES {
            // Which hashes were admitted is decided by when they first
            // appeared, not by hash order, so the budget is settled here.
            truncated = true;
            let mut order: Vec<u32> = (0..hashes.len() as u32).collect();
            order.sort_unstable_by_key(|group| first[*group as usize]);
            let mut keep = vec![false; hashes.len()];
            for &group in &order[..MAX_HASHES] {
                keep[group as usize] = true;
            }
            let (kept, hashes, ambiguous) = filter_groups(&kept, &hashes, &keep);
            return Self {
                entries: kept,
                hashes,
                ambiguous,
                truncated,
            };
        }
        // The candidates are fewer than the texts they were derived from, so
        // the growth capacity is given back rather than kept for the process's
        // lifetime.
        kept.shrink_to_fit();
        hashes.shrink_to_fit();
        Self {
            entries: kept,
            hashes,
            ambiguous,
            truncated,
        }
    }

    /// The distinct hashes with at least one candidate.
    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    /// The candidate texts held, over every hash.
    pub fn candidates(&self) -> usize {
        self.entries.len()
    }

    /// The hashes more than one text reproduces.
    pub fn ambiguous(&self) -> usize {
        self.ambiguous
    }

    /// Whether a cap cut the index short.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// The distinct hashes, ascending.
    pub fn hashes(&self) -> &[u32] {
        &self.hashes
    }

    /// Where `hash` sits among the distinct hashes, or `None`.
    pub fn position(&self, hash: u32) -> Option<usize> {
        let position = self.hashes.partition_point(|value| *value < hash);
        (self.hashes.get(position) == Some(&hash)).then_some(position)
    }

    /// How many distinct texts reproduce `hash`.
    pub fn count(&self, hash: u32) -> usize {
        let (start, end) = self.range(hash);
        end - start
    }

    /// The texts that reproduce `hash`, in the order the table offered them.
    pub fn texts<'a>(
        &'a self,
        table: &'a StringTable,
        hash: u32,
    ) -> impl Iterator<Item = Cow<'a, str>> + 'a {
        let (start, end) = self.range(hash);
        self.entries[start..end]
            .iter()
            .map(move |entry| entry.text.text(table))
    }

    fn range(&self, hash: u32) -> (usize, usize) {
        let start = self.entries.partition_point(|entry| entry.hash < hash);
        let end = self.entries.partition_point(|entry| entry.hash <= hash);
        (start, end)
    }
}

/// An immutable name table together with the identifier index over it.
///
/// [`Catalog`](super::Catalog) holds one of these as a read-only layer instead
/// of copying the table's names into candidates. Both references must come from
/// the same table; [`DerivedNames::new`] is the only constructor that pairs
/// them.
#[derive(Clone, Copy)]
pub struct DerivedNames {
    table: &'static StringTable,
    index: &'static NameIndex,
}

impl DerivedNames {
    pub fn new(table: &'static StringTable, index: &'static NameIndex) -> Self {
        Self { table, index }
    }

    pub fn table(&self) -> &'static StringTable {
        self.table
    }

    pub fn index(&self) -> &'static NameIndex {
        self.index
    }

    /// Whether both layers read the same table and the same index.
    pub fn same(&self, other: &Self) -> bool {
        std::ptr::eq(self.table, other.table) && std::ptr::eq(self.index, other.index)
    }
}

impl PartialEq for DerivedNames {
    fn eq(&self, other: &Self) -> bool {
        self.same(other)
    }
}

impl Eq for DerivedNames {}

impl std::fmt::Debug for DerivedNames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DerivedNames")
            .field("hashes", &self.index.len())
            .field("candidates", &self.index.candidates())
            .finish()
    }
}

fn same_text(table: &StringTable, left: TextRef, right: TextRef) -> bool {
    left.len == right.len && left.text(table) == right.text(table)
}

/// Keeps the groups `keep` marks, in hash order, and recounts the ambiguous
/// ones.
fn filter_groups(
    kept: &[IndexEntry],
    hashes: &[u32],
    keep: &[bool],
) -> (Vec<IndexEntry>, Vec<u32>, usize) {
    let mut entries: Vec<IndexEntry> = Vec::with_capacity(kept.len());
    let mut kept_hashes: Vec<u32> = Vec::new();
    let mut ambiguous = 0;
    let mut start = 0;
    for (group, &hash) in hashes.iter().enumerate() {
        let mut end = start;
        while end < kept.len() && kept[end].hash == hash {
            end += 1;
        }
        if keep[group] {
            kept_hashes.push(hash);
            if end - start > 1 {
                ambiguous += 1;
            }
            entries.extend_from_slice(&kept[start..end]);
        }
        start = end;
    }
    (entries, kept_hashes, ambiguous)
}

/// The byte ranges of one entry name that
/// [`Catalog::insert_name`](super::Catalog) indexes, in the order it indexes
/// them: the name and its stem, then every path component and its stem.
fn ranges_of(name: &str, out: &mut Vec<(usize, usize)>) {
    if name.is_empty() {
        return;
    }
    component(name, 0, name.len(), out);
    let mut start = 0;
    for (index, byte) in name.bytes().enumerate() {
        if byte == b'/' || byte == b'\\' {
            component(name, start, index, out);
            start = index + 1;
        }
    }
    component(name, start, name.len(), out);
}

/// One text and, when it has an extension, its stem. An empty range is not a
/// name, so it contributes nothing.
fn component(name: &str, start: usize, end: usize, out: &mut Vec<(usize, usize)>) {
    if start >= end {
        return;
    }
    out.push((start, end - start));
    let part = &name[start..end];
    if let Some((stem, _)) = part.rsplit_once('.')
        && !stem.is_empty()
    {
        out.push((start, stem.len()));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::catalog::Catalog;
    use super::super::{Resolution, Status};
    use super::*;

    fn table(text: &str) -> StringTable {
        StringTable::parse(text.as_bytes(), false)
    }

    /// A table and its index with the `'static` lifetime a derived layer needs.
    fn leaked(text: &str) -> (&'static StringTable, &'static NameIndex) {
        let table: &'static StringTable = Box::leak(Box::new(table(text)));
        let index: &'static NameIndex = Box::leak(Box::new(NameIndex::build(table)));
        (table, index)
    }

    /// Paths with extensions, shared components, case variants, a known
    /// 32-bit collision, an empty component and a name without an extension.
    fn corpus() -> String {
        let mut text = String::new();
        for number in 0..800 {
            text.push_str(&format!(
                "data/effects/set{number}/vfxglassinfo{number}.zmt\n"
            ));
        }
        text.push_str("Position\nposition\nfMass\naqaa\nelue\na//b.\n.C\n");
        text
    }

    #[test]
    fn an_entry_offers_its_components_and_stems() {
        let mut ranges = Vec::new();
        ranges_of("data/effects/vfxglassinfo.zmt", &mut ranges);
        let name = "data/effects/vfxglassinfo.zmt";
        let texts: Vec<&str> = ranges
            .iter()
            .map(|&(start, len)| &name[start..start + len])
            .collect();
        assert_eq!(
            texts,
            [
                "data/effects/vfxglassinfo.zmt",
                "data/effects/vfxglassinfo",
                "data",
                "effects",
                "vfxglassinfo.zmt",
                "vfxglassinfo"
            ]
        );
    }

    #[test]
    fn an_empty_component_is_not_a_name() {
        let mut ranges = Vec::new();
        ranges_of("a//b.", &mut ranges);
        let name = "a//b.";
        let texts: Vec<&str> = ranges
            .iter()
            .map(|&(start, len)| &name[start..start + len])
            .collect();
        assert_eq!(texts, ["a//b.", "a//b", "a", "b.", "b"]);
    }

    #[test]
    fn a_repeated_text_is_stored_once_per_hash() {
        // The component `c.zmt` of one row spells the same text as the whole
        // entry of another.
        let table = table("c.zmt\na/c.zmt\n");
        let index = NameIndex::build(&table);
        assert_eq!(index.texts(&table, identifier_hash(b"c.zmt")).count(), 1);
        assert_eq!(index.ambiguous(), 0);
    }

    #[test]
    fn texts_come_back_in_table_order() {
        let table = table("aqaa\nelue\n");
        let index = NameIndex::build(&table);
        assert_eq!(index.count(0x18be_d31f), 2);
        assert_eq!(index.ambiguous(), 1);
        assert_eq!(
            index
                .texts(&table, 0x18be_d31f)
                .collect::<Vec<Cow<'_, str>>>(),
            ["aqaa", "elue"]
        );
    }

    #[test]
    fn a_control_name_names_nothing() {
        let table = table("position\n");
        let index = NameIndex::build(&table);
        // A NUL is a control byte, so `is_checked_name` refuses it and the
        // text names nothing.
        assert_eq!(index.count(identifier_hash(b"posi\0tion")), 0);
        assert_eq!(index.count(identifier_hash(b"position")), 1);
    }

    #[test]
    fn the_indexed_catalog_matches_the_owned_derivation() {
        let source = corpus();
        let owned = Catalog::from_table(&table(&source));
        let (table, index) = leaked(&source);
        let derived = Catalog::from_derived(DerivedNames::new(table, index));

        assert_eq!(derived.len(), owned.len());
        assert_eq!(derived.candidates(), owned.candidates());
        assert_eq!(derived.status_counts(), owned.status_counts());
        assert_eq!(derived.to_text(), owned.to_text());
        assert_eq!(
            derived.identifiers().collect::<Vec<u32>>(),
            owned.identifiers().collect::<Vec<u32>>()
        );
        for hash in owned.identifiers() {
            assert_eq!(derived.resolve(hash), owned.resolve(hash), "{hash:08X}");
            assert_eq!(
                derived.lookup(hash).to_vec(),
                owned.lookup(hash).to_vec(),
                "{hash:08X}"
            );
        }
        // The collision is the case both shapes have to keep ambiguous.
        assert_eq!(derived.status(0x18be_d31f), Status::Ambiguous);
        assert_eq!(derived.resolve(0x18be_d31f), owned.resolve(0x18be_d31f));
    }

    #[test]
    fn an_empty_table_indexes_to_nothing() {
        let (table, index) = leaked("");
        let catalog = Catalog::from_derived(DerivedNames::new(table, index));
        assert!(catalog.is_empty());
        assert!(!catalog.truncated());
        assert_eq!(catalog.len(), 0);
        assert_eq!(catalog.candidates(), 0);
        assert_eq!(catalog.resolve(0x0c92_8991), Resolution::Unresolved);
    }

    #[test]
    fn a_local_table_precedes_the_index() {
        // `aqaa` and `elue` collide, and one is local, one built in.
        let (indexed, index) = leaked("aqaa\n");
        let mut catalog = Catalog::from_table(&table("elue\n"));
        catalog.merge(Catalog::from_derived(DerivedNames::new(indexed, index)));
        assert_eq!(catalog.lookup(0x18be_d31f).len(), 2);
        assert_eq!(catalog.lookup(0x18be_d31f)[0].text, "elue");
        assert_eq!(catalog.lookup(0x18be_d31f)[1].text, "aqaa");
        assert_eq!(catalog.status(0x18be_d31f), Status::Ambiguous);
        let counts = catalog.status_counts();
        assert_eq!(counts.values().sum::<usize>(), catalog.len());
        assert_eq!(counts[&Status::Ambiguous], 1);
    }

    #[test]
    fn one_materialization_serves_every_reader() {
        let (table, index) = leaked(&corpus());
        let catalog = Catalog::from_derived(DerivedNames::new(table, index));
        let hash = identifier_hash(b"fMass");
        assert!(catalog.lookup(hash).same(&catalog.lookup(hash)));
        assert_eq!(catalog.lookup(hash).len(), 1);
    }

    #[test]
    fn a_missing_hash_is_unresolved() {
        let (table, index) = leaked(&corpus());
        let catalog = Catalog::from_derived(DerivedNames::new(table, index));
        assert!(catalog.lookup(0).is_empty());
        assert_eq!(catalog.status(0), Status::Unresolved);
        assert!(!catalog.resolves(0));
        assert_eq!(catalog.resolve(0), Resolution::Unresolved);
    }

    #[test]
    fn parallel_readers_agree() {
        fn read(catalog: &Catalog, hashes: &[u32]) -> Vec<(Status, usize)> {
            hashes
                .iter()
                .map(|hash| (catalog.status(*hash), catalog.lookup(*hash).len()))
                .collect()
        }
        let (table, index) = leaked(&corpus());
        let catalog = Arc::new(Catalog::from_derived(DerivedNames::new(table, index)));
        let hashes: Vec<u32> = catalog.identifiers().collect();
        let first = read(&catalog, &hashes);
        let mut handles = Vec::new();
        for _ in 0..8 {
            let catalog = catalog.clone();
            let hashes = hashes.clone();
            handles.push(std::thread::spawn(move || read(&catalog, &hashes)));
        }
        for handle in handles {
            assert_eq!(handle.join().expect("a reader finished"), first);
        }
    }

    #[test]
    fn two_catalogs_over_one_index_share_it() {
        let (table, index) = leaked(&corpus());
        let first = Catalog::from_derived(DerivedNames::new(table, index));
        let second = Catalog::from_derived(DerivedNames::new(table, index));
        // Equal because both layers read the same table and the same index;
        // neither derived one.
        assert_eq!(first, second);
        let hash = identifier_hash(b"fMass");
        assert_eq!(first.lookup(hash).to_vec(), second.lookup(hash).to_vec());
    }
}
