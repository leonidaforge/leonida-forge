//! Typed decoding of the `PSIN` containers the `PMAP` family describes.
//!
//! The framing is the one [`super`] walks. Inside it this family stores its own
//! schema and instance data, in its own encoding:
//!
//! - The `PMAP` section body is the block directory: `u32` mode, `u32` second
//!   word, `u16` block count, six `0x70` bytes, then one 16-byte record per
//!   block, `{u32 id, u32 offset, u32 zero, u32 len}`. The blocks themselves
//!   sit before the first section, at `+0x08`, on 16-byte boundaries.
//! - The `PSCH` section body is `u32` type count, one
//!   `{u32 id, u32 offset}` pair per type, then the type values. Every value
//!   begins with one word: bits 31..24 the kind (`0` structure, `1`
//!   enumeration), bits 23..16 a subtype, bits 15..0 the member count. The
//!   pair offset is the value's start plus eight in every observed pair.
//!   A structure value then holds `u32` record size, the field records and one
//!   trailing word; an enumeration value holds one 16-byte member record per
//!   member, `{u32 name, u32 zero, u32 zero, u32 value}`.
//! - A field record is `{u32 reference, u32 name, u8 kind, u8 qualifier,
//!   u16 offset}`. `name` is the case-sensitive Jenkins hash of the field name;
//!   `reference` is the name hash of an embedded structure, or a generated
//!   helper type id, and is zero where the field needs none. The offset is the
//!   byte offset in one record; the next stored field's offset, or the record
//!   size for the last field, gives the field's storage extent.
//! - A block whose id is a structure's id holds that structure's records, each
//!   `size` bytes, big-endian. A field named by the hash `0x100` is a
//!   descriptor: it describes an element type and occupies no storage.
//! - Block id `1` is the name table: NUL-separated UTF-8 strings. The `PSIG`
//!   body holds one 32-bit signature per type, in `PSCH` order. `STDN`,
//!   `STFN` and `STNS` hold 16-byte identifiers; they are kept whole.
//!
//! Only values whose representation was verified on the population are read:
//! a one-byte flag (`kind` 0, qualifier 0, extent 1), a 32-bit hash (`kind`
//! 0x0B, qualifier 7), an inline string (`kind` 0x0B, qualifier 3, extent 16,
//! last byte `0x80 | length`), and a reference into the name table (`kind`
//! 0x0B, qualifier 2). Every other field keeps the exact bytes its extent
//! covers and is reported as opaque. A stored hash is never replaced by a name.
//!
//! Reads are bounded: the type count, the field count and the node count are
//! limited before allocation, offsets use checked arithmetic, and a malformed
//! span stops the walk with a note rather than guessing.

use std::collections::HashSet;
use std::fmt;

use super::{Family, Section, parse as parse_framing};

/// The largest type table the decoder reads.
pub const MAX_TYPES: usize = 1 << 16;
/// The largest field or member count one type may declare.
pub const MAX_MEMBERS: usize = 1 << 20;
/// The largest number of instance records decoded across one document.
pub const MAX_RECORDS: usize = 1 << 20;
/// The largest number of values kept across one document.
pub const MAX_NODES: usize = 1 << 22;
/// The largest identifier table accepted.
pub const MAX_IDENTIFIERS: usize = 1 << 20;
/// How many directory notes are listed before they are summarised.
const MAX_DIRECTORY_ISSUES: usize = 16;

/// The kind byte of a `PSCH` value that describes a structure.
const KIND_STRUCTURE: u8 = 0;
/// The kind byte of a `PSCH` value that describes an enumeration.
const KIND_ENUMERATION: u8 = 1;

/// A descriptor field; it occupies no storage of its own.
const DESCRIPTOR_NAME: u32 = 0x100;

/// The name-table block id.
const NAME_BLOCK: u32 = 1;

const KIND_BOOL: u8 = 0x00;
const KIND_NAME: u8 = 0x0B;

/// How many low bits of a name reference word are the block number.
const REFERENCE_BLOCK_MASK: u32 = 0x000f_ffff;
/// How far the byte offset in a name reference is shifted.
const REFERENCE_OFFSET_SHIFT: u32 = 20;

/// A read budget, spent by every instance record kept and every value kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Instance records the whole document may decode.
    pub records: usize,
    /// Instance field values the whole document may keep.
    pub nodes: usize,
    /// Fields one type may declare.
    pub members: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            records: MAX_RECORDS,
            nodes: MAX_NODES,
            members: MAX_MEMBERS,
        }
    }
}

/// Why a payload is not a `PMAP` document this decoder reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The payload does not start with `PSIN`.
    NotPsin,
    /// The framing failed, or the first section is not `PMAP`.
    NotPmap,
    /// The container framing is broken.
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotPsin => f.write_str("not a PSIN payload"),
            Error::NotPmap => f.write_str("the PSIN payload is not the PMAP family"),
            Error::Invalid(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for Error {}

fn invalid(reason: impl Into<String>) -> Error {
    Error::Invalid(reason.into())
}

/// Whether the payload is a `PSIN` container whose first section is `PMAP`.
pub fn is_pmap(payload: &[u8]) -> bool {
    if !super::is_psin(payload) {
        return false;
    }
    let Some(first) = be_u32(payload, 4) else {
        return false;
    };
    let Some(start) = usize::try_from(first).ok() else {
        return false;
    };
    let Some(end) = start.checked_add(4) else {
        return false;
    };
    payload.get(start..end) == Some(b"PMAP")
}

fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// One field of a structure, as the `PSCH` schema stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    /// The name hash of an embedded structure, a generated helper type id, or
    /// zero where the field needs no type reference.
    pub reference: u32,
    /// The case-sensitive Jenkins hash of the field name. `0x100` marks a
    /// descriptor.
    pub name: u32,
    /// The storage code, which selects both the width and, where established,
    /// the value's representation.
    pub kind: u8,
    /// The kind's qualifier: the auxiliary byte of the stored record.
    pub qualifier: u8,
    /// The byte offset in one record.
    pub offset: u16,
}

impl Field {
    /// Whether this field describes an element type instead of storage.
    pub fn is_descriptor(&self) -> bool {
        self.name == DESCRIPTOR_NAME
    }
}

/// One structure type: a record size and the fields every record stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Structure {
    /// The value's subtype byte, `0` for the ordinary form and `2` for the
    /// generated helper type the population carries at `0x100`.
    pub subtype: u8,
    /// The byte size of one record.
    pub size: u32,
    pub fields: Vec<Field>,
    /// The word stored after the last field. Zero, or a hash no rule here
    /// establishes; it is kept as stored.
    pub trailer: u32,
}

impl Structure {
    /// The fields that occupy storage, in table order.
    pub fn stored_fields(&self) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(|field| !field.is_descriptor())
    }

    /// The end of `field`'s storage: the next stored field's offset, or the
    /// record size. `None` for a descriptor, and for an offset outside the
    /// record.
    pub fn extent(&self, field: &Field) -> Option<u32> {
        if field.is_descriptor() || u32::from(field.offset) >= self.size {
            return None;
        }
        let next = self
            .fields
            .iter()
            .filter(|other| {
                !other.is_descriptor()
                    && other.offset > field.offset
                    && u32::from(other.offset) <= self.size
            })
            .map(|other| u32::from(other.offset))
            .min()
            .unwrap_or(self.size);
        Some(next - u32::from(field.offset))
    }
}

/// One member of an enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnumMember {
    pub name: u32,
    pub value: u32,
}

/// One enumeration type: member name hashes and their stored values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enumeration {
    pub subtype: u8,
    pub members: Vec<EnumMember>,
}

impl Enumeration {
    /// The member whose stored value equals `value`.
    pub fn member(&self, value: u32) -> Option<&EnumMember> {
        self.members.iter().find(|member| member.value == value)
    }
}

/// The definition one `PSCH` value holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Definition {
    Structure(Structure),
    Enumeration(Enumeration),
}

/// One type: its id, the `PSIG` signature stored for it, and its definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeEntry {
    pub id: u32,
    /// The 32-bit word `PSIG` stores for this type, in `PSCH` order.
    pub signature: u32,
    pub definition: Definition,
}

/// One instance block, as the block directory states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// The block number a reference stores: counted from one.
    pub index: u32,
    pub id: u32,
    pub offset: u32,
    pub len: u32,
}

/// One name-table entry: where the string starts in the block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameEntry {
    pub offset: u32,
    /// The string, or why the bytes at that offset are not one.
    pub text: Result<String, String>,
}

/// Why a name reference did not resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameFault {
    /// The reference names a block that is not the name table.
    NotNameBlock,
    /// The block number is outside the block table.
    BlockOutside,
    /// The offset is past the name table. `this` covers an offset that starts no
    /// entry, such as one inside an entry.
    OffsetPastTable,
    /// The bytes at the offset are not a terminated printable string.
    NotAString,
}

impl NameFault {
    pub fn text(self) -> &'static str {
        match self {
            NameFault::NotNameBlock => "the reference names a block that is not the name table",
            NameFault::BlockOutside => "the reference names a block that does not exist",
            NameFault::OffsetPastTable => "no name entry starts at the offset",
            NameFault::NotAString => "the bytes at the offset are not a terminated string",
        }
    }
}

/// A field's value, as far as this decoder establishes it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A one-byte flag, `kind` 0: zero or one. Any other byte is kept opaque,
    /// because nothing establishes it as a flag.
    Bool(bool),
    /// A 32-bit hash, `kind` 0x0B qualifier 7. The extent may be wider; the
    /// value is the first four bytes.
    Hash32(u32),
    /// An inline string, `kind` 0x0B qualifier 3, extent 16: at most fifteen
    /// bytes, then `0x80 | length`.
    Text(String),
    /// A reference into the name table, `kind` 0x0B qualifier 2: the word is
    /// `(byte offset << 20) | block`.
    Name {
        word: u32,
        block: u32,
        offset: u32,
        text: Result<String, NameFault>,
    },
    /// A field that occupies no storage of its own. This decoder never produces
    /// it: a descriptor is not an instance value. It exists for a document built
    /// by a caller.
    Empty,
    /// A field whose storage extent is established and whose representation is
    /// not. The bytes are kept exactly.
    Opaque { width: u32, bytes: Vec<u8> },
    /// A field the schema places outside its record. Nothing of the field can be
    /// read, so the extent is zero and the bytes are empty; this is a structural
    /// fault, not an unread value.
    Partial { width: u32, bytes: Vec<u8> },
}

impl Value {
    /// `bool`, `hash32`, `text`, `name`, `empty`, `opaque` or `partial`.
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Bool(_) => "bool",
            Value::Hash32(_) => "hash32",
            Value::Text(_) => "text",
            Value::Name { .. } => "name",
            Value::Empty => "empty",
            Value::Opaque { .. } => "opaque",
            Value::Partial { .. } => "partial",
        }
    }
}

/// One field's value inside one record.
#[derive(Debug, Clone, PartialEq)]
pub struct InstanceField {
    pub field: Field,
    /// The storage extent the schema implies.
    pub extent: u32,
    pub value: Value,
}

/// One record of a structure block.
#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    /// The record's ordinal in the block.
    pub index: u32,
    /// The record's byte offset in the container.
    pub offset: u32,
    pub fields: Vec<InstanceField>,
}

/// What a block holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// Records of the structure the block's id names.
    Instances {
        structure: u32,
        size: u32,
        /// The record count the block length states.
        total: u32,
        records: Vec<Instance>,
    },
    /// The name table, one string per entry.
    Names(Vec<NameEntry>),
    /// A block id below `0x100` with no grammar here, or a block that could not
    /// be read as records. The bytes stay in the payload.
    Opaque { reason: Option<String> },
}

/// One block and what it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockContent {
    pub block: Block,
    pub content: Content,
}

/// One 16-byte identifier table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentifierTable {
    /// The id word stored before the table, when its tag stores one.
    pub id: Option<u32>,
    pub entries: Vec<[u8; 16]>,
}

/// One `STDN`, `STFN` or `STNS` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identifiers {
    pub tag: [u8; 4],
    /// The first word some tags store before the tables. It is the table count
    /// for `STNS`; for `STFN` it is kept as stored, because the one payload that
    /// carries the section does not store the entry count there.
    pub leading: Option<u32>,
    pub tables: Vec<IdentifierTable>,
    /// Whether the body tiled exactly into tables.
    pub parsed: bool,
    pub body_len: u32,
}

/// A decoded `PMAP` document.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub mode: u32,
    pub second: u32,
    pub types: Vec<TypeEntry>,
    pub blocks: Vec<BlockContent>,
    pub identifiers: Vec<Identifiers>,
    /// Whether a structural fault cut the document short.
    pub truncated: bool,
    /// What does not add up and what was not decoded.
    pub issues: Vec<String>,
}

impl Document {
    /// Every structure type, in `PSCH` order.
    pub fn structures(&self) -> impl Iterator<Item = (&TypeEntry, &Structure)> {
        self.types
            .iter()
            .filter_map(|entry| match &entry.definition {
                Definition::Structure(structure) => Some((entry, structure)),
                _ => None,
            })
    }

    /// Every enumeration type, in `PSCH` order.
    pub fn enumerations(&self) -> impl Iterator<Item = (&TypeEntry, &Enumeration)> {
        self.types
            .iter()
            .filter_map(|entry| match &entry.definition {
                Definition::Enumeration(enumeration) => Some((entry, enumeration)),
                _ => None,
            })
    }

    /// The types that are structures.
    pub fn structure_count(&self) -> usize {
        self.structures().count()
    }

    /// The types that are enumerations.
    pub fn enumeration_count(&self) -> usize {
        self.enumerations().count()
    }

    /// Field records across every structure type.
    pub fn field_count(&self) -> usize {
        self.structures()
            .map(|(_, structure)| structure.fields.len())
            .sum()
    }

    /// Member records across every enumeration.
    pub fn enum_member_count(&self) -> usize {
        self.enumerations()
            .map(|(_, enumeration)| enumeration.members.len())
            .sum()
    }

    /// Instance blocks: blocks whose id names a structure.
    pub fn instance_blocks(&self) -> usize {
        self.blocks
            .iter()
            .filter(|block| matches!(block.content, Content::Instances { .. }))
            .count()
    }

    /// Blocks whose id has no decoded grammar here: an id below `0x100` other
    /// than the name table. Their bytes stay in the payload. They do not make a
    /// document partial, because nothing about them is malformed; they are a
    /// completeness fact a reader has to see.
    pub fn unread_blocks(&self) -> usize {
        self.blocks
            .iter()
            .filter(|block| matches!(block.content, Content::Opaque { reason: None }))
            .count()
    }

    /// Records decoded across every instance block.
    pub fn record_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|block| match &block.content {
                Content::Instances { records, .. } => records.len(),
                _ => 0,
            })
            .sum()
    }

    /// Records the instance blocks state, whether or not each was decoded.
    pub fn stored_record_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|block| match &block.content {
                Content::Instances { total, .. } => *total as usize,
                _ => 0,
            })
            .sum()
    }

    /// Values the decoder interpreted, and values it kept opaque. A partial
    /// value is a structural fault and is counted by
    /// [`Document::partial_value_count`].
    pub fn value_counts(&self) -> (usize, usize) {
        let mut interpreted = 0;
        let mut opaque = 0;
        for block in &self.blocks {
            let Content::Instances { records, .. } = &block.content else {
                continue;
            };
            for record in records {
                for field in &record.fields {
                    match &field.value {
                        Value::Partial { .. } => {}
                        Value::Opaque { .. } => opaque += 1,
                        _ => interpreted += 1,
                    }
                }
            }
        }
        (interpreted, opaque)
    }

    /// Fields the schema placed outside their record. Each one is a structural
    /// fault: the field's storage cannot be read at all.
    pub fn partial_value_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|block| match &block.content {
                Content::Instances { records, .. } => records
                    .iter()
                    .map(|record| {
                        record
                            .fields
                            .iter()
                            .filter(|field| matches!(field.value, Value::Partial { .. }))
                            .count()
                    })
                    .sum(),
                _ => 0,
            })
            .sum()
    }

    /// How many name references resolved and how many did not.
    pub fn name_reference_counts(&self) -> (usize, usize) {
        let (mut resolved, mut unresolved) = (0, 0);
        for block in &self.blocks {
            let Content::Instances { records, .. } = &block.content else {
                continue;
            };
            for record in records {
                for field in &record.fields {
                    if let Value::Name { text, .. } = &field.value {
                        if text.is_ok() {
                            resolved += 1;
                        } else {
                            unresolved += 1;
                        }
                    }
                }
            }
        }
        (resolved, unresolved)
    }

    /// `decoded` when the type table, every block and every record were read
    /// whole and no structural fault was reported; `partial` otherwise.
    ///
    /// A value whose representation is not established does not make a
    /// document partial: its bytes are established and kept. A block that does
    /// not divide into records, a span that runs past the body, a type kind
    /// this decoder does not know, an identifier table that does not tile, and
    /// a read limit do.
    pub fn status(&self) -> &'static str {
        if self.truncated || !self.whole() {
            "partial"
        } else {
            "decoded"
        }
    }

    /// Whether every stored structure was read to its full extent.
    fn whole(&self) -> bool {
        if self
            .identifiers
            .iter()
            .any(|identifiers| !identifiers.parsed)
        {
            return false;
        }
        for block in &self.blocks {
            match &block.content {
                Content::Instances { total, records, .. } => {
                    if records.len() < *total as usize {
                        return false;
                    }
                    for record in records {
                        if record
                            .fields
                            .iter()
                            .any(|field| matches!(field.value, Value::Partial { .. }))
                        {
                            return false;
                        }
                    }
                }
                Content::Names(entries) => {
                    if entries.iter().any(|entry| entry.text.is_err()) {
                        return false;
                    }
                }
                Content::Opaque { reason: Some(_) } => return false,
                Content::Opaque { reason: None } => {}
            }
        }
        true
    }
}

/// Reads `payload` as a `PMAP`-family container.
pub fn decode(payload: &[u8]) -> Result<Document, Error> {
    decode_with(payload, Limits::default())
}

/// Reads `payload` under explicit read limits.
pub fn decode_with(payload: &[u8], limits: Limits) -> Result<Document, Error> {
    if !super::is_psin(payload) {
        return Err(Error::NotPsin);
    }
    let report = parse_framing(payload).map_err(|err| match err {
        super::Error::NotPsin => Error::NotPsin,
        super::Error::Invalid(reason) => Error::Invalid(reason),
    })?;
    if report.family != Family::Pmap {
        return Err(Error::NotPmap);
    }
    let directory = report
        .blocks
        .as_ref()
        .ok_or_else(|| invalid("the PMAP block directory did not parse"))?;

    // The framing walk already checked the directory against its own
    // predictions. Those facts are part of what does not add up, so they are
    // kept rather than dropped.
    let mut issues = report.issues.clone();
    if let Some(table) = &report.section_table
        && let Some(error) = &table.tiling_error
    {
        issues.push(format!("the PSCH table does not tile: {error}"));
    }
    let mut blocks: Vec<Block> = Vec::with_capacity(directory.blocks.len());
    let mut directory_notes = 0usize;
    let mut directory_fault = false;
    // The established block table starts at 0x10 and chains through 16-byte
    // boundaries, with no padding after the last block. A record that leaves
    // that chain is a boundary fault, not an observation about padding.
    let mut expected_offset = 0x10u32;
    for (index, record) in directory.blocks.iter().enumerate() {
        let number = index + 1;
        let end = u64::from(record.offset) + u64::from(record.len);
        let mut note = |issues: &mut Vec<String>, fault: bool, message: String| {
            directory_fault |= fault;
            directory_notes += 1;
            if directory_notes <= MAX_DIRECTORY_ISSUES {
                issues.push(message);
            }
        };
        if end > payload.len() as u64 {
            note(
                &mut issues,
                true,
                format!(
                    "block {number} spans {:#x}..{end:#x}, past the {:#x} byte payload",
                    record.offset,
                    payload.len()
                ),
            );
        }
        if record.offset < 0x10 {
            note(
                &mut issues,
                true,
                format!(
                    "block {number} starts at {:#x}, inside the container header and pre-section marker",
                    record.offset
                ),
            );
        }
        if end > u64::from(report.first_offset) {
            note(
                &mut issues,
                true,
                format!(
                    "block {number} ends at {end:#x}, past the first section at {:#x}",
                    report.first_offset
                ),
            );
        }
        if record.offset != expected_offset {
            note(
                &mut issues,
                true,
                format!(
                    "block {number} starts at {:#x}; the block lengths place it at {expected_offset:#x}",
                    record.offset
                ),
            );
        }
        expected_offset = u32::try_from(end)
            .ok()
            .and_then(|end| end.checked_next_multiple_of(16))
            .unwrap_or(u32::MAX);
        if record.len == 0 {
            // An empty block holds no records; it is odd, not a boundary fault.
            note(&mut issues, false, format!("block {number} is empty"));
        }
        if directory.blocks[..index]
            .iter()
            .any(|other| other.id == record.id)
        {
            note(
                &mut issues,
                true,
                format!("block {number} repeats the id 0x{:08X}", record.id),
            );
        }
        blocks.push(Block {
            index: number as u32,
            id: record.id,
            offset: record.offset,
            len: record.len,
        });
    }
    if directory_notes > MAX_DIRECTORY_ISSUES {
        issues.push(format!(
            "{} further directory notes are not listed",
            directory_notes - MAX_DIRECTORY_ISSUES
        ));
    }

    let psch_section = section(&report.sections, b"PSCH")
        .ok_or_else(|| invalid("the PMAP family has no PSCH section"))?;
    let psch = section_body(payload, psch_section);
    let (mut types, types_whole) = read_types(psch, limits, &mut issues)?;
    let mut structural_fault = !types_whole || directory_fault;
    match read_signatures(payload, &report.sections, types.len()) {
        Ok(signatures) => {
            for (entry, signature) in types.iter_mut().zip(signatures) {
                entry.signature = signature;
            }
        }
        Err(reason) => {
            structural_fault = true;
            issues.push(reason);
        }
    }

    // The names block is read before the values, because a name reference
    // resolves against it. Only the first block with the name-table id is read
    // as one; a repeat names another block's bytes.
    let name_block = blocks.iter().position(|block| block.id == NAME_BLOCK);
    let name_table = read_names(payload, &blocks, &mut issues);
    if let Some((_, complete)) = &name_table
        && !complete
    {
        structural_fault = true;
    }

    let mut contents = Vec::with_capacity(blocks.len());
    let mut record_budget = limits.records;
    let mut node_budget = limits.nodes;
    for block in &blocks {
        let content = read_block(
            payload,
            *block,
            &types,
            name_table.as_ref().map(|(entries, _)| entries),
            name_block,
            blocks.len(),
            &mut record_budget,
            &mut node_budget,
            &mut issues,
        );
        contents.push(BlockContent {
            block: *block,
            content,
        });
    }

    let mut identifiers = Vec::new();
    for tag in [b"STDN", b"STFN", b"STNS"] {
        if let Some(section) = section(&report.sections, tag) {
            let body = section_body(payload, section);
            let (parsed, section_identifiers) = read_identifiers(*tag, body, &mut issues);
            if !parsed {
                structural_fault = true;
            }
            identifiers.push(section_identifiers);
        }
    }

    if matches!(report.checksum, super::Checksum::Mismatch { .. }) {
        issues.push("the CHKS checksum does not match the payload".to_string());
        structural_fault = true;
    }

    Ok(Document {
        mode: directory.mode,
        second: directory.second,
        types,
        blocks: contents,
        identifiers,
        truncated: structural_fault,
        issues,
    })
}

fn section(sections: &[Section], tag: &[u8; 4]) -> Option<Section> {
    sections.iter().find(|section| &section.tag == tag).copied()
}

fn section_body(payload: &[u8], section: Section) -> &[u8] {
    let start = section.offset as usize + 8;
    let end = start + section.body_len() as usize;
    payload.get(start..end).unwrap_or_default()
}

/// Reads the `PSCH` type table. The second value says whether every type was
/// read whole; a fault does not lose the types already read.
fn read_types(
    body: &[u8],
    limits: Limits,
    issues: &mut Vec<String>,
) -> Result<(Vec<TypeEntry>, bool), Error> {
    let count = be_u32(body, 0).ok_or_else(|| invalid("the PSCH count is truncated"))? as usize;
    if count > MAX_TYPES {
        return Err(invalid(format!(
            "the PSCH table declares {count} types, more than the {MAX_TYPES} limit"
        )));
    }
    let table_end = 4usize
        .checked_add(
            count
                .checked_mul(8)
                .ok_or_else(|| invalid("the PSCH count overflows"))?,
        )
        .ok_or_else(|| invalid("the PSCH count overflows"))?;
    if table_end > body.len() {
        return Err(invalid(format!(
            "the PSCH table needs {table_end} bytes, but the body holds {}",
            body.len()
        )));
    }
    let pairs: Vec<(u32, u32)> = (0..count)
        .map(|index| {
            let at = 4 + 8 * index;
            (
                be_u32(body, at).unwrap_or(0),
                be_u32(body, at + 4).unwrap_or(0),
            )
        })
        .collect();

    let mut at = table_end;
    let mut entries = Vec::with_capacity(count);
    let mut ids = HashSet::with_capacity(count);
    let mut whole = true;
    for (index, (id, offset)) in pairs.iter().enumerate() {
        if *offset as usize != at + 8 {
            issues.push(format!(
                "type {index} (0x{id:08X}) starts at {:#x}; the value walk is at {:#x}",
                offset,
                at + 8
            ));
            whole = false;
            break;
        }
        if !ids.insert(*id) {
            issues.push(format!(
                "type 0x{id:08X} is declared twice; a block that names it uses the first definition"
            ));
            whole = false;
        }
        let header = be_u32(body, at).ok_or_else(|| invalid("a type value is truncated"))?;
        let kind = (header >> 24) as u8;
        let subtype = ((header >> 16) & 0xff) as u8;
        let members = (header & 0xffff) as usize;
        if members > limits.members {
            issues.push(format!(
                "type 0x{id:08X} declares {members} members, more than the {} limit",
                limits.members
            ));
            whole = false;
            break;
        }
        match kind {
            KIND_STRUCTURE => {
                let size = be_u32(body, at + 4)
                    .ok_or_else(|| invalid("a structure size word is truncated"))?;
                let fields_len = members
                    .checked_mul(12)
                    .ok_or_else(|| invalid("a field count overflows"))?;
                let span = 8usize
                    .checked_add(fields_len)
                    .and_then(|value| value.checked_add(4))
                    .ok_or_else(|| invalid("a structure span overflows"))?;
                let Some(body_slice) = body.get(at..at + span) else {
                    issues.push(format!(
                        "type 0x{id:08X} spans {at:#x}..{:#x}, past the PSCH body",
                        at + span
                    ));
                    whole = false;
                    break;
                };
                let mut fields = Vec::with_capacity(members);
                for member in 0..members {
                    let base = 8 + 12 * member;
                    fields.push(Field {
                        reference: be_u32(body_slice, base).unwrap_or(0),
                        name: be_u32(body_slice, base + 4).unwrap_or(0),
                        kind: body_slice[base + 8],
                        qualifier: body_slice[base + 9],
                        offset: be_u16(body_slice, base + 10).unwrap_or(0),
                    });
                }
                for field in &fields {
                    if !field.is_descriptor() && u32::from(field.offset) >= size && size != 0 {
                        issues.push(format!(
                            "type 0x{id:08X}: field 0x{:08X} starts at {}, past the {size} byte record",
                            field.name, field.offset
                        ));
                        whole = false;
                    }
                }
                // Two stored fields at one offset read the same bytes as two
                // different kinds. Neither is preferred, so both are kept and
                // the fact is reported.
                let mut offsets = HashSet::with_capacity(fields.len());
                for field in fields.iter().filter(|field| !field.is_descriptor()) {
                    if !offsets.insert(field.offset) {
                        issues.push(format!(
                            "type 0x{id:08X}: field 0x{:08X} repeats the offset {}",
                            field.name, field.offset
                        ));
                    }
                }
                let trailer = be_u32(body_slice, 8 + 12 * members).unwrap_or(0);
                entries.push(TypeEntry {
                    id: *id,
                    signature: 0,
                    definition: Definition::Structure(Structure {
                        subtype,
                        size,
                        fields,
                        trailer,
                    }),
                });
                at += span;
            }
            KIND_ENUMERATION => {
                let entries_len = members
                    .checked_mul(16)
                    .ok_or_else(|| invalid("an enumeration count overflows"))?;
                let span = 4usize
                    .checked_add(entries_len)
                    .ok_or_else(|| invalid("an enumeration span overflows"))?;
                let Some(body_slice) = body.get(at..at + span) else {
                    issues.push(format!(
                        "type 0x{id:08X} spans {at:#x}..{:#x}, past the PSCH body",
                        at + span
                    ));
                    whole = false;
                    break;
                };
                let mut enumeration_members = Vec::with_capacity(members);
                for member in 0..members {
                    let base = 4 + 16 * member;
                    enumeration_members.push(EnumMember {
                        name: be_u32(body_slice, base).unwrap_or(0),
                        value: be_u32(body_slice, base + 12).unwrap_or(0),
                    });
                }
                entries.push(TypeEntry {
                    id: *id,
                    signature: 0,
                    definition: Definition::Enumeration(Enumeration {
                        subtype,
                        members: enumeration_members,
                    }),
                });
                at += span;
            }
            _ => {
                issues.push(format!(
                    "type 0x{id:08X} has the unknown kind {kind}; the type table stops here"
                ));
                whole = false;
                break;
            }
        }
    }
    if whole && at != body.len() {
        issues.push(format!(
            "the type values end at {at:#x}, not at the PSCH body end {:#x}",
            body.len()
        ));
        whole = false;
    }
    Ok((entries, whole))
}

/// Reads the `PSIG` words, one per type in `PSCH` order.
fn read_signatures(payload: &[u8], sections: &[Section], types: usize) -> Result<Vec<u32>, String> {
    let Some(section) = section(sections, b"PSIG") else {
        return Err("the PMAP family has no PSIG section".to_string());
    };
    let body = section_body(payload, section);
    if body.len() != types * 4 {
        return Err(format!(
            "the PSIG body holds {} bytes, not one 32-bit word per {types} types",
            body.len()
        ));
    }
    Ok((0..types)
        .map(|index| be_u32(body, 4 * index).unwrap_or(0))
        .collect())
}

/// Reads block id `1` as the name table. The second value says whether the walk
/// reached the end of the block rather than stopping at the entry limit.
fn read_names(
    payload: &[u8],
    blocks: &[Block],
    issues: &mut Vec<String>,
) -> Option<(Vec<NameEntry>, bool)> {
    let block = blocks.iter().find(|block| block.id == NAME_BLOCK)?;
    let start = block.offset as usize;
    let end = start.checked_add(block.len as usize)?;
    let Some(bytes) = payload.get(start..end) else {
        issues.push(format!(
            "the name block spans {start:#x}..{end:#x}, past the payload"
        ));
        return Some((Vec::new(), false));
    };
    let mut entries = Vec::new();
    let mut at = 0usize;
    while at < bytes.len() && entries.len() < MAX_NODES {
        let rest = &bytes[at..];
        let Some(nul) = rest.iter().position(|byte| *byte == 0) else {
            issues.push(format!(
                "the name block's tail at {at:#x} is not NUL-terminated"
            ));
            entries.push(NameEntry {
                offset: at as u32,
                text: Err("not NUL-terminated".to_string()),
            });
            at = bytes.len();
            break;
        };
        let text = match std::str::from_utf8(&rest[..nul]) {
            Ok(text) => Ok(text.to_string()),
            Err(_) => Err("not UTF-8".to_string()),
        };
        entries.push(NameEntry {
            offset: at as u32,
            text,
        });
        at += nul + 1;
    }
    let complete = at >= bytes.len();
    if !complete {
        issues.push(format!(
            "the name block was cut at {MAX_NODES} entries; {} bytes are not read",
            bytes.len() - at
        ));
    }
    Some((entries, complete))
}

/// Reads one block.
#[allow(clippy::too_many_arguments)]
fn read_block(
    payload: &[u8],
    block: Block,
    types: &[TypeEntry],
    names: Option<&Vec<NameEntry>>,
    name_block: Option<usize>,
    block_count: usize,
    record_budget: &mut usize,
    node_budget: &mut usize,
    issues: &mut Vec<String>,
) -> Content {
    let start = block.offset as usize;
    let Some(bytes) = payload.get(start..start.saturating_add(block.len as usize)) else {
        issues.push(format!(
            "block {} spans {start:#x}..{:#x}, past the payload",
            block.index,
            start.saturating_add(block.len as usize)
        ));
        return Content::Opaque {
            reason: Some("the block runs past the payload".to_string()),
        };
    };
    if block.id == NAME_BLOCK {
        if name_block == Some(block.index as usize - 1) {
            let entries = names.cloned().unwrap_or_default();
            return Content::Names(entries);
        }
        return Content::Opaque {
            reason: Some("a second block carries the name-table id".to_string()),
        };
    }
    let Some(structure) = types.iter().find_map(|entry| match &entry.definition {
        Definition::Structure(structure) if entry.id == block.id => Some(structure),
        _ => None,
    }) else {
        let reason = if types.iter().any(|entry| entry.id == block.id) {
            Some("the block's id names an enumeration, which has no record layout".to_string())
        } else if block.id < 0x100 {
            None
        } else {
            Some("the block's id names no type in this document".to_string())
        };
        return Content::Opaque { reason };
    };
    if structure.size == 0 {
        issues.push(format!(
            "block {} (0x{:08X}) names a structure whose record size is zero",
            block.index, block.id
        ));
        return Content::Opaque {
            reason: Some("the structure's record size is zero".to_string()),
        };
    }
    if !block.len.is_multiple_of(structure.size) {
        issues.push(format!(
            "block {} (0x{:08X}) holds {} bytes, not a whole number of {} byte records",
            block.index, block.id, block.len, structure.size
        ));
        return Content::Opaque {
            reason: Some("the block length is not a whole number of records".to_string()),
        };
    }
    let total = block.len / structure.size;
    let stored: Vec<Field> = structure.stored_fields().copied().collect();
    let mut take = (total as usize).min(*record_budget);
    if take < total as usize {
        issues.push(format!(
            "block {} was cut at {take} of {total} records by the record limit",
            block.index
        ));
    }
    // Every record keeps one value per stored field, so the value budget bounds
    // the product of the two, not each of them separately.
    if let Some(fields) = std::num::NonZeroUsize::new(stored.len()) {
        let by_values = node_budget.checked_div(fields.get()).unwrap_or(0);
        if by_values < take {
            issues.push(format!(
                "block {} was cut at {by_values} of {total} records by the value limit",
                block.index
            ));
            take = by_values;
        }
    }
    *record_budget -= take;
    *node_budget -= take.saturating_mul(stored.len());
    let mut records = Vec::with_capacity(take);
    for index in 0..take {
        let base = index * structure.size as usize;
        let mut fields = Vec::with_capacity(stored.len());
        for field in &stored {
            let Some(extent) = structure.extent(field) else {
                fields.push(InstanceField {
                    field: *field,
                    extent: 0,
                    value: Value::Partial {
                        width: 0,
                        bytes: Vec::new(),
                    },
                });
                continue;
            };
            let field_start = base.saturating_add(u32::from(field.offset) as usize);
            let field_end = field_start.saturating_add(extent as usize);
            let Some(raw) = bytes.get(field_start..field_end) else {
                // The record is whole, so this cannot happen; if the rule ever
                // breaks, keep what is there rather than claim the extent.
                let available = bytes.get(field_start..).unwrap_or_default();
                let kept = &available[..available.len().min(extent as usize)];
                fields.push(InstanceField {
                    field: *field,
                    extent,
                    value: Value::Partial {
                        width: extent,
                        bytes: kept.to_vec(),
                    },
                });
                continue;
            };
            let value = decode_value(*field, extent, raw, names, block_count);
            fields.push(InstanceField {
                field: *field,
                extent,
                value,
            });
        }
        records.push(Instance {
            index: index as u32,
            offset: block.offset.saturating_add(base as u32),
            fields,
        });
    }
    Content::Instances {
        structure: block.id,
        size: structure.size,
        total,
        records,
    }
}

/// Where a name reference points, and the string there.
///
/// A reference word names a block and a byte offset. Only a block that exists
/// and is the name table can carry a name, and only an offset that starts an
/// entry identifies one.
fn resolve_name(
    word: u32,
    names: Option<&Vec<NameEntry>>,
    block_count: usize,
) -> Result<String, NameFault> {
    let block = word & REFERENCE_BLOCK_MASK;
    let offset = word >> REFERENCE_OFFSET_SHIFT;
    if block == 0 || block as usize > block_count {
        return Err(NameFault::BlockOutside);
    }
    if block != NAME_BLOCK {
        return Err(NameFault::NotNameBlock);
    }
    let Some(names) = names else {
        return Err(NameFault::BlockOutside);
    };
    // Entries are appended in ascending offset order, so the lookup is a
    // binary search rather than a scan of the whole table per reference.
    let entry = names
        .binary_search_by_key(&offset, |entry| entry.offset)
        .map(|index| &names[index])
        .map_err(|_| NameFault::OffsetPastTable)?;
    match &entry.text {
        Ok(text) => Ok(text.clone()),
        Err(_) => Err(NameFault::NotAString),
    }
}

/// Reads a field's value where the population established the representation,
/// and keeps the bytes where it did not.
fn decode_value(
    field: Field,
    extent: u32,
    raw: &[u8],
    names: Option<&Vec<NameEntry>>,
    block_count: usize,
) -> Value {
    if extent == 0 {
        return Value::Empty;
    }
    if field.kind == KIND_BOOL && field.qualifier == 0 && extent == 1 {
        // The population stores zero or one in every flag. Any other byte is
        // not established as a flag, so it keeps its bytes.
        match raw[0] {
            0 => return Value::Bool(false),
            1 => return Value::Bool(true),
            _ => {}
        }
    }
    if field.kind == KIND_NAME {
        match field.qualifier {
            // A 32-bit name hash. The population stores four bytes, and an
            // eight-byte slot whose second word is zero.
            7 => {
                if extent == 4
                    && let Some(value) = be_u32(raw, 0)
                {
                    return Value::Hash32(value);
                }
                if extent == 8
                    && raw.get(4..8) == Some(&[0; 4])
                    && let Some(value) = be_u32(raw, 0)
                {
                    return Value::Hash32(value);
                }
            }
            // An inline string: at most fifteen bytes, then 0x80 | length. The
            // bytes after the terminator must be zero, or the marker and the
            // terminator disagree about the string.
            3 => {
                if extent == 16 {
                    let body = &raw[..15];
                    let length = body.iter().position(|byte| *byte == 0).unwrap_or(15);
                    let tail_is_zero = body[length..].iter().all(|byte| *byte == 0);
                    if raw[15] == 0x80 | (length as u8)
                        && tail_is_zero
                        && let Ok(text) = std::str::from_utf8(&body[..length])
                    {
                        return Value::Text(text.to_string());
                    }
                }
            }
            // A reference into the name table; the second word is padding.
            2 => {
                if extent == 8
                    && raw.get(4..8) == Some(&[0; 4])
                    && let Some(word) = be_u32(raw, 0)
                {
                    let block = word & REFERENCE_BLOCK_MASK;
                    let offset = word >> REFERENCE_OFFSET_SHIFT;
                    return Value::Name {
                        word,
                        block,
                        offset,
                        text: resolve_name(word, names, block_count),
                    };
                }
            }
            _ => {}
        }
    }
    Value::Opaque {
        width: extent,
        bytes: raw.to_vec(),
    }
}

/// Reads one of `STDN`, `STFN` or `STNS`.
fn read_identifiers(tag: [u8; 4], body: &[u8], issues: &mut Vec<String>) -> (bool, Identifiers) {
    let mut tables = Vec::new();
    let mut leading = None;
    let mut parsed = true;
    match &tag {
        b"STDN" => {
            if !body.len().is_multiple_of(16) {
                issues.push(format!(
                    "the STDN body is {} bytes, not a whole number of 16-byte identifiers",
                    body.len()
                ));
                parsed = false;
            }
            let (entries, complete) = chunks16(body, 0, body.len());
            if !complete {
                issues.push(format!(
                    "the STDN body was cut at the {MAX_IDENTIFIERS} identifier limit"
                ));
                parsed = false;
            }
            tables.push(IdentifierTable { id: None, entries });
        }
        b"STFN" => {
            if body.len() < 4 || !(body.len() - 4).is_multiple_of(16) {
                issues.push(format!(
                    "the STFN body is {} bytes, not a leading word and 16-byte identifiers",
                    body.len()
                ));
                parsed = false;
                leading = be_u32(body, 0);
            } else {
                // The leading word is kept as stored. In the one payload that
                // carries this section it is not the entry count, so no rule is
                // claimed for it.
                leading = be_u32(body, 0);
                let (entries, complete) = chunks16(body, 4, body.len());
                if !complete {
                    issues.push(format!(
                        "the STFN body was cut at the {MAX_IDENTIFIERS} identifier limit"
                    ));
                    parsed = false;
                }
                tables.push(IdentifierTable { id: None, entries });
            }
        }
        b"STNS" => {
            // `u32` table count, `u32` version, then every table's length and
            // (for all but the last) its id, then the tables themselves and
            // zero padding to a 16-byte boundary. The version word is present
            // in every observed body and is not interpreted.
            if body.len() < 8 {
                issues.push(format!(
                    "the STNS body is {} bytes, shorter than its count and version words",
                    body.len()
                ));
                parsed = false;
            } else {
                let count = le_u32(body, 0).unwrap_or(0) as usize;
                leading = Some(count as u32);
                if count == 0 {
                    // The population stores an all-zero body here.
                    if body.len() > 16 || body.iter().any(|byte| *byte != 0) {
                        issues.push(format!(
                            "the STNS section declares no tables but its {} byte body is not an empty header",
                            body.len()
                        ));
                        parsed = false;
                    }
                } else if count > 16 {
                    issues.push(format!(
                        "the STNS section declares {count} tables, more than the 16 limit"
                    ));
                    parsed = false;
                } else {
                    let mut lengths = Vec::with_capacity(count);
                    let mut ids = Vec::with_capacity(count);
                    let mut at = 8usize;
                    for index in 0..count {
                        let Some(length) = le_u32(body, at) else {
                            issues.push(format!(
                                "the STNS header ends at {at:#x}, before table {index}'s length"
                            ));
                            parsed = false;
                            break;
                        };
                        at += 4;
                        lengths.push(length as usize);
                        if index + 1 < count {
                            let id = le_u32(body, at);
                            at += 4;
                            ids.push(id);
                        } else {
                            ids.push(None);
                        }
                    }
                    for (index, length) in lengths.iter().enumerate() {
                        if !length.is_multiple_of(16) {
                            issues.push(format!(
                                "STNS table {index} is {length} bytes, not a whole number of 16-byte identifiers"
                            ));
                            parsed = false;
                            break;
                        }
                        let Some(end) = at.checked_add(*length) else {
                            issues.push(format!(
                                "STNS table {index} ends past an addressable offset"
                            ));
                            parsed = false;
                            break;
                        };
                        let Some(bytes) = body.get(at..end) else {
                            issues.push(format!(
                                "STNS table {index} spans {at:#x}..{end:#x}, past the body"
                            ));
                            parsed = false;
                            break;
                        };
                        let (entries, complete) = chunks16(bytes, 0, bytes.len());
                        if !complete {
                            issues.push(format!(
                                "STNS table {index} was cut at the {MAX_IDENTIFIERS} identifier limit"
                            ));
                            parsed = false;
                        }
                        tables.push(IdentifierTable {
                            id: ids[index],
                            entries,
                        });
                        at += length;
                    }
                    let rest = body.get(at..).unwrap_or_default();
                    if parsed && (rest.len() >= 16 || rest.iter().any(|byte| *byte != 0)) {
                        issues.push(format!(
                            "the STNS tables end at {at:#x}, not at the {} byte body",
                            body.len()
                        ));
                        parsed = false;
                    }
                }
            }
        }
        _ => parsed = false,
    }
    (
        parsed,
        Identifiers {
            tag,
            leading,
            tables,
            parsed,
            body_len: body.len() as u32,
        },
    )
}

/// Splits `bytes[start..end]` into 16-byte entries. The second value says
/// whether every whole chunk was kept; the identifier limit can stop the walk.
fn chunks16(bytes: &[u8], start: usize, end: usize) -> (Vec<[u8; 16]>, bool) {
    let mut entries = Vec::new();
    let mut at = start;
    while at + 16 <= end && entries.len() < MAX_IDENTIFIERS {
        if let Some(chunk) = bytes.get(at..at + 16)
            && let Ok(entry) = <[u8; 16]>::try_from(chunk)
        {
            entries.push(entry);
        }
        at += 16;
    }
    (entries, at >= end)
}

#[cfg(test)]
mod tests;
