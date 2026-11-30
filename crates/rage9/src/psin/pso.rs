//! Typed decoding of the `PSIN` containers the `LSCH` family describes.
//!
//! A GTA VI `.zmt` row holds one of these containers: a `PSIN` section with an
//! instance block table, an `LSCH` schema, a `LENM` enum table and an `LRSC`
//! copy of the metadata resource header. [`super`] walks the framing; this
//! module reads what the sections hold.
//!
//! The layout, and the evidence for it:
//!
//! - The block table is the `LSCH` descriptor table [`super`] already solves,
//!   read as `(type word, byte length)` pairs. The first block follows the
//!   table on a 16-byte boundary, and every block is padded to one.
//! - A structure record is `{u32 name, u32 signature, u32 flags, u32 zero,
//!   8 × 0xAA, u32 size, u16 zero, u16 field count}`. All structure records
//!   come first, then every field record in table order:
//!   `{u32 name, u32 offset, u32 type, u32 auxiliary}`.
//! - An enum record is `{u32 name, u32 signature, 8 × 0xEE, u32 count, u32
//!   zero}`, then `{u64 value, u32 name, u32 zero}` per value.
//! - A block whose type is one structure's name holds that structure's
//!   records, `size` bytes each. Any other block is a value pool.
//! - A reference is a `u64` of `(byte offset within the block << 20) | block`,
//!   the block counted from one. Zero is null.
//! - An array is `{u64 reference, u16 length, u16 capacity, u32 zero}` and a
//!   map is `{u64 one, u64 reference, u16 length, u16 capacity, u32 zero}`.
//!   Both name their element, or their key and value, by index into the owning
//!   structure's field list, and the referenced block holds the elements.
//!
//! Only type codes with an established width are read as values. Every other
//! field keeps its name, offset, type word, auxiliary word, storage extent and
//! bytes, and is reported as unresolved. A stored hash is never replaced by a
//! name: an enum value is reported beside the members it matched, and a field
//! name stays the hash the schema stores.
//!
//! Read limits, bounds checks and cycle checks apply to the whole document, so
//! hostile input cannot make the decoder allocate more than [`Limits::nodes`]
//! values or nest deeper than [`Limits::depth`] levels.

use std::collections::HashMap;
use std::fmt;

use super::{Error as FramingError, Family, Section, parse as parse_framing};

/// A structure record is this many bytes.
const STRUCTURE_LEN: usize = 32;
/// A field record is this many bytes.
const FIELD_LEN: usize = 16;
/// An enum record is this many bytes.
const ENUM_LEN: usize = 24;
/// An enum value record is this many bytes.
const ENUM_VALUE_LEN: usize = 16;
/// A block record is `(type, length)` followed by eight `0xAA` bytes.
const BLOCK_RECORD_LEN: usize = 16;
/// The block area starts this many bytes after the `PSIN` header, before the
/// block lengths are counted.
const DATA_AREA_START: usize = 16;
/// The marker every structure record carries where the resource form stores a
/// pointer.
const STRUCTURE_MARKER: [u8; 8] = [0xAA; 8];
/// The marker every enum record carries.
const ENUM_MARKER: [u8; 8] = [0xEE; 8];
/// A field named this describes an array or map element rather than storage.
const DESCRIPTOR_NAME: u32 = 0x100;

/// The largest structure table a container may declare.
pub const MAX_STRUCTURES: usize = 1 << 14;
/// The largest field count a schema may declare.
pub const MAX_FIELDS: usize = 1 << 18;
/// The largest enum table a container may declare.
pub const MAX_ENUMS: usize = 1 << 14;
/// The largest enum value count a table may declare.
pub const MAX_ENUM_VALUES: usize = 1 << 20;

// Type codes with an established width. Anything else is reported, not read.
const TYPE_BOOL: u16 = 0x01;
const TYPE_STRUCTURE: u16 = 0x05;
const TYPE_REFERENCE: u16 = 0x07;
const TYPE_U64: u16 = 0x08;
const TYPE_I8: u16 = 0x10;
const TYPE_U8: u16 = 0x11;
const TYPE_I16: u16 = 0x12;
const TYPE_U16: u16 = 0x13;
const TYPE_U32: u16 = 0x15;
const TYPE_I32: u16 = 0x16;
const TYPE_F16: u16 = 0x20;
const TYPE_F32: u16 = 0x21;
const TYPE_VEC3_12: u16 = 0x32;
const TYPE_VEC3_16: u16 = 0x33;
const TYPE_VEC4: u16 = 0x34;
const TYPE_STRING: u16 = 0x44;
const TYPE_HASH32: u16 = 0x4a;
const TYPE_HASH64: u16 = 0x4d;
const TYPE_ID64: u16 = 0x4f;
const TYPE_INLINE_ARRAY: u16 = 0x50;
const TYPE_ARRAY: u16 = 0x52;
const TYPE_ARRAY_LENGTH_FIRST: u16 = 0x5c;
const TYPE_ENUM8: u16 = 0x60;
const TYPE_ENUM16: u16 = 0x61;
const TYPE_ENUM32: u16 = 0x62;
const TYPE_BITSET8: u16 = 0x63;
const TYPE_BITSET16: u16 = 0x64;
const TYPE_BITSET: u16 = 0x65;
const TYPE_BITSET64: u16 = 0x68;
const TYPE_MAP: u16 = 0x71;
const TYPE_MAP_CAPACITY_FIRST: u16 = 0x73;
const TYPE_MAP_LENGTH_FIRST: u16 = 0x75;
const TYPE_INLINE_ARRAY_2: u16 = 0x53;
const TYPE_INLINE_ARRAY_3: u16 = 0x54;

/// The stored width of a type code, when it is established. `upper` is the
/// type word's qualifier.
pub fn type_width(code: u16, upper: u16) -> Option<u32> {
    Some(match code {
        TYPE_BOOL | TYPE_I8 | TYPE_U8 | TYPE_ENUM8 => 1,
        TYPE_I16 | TYPE_U16 | TYPE_F16 | TYPE_ENUM16 => 2,
        TYPE_U32 | TYPE_I32 | TYPE_F32 | TYPE_HASH32 | TYPE_ENUM32 => 4,
        TYPE_U64 | TYPE_HASH64 | TYPE_REFERENCE => 8,
        TYPE_ID64 => match upper {
            0x0f => 16,
            0x05 => 8,
            _ => return None,
        },
        TYPE_VEC3_12 => 12,
        TYPE_VEC3_16
        | TYPE_VEC4
        | TYPE_STRING
        | TYPE_INLINE_ARRAY
        | TYPE_ARRAY
        | TYPE_ARRAY_LENGTH_FIRST
        | TYPE_MAP_LENGTH_FIRST
        | TYPE_MAP_CAPACITY_FIRST => 16,
        TYPE_MAP => 24,
        _ => return None,
    })
}

/// A width established for a type whose value this decoder does not interpret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpaqueWidth {
    pub width: u32,
    pub evidence: WidthEvidence,
}

/// The stored width of a type code whose value is not interpreted, when the
/// examined population establishes one.
///
/// Every width here was measured over every metadata document of `data.rpf` on
/// 2026-11-30, and the measurement has three parts per type word: the extent the
/// schema gives each field of that type, whether that extent is the width or is
/// wider, and whether the bytes past the width are zero. In every type word
/// below, no field's extent is narrower than the width, and every field whose
/// extent is wider has an all-zero tail. The wider slot is therefore the value
/// plus padding, and the width is the value's.
///
/// - `0x14` is four bytes: 41,367 of its fields have a wider extent and every
///   one of those tails is zero; the other 223,974 have a four-byte extent.
/// - `0x0c` is four bytes: all 23,076 fields have a wider extent and every tail
///   is zero, so the four-byte value is established by the tails alone.
/// - `0x30` is eight (578 wider tails, all zero), `0x31` is sixteen (no wider
///   slot), `0x35` is forty-eight, `0x36` is sixty-four, `0x17` is eight,
///   `0x0d` and `0x40` and `0x76` are sixteen, `0x4b` is four, `0x5a` is eight
///   (16,845 wider tails, all zero).
/// - A composite code whose low byte is `0x4d` is four bytes and one whose low
///   byte is `0x4f` is eight, in every observed occurrence (`0x0e4d`, `0x044d`,
///   `0x084d`, `0x124d`, `0x1d4d`, `0x1e4d`, `0x0f4d`; `0x014f`, `0x024f`,
///   `0x034f`, `0x054f`, `0x064f`, `0x074f`, `0x0f4f`). What the byte above the
///   low one selects is not established, so the rule covers the observed pairs:
///   a composite code whose byte is one of those is read at that width, and any
///   other composite code is unresolved rather than assumed.
///
/// A width here is a boundary, not a meaning: the bytes are kept and reported
/// as opaque. Nothing is read as an integer, a hash or a float on this basis,
/// and no float or vector is claimed for `0x30` or `0x31` even though their
/// widths are what two and four single-precision floats occupy.
pub fn opaque_width(code: u16, upper: u16) -> Option<OpaqueWidth> {
    let _ = upper;
    let family = code & 0xff;
    let group = (code >> 8) as u8;
    let (width, evidence) = match code {
        0x14 | 0x0c | 0x4b => (4, WidthEvidence::Population),
        0x30 | 0x17 | 0x5a => (8, WidthEvidence::Population),
        0x31 | 0x0d | 0x40 | 0x76 => (16, WidthEvidence::Population),
        0x35 => (48, WidthEvidence::Population),
        0x36 => (64, WidthEvidence::Population),
        _ if group != 0
            && family == 0x4d
            && matches!(group, 0x04 | 0x08 | 0x0e | 0x0f | 0x12 | 0x1d | 0x1e) =>
        {
            (4, WidthEvidence::Population)
        }
        _ if group != 0
            && family == 0x4f
            && matches!(group, 0x01 | 0x02 | 0x03 | 0x05 | 0x06 | 0x07 | 0x0f) =>
        {
            (8, WidthEvidence::Population)
        }
        _ => return None,
    };
    Some(OpaqueWidth { width, evidence })
}

/// The byte width of one lane of a bit set type: `0x63` one, `0x64` two,
/// `0x65` four, `0x68` eight. The qualifier is the declared bit count and the
/// storage is that count rounded up to whole lanes.
///
/// The lane is established by the field extents of the population: a
/// qualifier of 8 in `0x63` occupies one byte in 31,081 fields and the wider
/// slots are zero past it; qualifier 16 in `0x64` occupies two bytes; qualifier
/// 52 in `0x68` occupies eight; qualifier 12 in `0x65` occupies four. A
/// qualifier of zero declares no count and establishes no width.
pub fn bitset_lane(code: u16) -> Option<u32> {
    Some(match code {
        TYPE_BITSET8 => 1,
        TYPE_BITSET16 => 2,
        TYPE_BITSET => 4,
        TYPE_BITSET64 => 8,
        _ => return None,
    })
}

/// The stored width of a bit set: the declared bit count rounded up to whole
/// lanes of [`bitset_lane`] bytes.
pub fn bitset_width(code: u16, upper: u16) -> Option<u32> {
    let lane = bitset_lane(code)?;
    match upper {
        0 => None,
        bits => {
            let lane_bits = lane * 8;
            Some(u32::from(bits).div_ceil(lane_bits) * lane)
        }
    }
}

/// The element width a block's type establishes, and how strong that claim is.
///
/// A block's type is not a field's type. The two vocabularies share values but
/// not meanings — `0x10` is a text pool here and one byte there, `0x16` is a
/// 64-bit word here and four bytes there — so a pool's width is read from this
/// table, never from [`type_width`] alone.
///
/// Divisibility is a necessary check, not a proof: a wrong width can divide
/// every stored block length. Each entry therefore states what its claim rests
/// on, and the strength is reported beside the width:
///
/// - [`WidthEvidence::Verified`]: the element layout was checked on every
///   element of every block of that type. Only `0x5c` meets that bar: every
///   stored element is a header whose fields agree with each other, and every
///   reference it states binds a span inside the block it names.
/// - [`WidthEvidence::FieldWidth`]: the field type table assigns the same code
///   this width, and every stored block length divides by it. `0x01` is one
///   byte here and in the field table; that 2,895 headers of one resource tile
///   such a pool at a stride of one byte corroborates the width on the
///   population, but nothing re-checks it per block, and at width 1 the
///   alignment test cannot fail.
/// - [`WidthEvidence::Divisor`]: the field table assigns the same code another
///   width or none, so the width is only the divisor of every stored length.
///   `0x4d` is 4 here and 8 in a record; `0x31`, `0x17` and `0x42` carry no
///   field width this table accepts, and `0x4f` takes its 16 and 8 only where
///   the field table states them, with qualifier `0` read from the divisor.
///
/// A block whose length is not a whole number of elements is not read as that
/// pool. That does not make a wrong entry safe: a wrong width can divide every
/// stored length and still report the wrong element count, which is why the
/// evidence is reported beside the width and why a pool whose value is not read
/// keeps its bytes.
pub fn pool_element_width(id: u32) -> Option<PoolWidth> {
    let code = (id & 0xffff) as u16;
    let upper = (id >> 16) as u16;
    let (width, evidence) = match code {
        TYPE_BOOL => (1, WidthEvidence::FieldWidth),
        TYPE_U8 => (1, WidthEvidence::FieldWidth),
        TYPE_ENUM16 => (2, WidthEvidence::FieldWidth),
        TYPE_U32 | TYPE_F32 => (4, WidthEvidence::FieldWidth),
        TYPE_U64 => (8, WidthEvidence::FieldWidth),
        TYPE_VEC3_12 => (12, WidthEvidence::FieldWidth),
        TYPE_VEC4 | TYPE_STRING | TYPE_ARRAY => (16, WidthEvidence::FieldWidth),
        // Three components in a 16-byte slot, the same width the field table
        // states for the three-component form.
        TYPE_VEC3_16 => (16, WidthEvidence::FieldWidth),
        // Two single-precision floats: 38,291 fields occupy eight bytes and the
        // 578 wider slots are zero past eight.
        0x30 => (8, WidthEvidence::Population),
        // The record form stores 8-byte elements of this code and the pool form
        // stores 4: four of the twelve stored blocks are not divisible by 8.
        TYPE_HASH64 => (4, WidthEvidence::Divisor),
        // The field table states a width only for two qualifiers; the stored
        // pools carry qualifier 0, where only the divisor of their lengths is
        // evidence.
        TYPE_ID64 => match upper {
            0x0f => (16, WidthEvidence::FieldWidth),
            0x05 => (8, WidthEvidence::FieldWidth),
            0 => (8, WidthEvidence::Divisor),
            _ => return None,
        },
        // Four single-precision floats. What the four components mean is not
        // established; the 16 bytes are.
        0x31 => (16, WidthEvidence::Population),
        // Not in the field table. 326 blocks in the scanned rows of packs.rpf
        // and one in data.rpf divide by 8 and not by 16 (15,960 bytes is not),
        // and the block examined holds 8-byte values.
        0x17 => (8, WidthEvidence::Divisor),
        // The reference width the record form states, taken as the pool's.
        0x42 => (8, WidthEvidence::Divisor),
        // The array-header layout, verified field by field below.
        TYPE_ARRAY_LENGTH_FIRST => (16, WidthEvidence::Verified),
        _ => return None,
    };
    Some(PoolWidth { width, evidence })
}

/// A pool's element width and how it was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolWidth {
    pub width: u32,
    pub evidence: WidthEvidence,
}

impl PoolWidth {
    pub fn name(self) -> &'static str {
        self.evidence.name()
    }
}

/// What a pool width rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidthEvidence {
    /// Array spans tile the pool at this stride, or the element layout was
    /// checked field by field.
    Verified,
    /// The field type table assigns this code the same width.
    FieldWidth,
    /// The target block's own type is a pool type this decoder already reads
    /// at this stride, and the element type states no width of its own.
    PoolType,
    /// Only the divisor of every stored block length supports this width.
    Divisor,
    /// The width is established by every field of that type in the examined
    /// population: the dominant extent is that width, and in every field whose
    /// extent is wider the bytes past it are zero, so the wider slot is the
    /// value plus padding. This is evidence about storage, not about meaning.
    Population,
}

impl WidthEvidence {
    pub fn name(self) -> &'static str {
        match self {
            WidthEvidence::Verified => "verified",
            WidthEvidence::FieldWidth => "fieldWidth",
            WidthEvidence::PoolType => "poolType",
            WidthEvidence::Divisor => "divisor",
            WidthEvidence::Population => "population",
        }
    }
}

/// A block's type and length, and the stride its own type establishes, so a
/// reference into it can be checked. `stride` is `None` when the block's type
/// fixes no element width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockSpan {
    pub id: u32,
    pub len: u32,
    pub stride: Option<u32>,
}

/// Why a block was not read as a pool of its type's elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolRefusal {
    /// The type establishes no element width at all.
    NoWidth,
    /// The width is established and the block is not a whole number of
    /// elements: the width is contradicted by this block.
    NotWholeElements { width: u32, len: usize },
    /// The element count does not fit the reported `u32`.
    TooManyElements,
}

impl PoolRefusal {
    /// The stable category, for aggregation.
    pub fn category(&self) -> &'static str {
        match self {
            PoolRefusal::NoWidth => "no_element_width",
            PoolRefusal::NotWholeElements { .. } => "not_whole_elements",
            PoolRefusal::TooManyElements => "too_many_elements",
        }
    }
}

impl fmt::Display for PoolRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PoolRefusal::NoWidth => f.write_str("the type establishes no element width"),
            PoolRefusal::NotWholeElements { width, len } => write!(
                f,
                "the block's {len} bytes are not whole {width}-byte elements, which contradicts the width"
            ),
            PoolRefusal::TooManyElements => {
                f.write_str("the element count overflows a 32-bit count")
            }
        }
    }
}

/// Why an array's elements, or a map's entries, were not read.
///
/// [`ContainerFaultKind`] is the stable category a report aggregates by;
/// `detail` carries the numbers of the one occurrence, which no two
/// occurrences need share. A report MUST NOT group by `detail`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerFault {
    pub kind: ContainerFaultKind,
    pub detail: String,
}

impl ContainerFault {
    pub fn new(kind: ContainerFaultKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    /// The stable category, for aggregation.
    pub fn category(&self) -> &'static str {
        self.kind.category()
    }
}

impl fmt::Display for ContainerFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.category(), self.detail)
    }
}

/// The stable category of a [`ContainerFault`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFaultKind {
    /// The header states elements and its reference word is zero.
    NullReference,
    /// The reference names a block the block table does not hold.
    BlockOutsideTable,
    /// The offset the reference states lies past the target block.
    OffsetPastBlock,
    /// The element, key or value descriptor index names no descriptor field.
    DescriptorMissing,
    /// The element type has no established width and no reader.
    ElementTypeUndecoded,
    /// The element descriptor names no structure the schema defines once.
    ElementStructureUnknown,
    /// The count the descriptor states does not fit the target block at the
    /// established element width.
    SpanPastBlock,
    /// The span's offset is not on an element boundary of its stride.
    OffsetMisaligned,
    /// The target block holds something other than what the descriptor names.
    TargetTypeMismatch,
    /// The two length words differ where every observed header states them
    /// equal.
    LengthCapacityDiffer,
    /// The word after the lengths is not zero.
    TrailingWordNonZero,
    /// A read limit refused the read.
    BudgetRefused,
}

impl ContainerFaultKind {
    /// Every category, in the order a report lists them.
    pub const ALL: [ContainerFaultKind; ContainerFaultKind::COUNT] = [
        ContainerFaultKind::NullReference,
        ContainerFaultKind::BlockOutsideTable,
        ContainerFaultKind::OffsetPastBlock,
        ContainerFaultKind::DescriptorMissing,
        ContainerFaultKind::ElementTypeUndecoded,
        ContainerFaultKind::ElementStructureUnknown,
        ContainerFaultKind::SpanPastBlock,
        ContainerFaultKind::OffsetMisaligned,
        ContainerFaultKind::TargetTypeMismatch,
        ContainerFaultKind::LengthCapacityDiffer,
        ContainerFaultKind::TrailingWordNonZero,
        ContainerFaultKind::BudgetRefused,
    ];

    /// How many categories there are.
    pub const COUNT: usize = 12;

    /// The index of this category in [`ContainerFaultKind::ALL`].
    pub fn index(self) -> usize {
        ContainerFaultKind::ALL
            .iter()
            .position(|kind| *kind == self)
            .expect("every category is listed")
    }

    pub fn category(self) -> &'static str {
        match self {
            ContainerFaultKind::NullReference => "null_reference",
            ContainerFaultKind::BlockOutsideTable => "block_outside_table",
            ContainerFaultKind::OffsetPastBlock => "offset_past_block",
            ContainerFaultKind::DescriptorMissing => "descriptor_missing",
            ContainerFaultKind::ElementTypeUndecoded => "element_type_undecoded",
            ContainerFaultKind::ElementStructureUnknown => "element_structure_unknown",
            ContainerFaultKind::SpanPastBlock => "span_past_block",
            ContainerFaultKind::OffsetMisaligned => "offset_misaligned",
            ContainerFaultKind::TargetTypeMismatch => "target_type_mismatch",
            ContainerFaultKind::LengthCapacityDiffer => "length_capacity_differ",
            ContainerFaultKind::TrailingWordNonZero => "trailing_word_non_zero",
            ContainerFaultKind::BudgetRefused => "budget_refused",
        }
    }
}

/// A block's content, the number of elements it holds, and — when a header pool
/// could not be read as headers — why, so the caller can report the demotion
/// instead of hiding it.
pub type PoolRead = (Content, u32, Option<String>);

/// Reads a block whose type establishes an element width.
///
/// `block` answers a block number's type, length and stride. An array header's
/// reference has to state a span that fits inside the block it names: an offset
/// alone is not enough, because `count` elements of the target's stride may run
/// past its end.
pub fn element_pool(
    id: u32,
    bytes: &[u8],
    limit: usize,
    block: &dyn Fn(u32) -> Option<BlockSpan>,
) -> Result<PoolRead, PoolRefusal> {
    let code = (id & 0xffff) as u16;
    let upper = (id >> 16) as u16;
    let width = pool_element_width(id).ok_or(PoolRefusal::NoWidth)?;
    let stride = width.width as usize;
    if stride == 0 {
        return Err(PoolRefusal::NoWidth);
    }
    if !bytes.len().is_multiple_of(stride) {
        return Err(PoolRefusal::NotWholeElements {
            width: width.width,
            len: bytes.len(),
        });
    }
    let total = u32::try_from(bytes.len() / stride).map_err(|_| PoolRefusal::TooManyElements)?;
    let count = (total as usize).min(limit);
    let decoded = &bytes[..count * stride];
    let mut note = None;
    let content = if code == TYPE_ARRAY_LENGTH_FIRST {
        // A header pool that cannot be read as headers is kept as stored, and
        // the reason travels back so the caller can report it.
        let headers = match array_headers(decoded) {
            Ok(headers) => match headers_bind(&headers, block) {
                Ok(()) => Some(headers),
                Err(reason) => {
                    note = Some(reason);
                    None
                }
            },
            Err(reason) => {
                note = Some(reason);
                None
            }
        };
        match headers {
            Some(headers) => Content::ArrayHeaders {
                code,
                total,
                evidence: width.evidence,
                headers,
            },
            None => Content::Words {
                code,
                width: width.width,
                total,
                evidence: width.evidence,
                bytes: decoded.to_vec(),
            },
        }
    } else if let Some(entries) = element_scalars(decoded, code, upper, width.width) {
        Content::Elements {
            code,
            width: width.width,
            total,
            evidence: width.evidence,
            entries,
        }
    } else {
        Content::Words {
            code,
            width: width.width,
            total,
            evidence: width.evidence,
            bytes: decoded.to_vec(),
        }
    };
    Ok((content, total, note))
}

/// How many elements a block's content decoded.
pub fn element_count(content: &Content) -> usize {
    match content {
        Content::Elements { entries, .. } => entries.len(),
        Content::Words { bytes, width, .. } => {
            if *width == 0 {
                0
            } else {
                bytes.len() / *width as usize
            }
        }
        Content::ArrayHeaders { headers, .. } => headers.len(),
        Content::Records { records, .. } => records.len(),
        Content::Pool { entries, .. } => entries.len(),
        Content::Unsupported { .. } => 0,
    }
}

/// Reads every element as a scalar, or none of them. A one-byte pool whose
/// bytes are all zero or one is a boolean pool; anything else is a byte pool.
///
/// Only a code whose scalar reader reads exactly the pool's width is attempted,
/// so a pool width and a value reader cannot disagree: `0x4d` is a four-byte
/// pool and its scalar reader is eight bytes, so it is kept as stored.
fn element_scalars(bytes: &[u8], code: u16, upper: u16, width: u32) -> Option<Vec<Scalar>> {
    if code == TYPE_BOOL {
        return Some(if bytes.iter().all(|byte| *byte <= 1) {
            bytes.iter().map(|byte| Scalar::Bool(*byte == 1)).collect()
        } else {
            bytes.iter().map(|byte| Scalar::U8(*byte)).collect()
        });
    }
    let scalar_width = match code {
        TYPE_U8 => 1,
        TYPE_U32 | TYPE_F32 => 4,
        TYPE_U64 => 8,
        TYPE_VEC3_12 => 12,
        TYPE_VEC4 => 16,
        _ => return None,
    };
    if scalar_width != width || width == 0 {
        return None;
    }
    let width = width as usize;
    let mut entries = Vec::with_capacity(bytes.len() / width);
    for chunk in bytes.chunks_exact(width) {
        entries.push(read_scalar(chunk, 0, code, upper)?);
    }
    Some(entries)
}

/// The array headers a block holds, or why an element does not read as one.
///
/// Every observed header states the same count and capacity, and a null
/// reference only ever accompanies a zero count. Equality of the two length
/// words is a property of every observed header, not a proven invariant, so a
/// block that disagrees is demoted and the demotion is reported rather than the
/// block being called malformed.
fn array_headers(bytes: &[u8]) -> Result<Vec<ArrayHeader>, String> {
    if !bytes.len().is_multiple_of(16) {
        return Err(format!(
            "the block's {} bytes are not whole 16-byte headers",
            bytes.len()
        ));
    }
    let mut headers = Vec::with_capacity(bytes.len() / 16);
    for (index, chunk) in bytes.as_chunks::<16>().0.iter().enumerate() {
        let count = u32::from_le_bytes(chunk[0..4].try_into().expect("4 bytes"));
        let capacity = u32::from_le_bytes(chunk[4..8].try_into().expect("4 bytes"));
        let reference = u64::from_le_bytes(chunk[8..16].try_into().expect("8 bytes"));
        if count != capacity {
            return Err(format!(
                "header {index} states count {count} and capacity {capacity}"
            ));
        }
        if count > MAX_HEADER_ELEMENTS {
            return Err(format!(
                "header {index} states {count} elements, more than {MAX_HEADER_ELEMENTS}"
            ));
        }
        if reference == 0 && count != 0 {
            return Err(format!(
                "header {index} states {count} elements and names no reference"
            ));
        }
        headers.push(ArrayHeader {
            count,
            capacity,
            reference,
        });
    }
    Ok(headers)
}

/// The width an array's elements are read at, and what the width rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElementStride {
    pub width: u32,
    pub evidence: WidthEvidence,
    /// Whether the element descriptor's own type states the width. When it
    /// does not, the width is the target block's.
    pub from_descriptor: bool,
}

/// The stride an element descriptor's elements have in a block of `block_id`.
///
/// The block is where the bytes are, so its own type governs the stride: a
/// pool of `0x4d` stores four bytes an element where a `0x4d` field occupies
/// eight, and reading the array at the field's width would step through the
/// pool wrongly. The element descriptor's type decides only when the block
/// establishes no width of its own, which is the case of a block whose type
/// this decoder does not interpret. When neither states a width, the block's
/// pool kind is tried, and when none of the three does, the container is
/// refused as an element type with no established width.
///
/// Two claims follow from that order:
///
/// - The stride never contradicts the block's own element width, so a value is
///   never read across element boundaries.
/// - A value is read only when the type's own reader consumes exactly the
///   stride, so a `divisor`-grade width never becomes a scalar claim.
///
/// A stride is never inferred from `available` divided by `wanted`: that
/// equation has a solution for every divisor, and a block's length is not
/// evidence of the element size. A width that leaves the span short is
/// returned, so the caller reports a truncation rather than a different layout.
pub fn element_stride(word: u32, block_id: u32) -> Result<ElementStride, ContainerFault> {
    let code = word as u16;
    let upper = (word >> 16) as u16;
    if let Some(width) = pool_element_width(block_id) {
        return Ok(ElementStride {
            width: width.width,
            evidence: width.evidence,
            from_descriptor: false,
        });
    }
    if let Some(width) = type_width(code, upper) {
        return Ok(ElementStride {
            width,
            evidence: WidthEvidence::FieldWidth,
            from_descriptor: true,
        });
    }
    // A type whose stored width the population establishes but whose value it
    // does not: the elements are kept at that width, not refused.
    if let Some(width) = opaque_width(code, upper) {
        return Ok(ElementStride {
            width: width.width,
            evidence: width.evidence,
            from_descriptor: true,
        });
    }
    if let Some(stride) = PoolKind::of(block_id).and_then(|kind| kind.stride()) {
        return Ok(ElementStride {
            width: stride as u32,
            evidence: WidthEvidence::PoolType,
            from_descriptor: false,
        });
    }
    Err(ContainerFault::new(
        ContainerFaultKind::ElementTypeUndecoded,
        format!(
            "the element descriptor's type {code:#x} has no established width and block {block_id:#010x} establishes none"
        ),
    ))
}

/// The element width a block states, and the one its element type states, when
/// the two disagree. Nothing is refused for it, because the block is the
/// storage: the disagreement is reported so a schema that states another width
/// than its pool is visible.
pub fn stride_disagreement(word: u32, block_id: u32) -> Option<(u32, u32)> {
    let stated = type_width(word as u16, (word >> 16) as u16)?;
    let stored = pool_element_width(block_id)?.width;
    (stated != stored).then_some((stated, stored))
}

/// Reads `wanted` elements of `word` from `bytes`, which start at the span's
/// offset inside the target block, and returns at most `limit` of them.
///
/// The elements are read at the stride [`element_stride`] establishes. A type
/// whose reader consumes exactly that stride is read as values; every other
/// type keeps its bytes at that stride, so the element count is established
/// and the element value is not claimed.
pub fn read_span_elements(
    bytes: &[u8],
    word: u32,
    block_id: u32,
    wanted: usize,
    limit: usize,
    auxiliary: u32,
    bind: &mut dyn FnMut(u64) -> Reference,
) -> Result<ArrayElements, ContainerFault> {
    let stride = element_stride(word, block_id)?;
    // A span shorter than the header states is read as far as it goes; the
    // caller sees a shorter element list than the count and reports it.
    let available = bytes.len() / stride.width as usize;
    let count = wanted.min(available).min(limit);
    read_elements(bytes, word, &stride, count, auxiliary, bind)
}

/// The elements a span holds, at an established stride.
fn read_elements(
    bytes: &[u8],
    word: u32,
    stride: &ElementStride,
    count: usize,
    auxiliary: u32,
    bind: &mut dyn FnMut(u64) -> Reference,
) -> Result<ArrayElements, ContainerFault> {
    let width = stride.width as usize;
    let Some(body) = count.checked_mul(width).and_then(|len| bytes.get(..len)) else {
        return Err(ContainerFault::new(
            ContainerFaultKind::SpanPastBlock,
            format!(
                "{count} elements of {width} bytes leave the {} bytes the span reaches",
                bytes.len()
            ),
        ));
    };
    let code = word as u16;
    let upper = (word >> 16) as u16;
    if code == TYPE_REFERENCE && width == 8 {
        let mut links = Vec::with_capacity(count);
        for chunk in body.as_chunks::<8>().0 {
            links.push(bind(u64::from_le_bytes(*chunk)));
        }
        return Ok(ArrayElements::Reference { links });
    }
    if code == TYPE_HASH32 && width == 4 {
        return Ok(ArrayElements::Hash32 {
            values: read_words(body, 0, count),
        });
    }
    if (code == TYPE_ENUM32 && width == 4)
        || (code == TYPE_ENUM16 && width == 2)
        || (code == TYPE_ENUM8 && width == 1)
    {
        let values = (0..count)
            .map(|index| {
                let at = index * width;
                match width {
                    1 => u32::from(body[at]),
                    2 => u32::from(u16::from_le_bytes(
                        body[at..at + 2].try_into().expect("2 bytes"),
                    )),
                    _ => u32::from_le_bytes(body[at..at + 4].try_into().expect("4 bytes")),
                }
            })
            .collect();
        return Ok(ArrayElements::Enum32 {
            enumeration: auxiliary,
            values,
        });
    }
    if value_reader_width(code, upper) == Some(stride.width) {
        let mut values = Vec::with_capacity(count);
        for chunk in body.chunks_exact(width) {
            match read_scalar(chunk, 0, code, upper) {
                Some(value) => values.push(value),
                None => {
                    return Ok(ArrayElements::Kept {
                        code,
                        width: stride.width,
                        evidence: stride.evidence,
                        bytes: body.to_vec(),
                    });
                }
            }
        }
        return Ok(ArrayElements::Scalars { code, values });
    }
    Ok(ArrayElements::Kept {
        code,
        width: stride.width,
        evidence: stride.evidence,
        bytes: body.to_vec(),
    })
}

/// The bytes a scalar reader consumes for a code, when it has one.
///
/// This is the width [`read_scalar`] reads, and the two MUST agree: a field or
/// an element is only read as a value when the bytes the reader consumes are
/// exactly the bytes its width covers.
fn value_reader_width(code: u16, upper: u16) -> Option<u32> {
    Some(match code {
        TYPE_BOOL | TYPE_I8 | TYPE_U8 => 1,
        TYPE_I16 | TYPE_U16 | TYPE_F16 => 2,
        TYPE_U32 | TYPE_I32 | TYPE_F32 | TYPE_HASH32 => 4,
        TYPE_U64 | TYPE_HASH64 => 8,
        TYPE_ID64 if upper == 5 => 8,
        TYPE_VEC3_12 => 12,
        TYPE_VEC3_16 | TYPE_VEC4 => 16,
        _ => return None,
    })
}

/// Reads elements stored inside the record that declares them: an inline
/// array's bytes are the field's own storage, so the descriptor's width is the
/// only width in play.
pub fn read_inline_elements(
    bytes: &[u8],
    word: u32,
    count: usize,
    limit: usize,
    auxiliary: u32,
    bind: &mut dyn FnMut(u64) -> Reference,
) -> Result<ArrayElements, ContainerFault> {
    let code = word as u16;
    let upper = (word >> 16) as u16;
    // The descriptor's own width decides; a type whose width the population
    // establishes but whose value it does not keeps its elements at that width.
    let (width, evidence) = match type_width(code, upper) {
        Some(width) => (width, WidthEvidence::FieldWidth),
        None => match opaque_width(code, upper) {
            Some(width) => (width.width, width.evidence),
            None => {
                return Err(ContainerFault::new(
                    ContainerFaultKind::ElementTypeUndecoded,
                    format!("the element descriptor's type {code:#x} has no established width"),
                ));
            }
        },
    };
    let stride = ElementStride {
        width,
        evidence,
        from_descriptor: true,
    };
    let read = count.min(limit);
    read_elements(bytes, word, &stride, read, auxiliary, bind)
}

/// The element width a block's own type establishes, so a span into that block
/// can be checked. A text pool has no fixed stride, and a type with no width has
/// none either, so a span into one cannot be checked.
fn block_element_width(id: u32) -> Option<u32> {
    if let Some(kind) = PoolKind::of(id) {
        return kind.stride().map(|width| width as u32);
    }
    pool_element_width(id).map(|width| width.width)
}

/// Whether every header states a span that fits inside the block it names.
///
/// The span must end inside the block, start on an element boundary of the
/// target's stride, and the product of the count and the stride is checked, so
/// a large count or a reference with a high offset cannot wrap into a binding
/// one.
fn headers_bind(
    headers: &[ArrayHeader],
    block: &dyn Fn(u32) -> Option<BlockSpan>,
) -> Result<(), String> {
    for (index, header) in headers.iter().enumerate() {
        if header.reference == 0 {
            if header.count != 0 {
                return Err(format!(
                    "header {index} names no reference and states {} elements",
                    header.count
                ));
            }
            continue;
        }
        let number = (header.reference & 0xf_ffff) as u32;
        let offset = header.reference >> 20;
        let Some(span) = block(number) else {
            return Err(format!(
                "header {index} names block {number}, which the block table does not hold"
            ));
        };
        if offset > u64::from(span.len) {
            return Err(format!(
                "header {index} starts at {offset}, past block {number}'s {} bytes",
                span.len
            ));
        }
        let Some(stride) = span.stride.filter(|stride| *stride > 0) else {
            return Err(format!(
                "header {index} names block {number}, whose element width is not established"
            ));
        };
        if !offset.is_multiple_of(u64::from(stride)) {
            return Err(format!(
                "header {index} starts at {offset}, which is not a multiple of block {number}'s {stride}-byte elements"
            ));
        }
        let end = u64::from(header.count)
            .checked_mul(u64::from(stride))
            .and_then(|bytes| bytes.checked_add(offset));
        match end {
            Some(end) if end <= u64::from(span.len) => {}
            Some(end) => {
                return Err(format!(
                    "header {index} states {} elements of {stride} bytes at {offset}, which need {end} bytes of block {number}; it holds {}",
                    header.count, span.len
                ));
            }
            None => {
                return Err(format!("header {index}'s span overflows a 64-bit offset"));
            }
        }
    }
    Ok(())
}

/// The default read limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Values emitted across the whole document.
    pub nodes: usize,
    /// Structure and container nesting.
    pub depth: usize,
    /// Records decoded from one block.
    pub records: usize,
    /// Elements decoded from one pool, array or map.
    pub elements: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            nodes: 1 << 20,
            depth: 16,
            records: 1 << 18,
            elements: 1 << 18,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The bytes do not start with `PSIN`.
    NotPsin,
    /// The section framing or a pre-section grammar is broken.
    Framing(String),
    /// The container is a family this decoder does not read.
    Unsupported {
        family: &'static str,
        first_tag: String,
    },
    /// The schema, the block table or a value is inconsistent.
    Malformed(String),
    /// A read limit was reached.
    Limit(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotPsin => f.write_str("not a PSIN payload"),
            Error::Framing(reason) => write!(f, "PSIN framing: {reason}"),
            Error::Unsupported { family, first_tag } => write!(
                f,
                "the {family} family ({first_tag}) has no decoded structure here"
            ),
            Error::Malformed(reason) => f.write_str(reason),
            Error::Limit(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for Error {}

impl From<FramingError> for Error {
    fn from(err: FramingError) -> Self {
        match err {
            FramingError::NotPsin => Error::NotPsin,
            FramingError::Invalid(reason) => Error::Framing(reason),
        }
    }
}

fn malformed(reason: impl Into<String>) -> Error {
    Error::Malformed(reason.into())
}

/// What a value pool holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolKind {
    /// `0x10`: NUL-terminated ASCII.
    Text,
    /// `0x4a`: 32-bit hashes.
    Hash32,
    /// `7`: 64-bit reference words, not followed.
    Reference64,
    /// `0x14`: 32-bit words of no established meaning.
    Word32,
    /// `0x16`: 64-bit words of no established meaning.
    Word64,
    /// `0x33`: 16-byte words of no established meaning.
    Word128,
}

impl PoolKind {
    pub fn of(id: u32) -> Option<Self> {
        Some(match id {
            0x10 => PoolKind::Text,
            0x4a => PoolKind::Hash32,
            7 => PoolKind::Reference64,
            0x14 => PoolKind::Word32,
            0x16 => PoolKind::Word64,
            0x33 => PoolKind::Word128,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            PoolKind::Text => "text",
            PoolKind::Hash32 => "hash32",
            PoolKind::Reference64 => "reference64",
            PoolKind::Word32 => "word32",
            PoolKind::Word64 => "word64",
            PoolKind::Word128 => "word128",
        }
    }

    /// The element width; `None` for the variable-width text pool.
    pub fn stride(self) -> Option<usize> {
        Some(match self {
            PoolKind::Text => return None,
            PoolKind::Hash32 | PoolKind::Word32 => 4,
            PoolKind::Reference64 | PoolKind::Word64 => 8,
            PoolKind::Word128 => 16,
        })
    }

    /// Whether every element of this pool has an established meaning.
    pub fn decoded(self) -> bool {
        matches!(self, PoolKind::Text | PoolKind::Hash32)
    }
}

/// One stored value as the schema declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    /// The field-name hash.
    pub name: u32,
    /// The byte offset in the owning structure.
    pub offset: u32,
    /// The type code in the low 16 bits, its qualifier in the high 16.
    pub type_word: u32,
    /// An embedded structure's name, an enum's hash, or array and map
    /// descriptor indices.
    pub auxiliary: u32,
}

/// What a field's auxiliary word holds. The value is only a name hash for the
/// two name-bearing kinds, and only the decoder can say which kind a field has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuxiliaryKind {
    /// The name hash of the embedded structure the field stores.
    Structure,
    /// The name hash of the enumeration the field's value indexes.
    Enumeration,
    /// A pair of descriptor indices, low half for the key and high for the
    /// value. Not a hash.
    DescriptorIndices,
    /// A literal element count. Not a hash.
    Count,
    /// No established meaning for this type. Not a hash.
    Unused,
}

impl Field {
    pub fn code(&self) -> u16 {
        self.type_word as u16
    }

    /// What the auxiliary word holds, for the field's established type.
    ///
    /// Only an array or map *descriptor* field uses its auxiliary word for
    /// descriptor indices; a stored array or map names its element descriptor
    /// in the type word's qualifier, which is [`Field::upper`], and leaves the
    /// auxiliary word unread.
    pub fn auxiliary_kind(&self) -> AuxiliaryKind {
        match self.code() {
            TYPE_STRUCTURE => AuxiliaryKind::Structure,
            TYPE_ENUM8 | TYPE_ENUM16 | TYPE_ENUM32 | TYPE_BITSET8 | TYPE_BITSET16 | TYPE_BITSET
            | TYPE_BITSET64 => AuxiliaryKind::Enumeration,
            TYPE_INLINE_ARRAY | TYPE_INLINE_ARRAY_2 | TYPE_INLINE_ARRAY_3 => AuxiliaryKind::Count,
            TYPE_ARRAY | TYPE_ARRAY_LENGTH_FIRST => AuxiliaryKind::Unused,
            TYPE_MAP | TYPE_MAP_LENGTH_FIRST | TYPE_MAP_CAPACITY_FIRST if self.is_descriptor() => {
                AuxiliaryKind::DescriptorIndices
            }
            _ => AuxiliaryKind::Unused,
        }
    }

    pub fn upper(&self) -> u16 {
        (self.type_word >> 16) as u16
    }

    /// Whether this field describes an array or map element instead of storage.
    pub fn is_descriptor(&self) -> bool {
        self.name == DESCRIPTOR_NAME
    }

    /// The established width of the field's type.
    pub fn width(&self) -> Option<u32> {
        type_width(self.code(), self.upper())
    }
}

/// One structure of the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Structure {
    /// The structure's name hash. Generated helper structures are numbered
    /// from `0x100` instead of hashed.
    pub name: u32,
    /// A word stored beside the name that is not established as a length or a
    /// hash.
    pub signature: u32,
    /// `0x200`, `0x300` or `0x400`. The low byte marks generated helper types.
    pub flags: u32,
    /// The size of one record.
    pub size: u32,
    pub fields: Vec<Field>,
}

impl Structure {
    /// The end of `field`'s storage: the next named field's offset, or the end
    /// of the record. `None` when the offset lies outside the record, and for
    /// a descriptor, which occupies no storage of its own.
    pub fn extent(&self, field: &Field) -> Option<u32> {
        if field.is_descriptor() || field.offset >= self.size {
            return None;
        }
        let next = self
            .fields
            .iter()
            .filter(|other| !other.is_descriptor() && other.offset > field.offset)
            .map(|other| other.offset)
            .min()
            .unwrap_or(self.size);
        Some(next - field.offset)
    }

    /// The fields that occupy storage, in table order.
    pub fn stored_fields(&self) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(|field| !field.is_descriptor())
    }
}

/// One enum value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnumValue {
    pub value: u64,
    pub name: u32,
}

/// One enumeration of the `LENM` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enumeration {
    pub name: u32,
    /// A word stored beside the name of no established meaning.
    pub signature: u32,
    pub values: Vec<EnumValue>,
}

impl Enumeration {
    /// The members whose stored value equals `value`. A member stored as a
    /// sign-extended 32-bit value matches too.
    pub fn matches(&self, value: u32) -> impl Iterator<Item = &EnumValue> {
        let unsigned = u64::from(value);
        let signed = u64::from(value) | 0xffff_ffff_0000_0000;
        self.values
            .iter()
            .filter(move |member| member.value == unsigned || member.value == signed)
    }
}

/// A scalar with an established width and meaning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scalar {
    Bool(bool),
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    U32(u32),
    I32(i32),
    U64(u64),
    F16(f32),
    F32(f32),
    /// A field or identifier hash stored as a 32-bit word.
    Hash32(u32),
    /// A 64-bit hash or identifier.
    Hash64(u64),
    /// Three or four single-precision components.
    Vector {
        values: [f32; 4],
        count: u8,
    },
}

impl Scalar {
    pub fn type_name(&self) -> &'static str {
        match self {
            Scalar::Bool(_) => "bool",
            Scalar::I8(_) => "i8",
            Scalar::U8(_) => "u8",
            Scalar::I16(_) => "i16",
            Scalar::U16(_) => "u16",
            Scalar::U32(_) => "u32",
            Scalar::I32(_) => "i32",
            Scalar::U64(_) => "u64",
            Scalar::F16(_) => "f16",
            Scalar::F32(_) => "f32",
            Scalar::Hash32(_) => "hash32",
            Scalar::Hash64(_) => "hash64",
            Scalar::Vector { count: 3, .. } => "vec3",
            Scalar::Vector { .. } => "vec4",
        }
    }

    /// The 32-bit word behind a hash value.
    pub fn hash32(&self) -> Option<u32> {
        match *self {
            Scalar::Hash32(value) => Some(value),
            _ => None,
        }
    }
}

/// Where a reference points, when the target is a whole record of a block
/// whose type is one structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    /// The block, counted from one as the reference stores it.
    pub block: u32,
    /// The record's index in that block.
    pub record: u32,
    /// The record's byte offset in the block.
    pub offset: u32,
    /// The structure the target block holds.
    pub structure: u32,
}

/// Why a reference could not be bound to a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceFault {
    /// The block number is outside the block table.
    BlockOutside,
    /// The target block's type names no single structure.
    NoStructure,
    /// The offset is not a whole multiple of the structure's size, or the
    /// record it names runs past the block.
    NotARecord,
}

impl ReferenceFault {
    pub fn text(self) -> &'static str {
        match self {
            ReferenceFault::BlockOutside => "the reference names a block that does not exist",
            ReferenceFault::NoStructure => "the target block's type names no single structure",
            ReferenceFault::NotARecord => "the reference names no whole record of the target block",
        }
    }
}

/// One 64-bit reference word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reference {
    pub word: u64,
    /// `None` for the null reference and for a word that binds to no record.
    pub target: Option<Target>,
    pub fault: Option<ReferenceFault>,
}

impl Reference {
    pub fn is_null(&self) -> bool {
        self.word == 0
    }
}

/// A block and a byte range in it, without requiring the block to hold records.
/// Arrays, maps and pools name their target this way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    /// The block, counted from one as the reference stores it.
    pub block: u32,
    /// The byte offset in the block.
    pub offset: u32,
    /// The block's byte length.
    pub len: u32,
}

/// Where a `u64` word points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// The word is zero.
    Null,
    Located(Location),
    Fault(ReferenceFault),
}

/// The header of an array or a map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub word: u64,
    pub resolution: Resolution,
    /// The count word: the element count of an array, the entry count of a map.
    pub count: u32,
    /// The second length word. Equal to `count` in every observed array; a
    /// `0x75` map states its bucket count here, so the two words differ there
    /// and must not be conflated.
    pub capacity: u32,
    /// The word after the lengths of a `0x52` array or a `0x71` map. Zero in
    /// every observed header.
    pub tail: u32,
    /// The leading word of a `0x71` map, which is one in every observed map.
    /// `None` for the layouts that have no leading word.
    pub leading: Option<u64>,
    /// Which header layout the type code uses.
    pub layout: SpanLayout,
}

/// The header layout an array or map type code uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanLayout {
    /// `{u64 reference, u16 length, u16 capacity, u32 zero}`: `0x52`.
    ReferenceFirst,
    /// `{u32 length, u32 capacity, u64 reference}`: `0x5c`.
    LengthFirst,
    /// `{u32 length, u32 bucket count, u64 reference}`: `0x75`. The second
    /// word is not a capacity and is never compared with the length.
    LengthBuckets,
    /// `{u32 first word, u32 length, u64 reference}`: `0x73`. The first word is
    /// the same in every non-empty observed map and is not established as a
    /// capacity, so the length is not compared with it.
    CapacityFirst,
    /// `{u64 one, u64 reference, u16 length, u16 capacity, u32 zero}`: `0x71`.
    MapLeading,
    /// The elements are stored in the record itself: `0x50` only. `0x53` and
    /// `0x54` are reported unread; see [`read_value`].
    Inline,
}

impl SpanLayout {
    /// Whether the second length word is a capacity the length may be checked
    /// against. The `0x75` bucket count and the `0x73` first word are not:
    /// neither is established as a bound on the entries.
    pub fn checks_capacity(self) -> bool {
        !matches!(self, SpanLayout::LengthBuckets | SpanLayout::CapacityFirst)
    }
}

/// One element of a structure array: a whole record, not expanded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordLink {
    pub index: u32,
    pub target: Target,
    /// Whether the record the link names was decoded. A link into a block that
    /// was not read, or past the records a cut read decoded, is still a link —
    /// the reference is valid — but the target record has no value to show.
    pub decoded: bool,
}

/// What an array's elements are.
#[derive(Debug, Clone, PartialEq)]
pub enum ArrayElements {
    Structure {
        structure: u32,
        stride: u32,
        links: Vec<RecordLink>,
    },
    /// Element records decoded in place, for an inline array.
    Records {
        records: Vec<Record>,
    },
    Reference {
        links: Vec<Reference>,
    },
    Hash32 {
        values: Vec<u32>,
    },
    /// Values of an established scalar type, read from the target block.
    Scalars {
        code: u16,
        values: Vec<Scalar>,
    },
    Enum32 {
        enumeration: u32,
        values: Vec<u32>,
    },
    /// Elements whose stride is established and whose values are not: the
    /// bytes are kept at that stride, so the element count is stated and no
    /// element value is claimed.
    Kept {
        code: u16,
        width: u32,
        evidence: WidthEvidence,
        bytes: Vec<u8>,
    },
    /// A container read to its full extent that holds nothing: its count is
    /// zero, so no element value exists to read, whatever the element
    /// descriptor's type is. The type word is kept, so an element type this
    /// decoder does not interpret stays visible instead of being reported as a
    /// value that was missed.
    Empty {
        word: u32,
    },
}

impl ArrayElements {
    /// How many elements were read.
    pub fn len(&self) -> usize {
        match self {
            ArrayElements::Structure { links, .. } => links.len(),
            ArrayElements::Records { records } => records.len(),
            ArrayElements::Reference { links } => links.len(),
            ArrayElements::Hash32 { values } => values.len(),
            ArrayElements::Scalars { values, .. } => values.len(),
            ArrayElements::Enum32 { values, .. } => values.len(),
            ArrayElements::Kept { bytes, width, .. } => {
                if *width == 0 {
                    0
                } else {
                    bytes.len() / *width as usize
                }
            }
            ArrayElements::Empty { .. } => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `structure`, `records`, `reference`, `hash32`, `scalars`, `enum32` or
    /// `kept`.
    pub fn kind(&self) -> &'static str {
        match self {
            ArrayElements::Structure { .. } => "structure",
            ArrayElements::Records { .. } => "records",
            ArrayElements::Reference { .. } => "reference",
            ArrayElements::Hash32 { .. } => "hash32",
            ArrayElements::Scalars { .. } => "scalars",
            ArrayElements::Enum32 { .. } => "enum32",
            ArrayElements::Kept { .. } => "kept",
            ArrayElements::Empty { .. } => "empty",
        }
    }
}

/// One array and what it resolved to.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayValue {
    pub span: Span,
    /// The index of the element descriptor in the owning structure's fields.
    pub descriptor: u16,
    pub elements: Result<ArrayElements, ContainerFault>,
}

/// A map and the block records its reference names.
#[derive(Debug, Clone, PartialEq)]
pub struct MapValue {
    pub span: Span,
    /// The index of the key descriptor in the owning structure's fields.
    pub key_descriptor: u16,
    /// The index of the value descriptor.
    pub value_descriptor: u16,
    /// The entry structure and where its records are, or why they could not be
    /// read.
    pub entries: Result<MapEntries, ContainerFault>,
}

/// A map's entries, as the records they are.
///
/// An entry is not a copy of a record: it is a record of the block the map
/// names. Reading the records again into the map would decode every value
/// inside them a second time, and a map stored in an entry record would expand
/// again every time it is reached, so the entries are links and the block
/// holds the values once.
#[derive(Debug, Clone, PartialEq)]
pub struct MapEntries {
    pub structure: u32,
    pub stride: u32,
    pub links: Vec<RecordLink>,
    /// The links whose target record was decoded, and those whose was not.
    pub available: usize,
    pub unavailable: usize,
}

/// One bit set.
///
/// The bytes are kept whole. The previous representation held one 64-bit word
/// and silently dropped the rest, which loses data for the 205-bit, 28-byte
/// bit set the population contains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitset {
    /// The stored bytes, in stored order: exactly the declared count in whole
    /// lanes of [`Bitset::lane`] bytes.
    pub bytes: Vec<u8>,
    /// The declared bit count, when the type word states one.
    pub bit_count: Option<u16>,
    /// The bytes the bits occupy.
    pub width: u32,
    /// The lane size in bytes: 1, 2, 4 or 8.
    pub lane: u32,
    pub enumeration: u32,
}

impl Bitset {
    /// The low 64 bits, for a reader that needs one word. A wider bit set keeps
    /// the rest in [`Bitset::bytes`].
    pub fn bits(&self) -> u64 {
        let mut word = [0u8; 8];
        let take = self.bytes.len().min(8);
        word[..take].copy_from_slice(&self.bytes[..take]);
        u64::from_le_bytes(word)
    }

    /// Whether the set needs more than one 64-bit word.
    pub fn is_wide(&self) -> bool {
        self.bytes.len() > 8
    }
}

/// A value whose type names an enum the table defines.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumValueMatch {
    pub value: u32,
    pub enumeration: u32,
    /// The members whose stored value equals `value`.
    pub matches: Vec<EnumValue>,
    /// Whether the table defines the enum at all.
    pub defined: bool,
}

/// A text value stored as a reference into a text block.
#[derive(Debug, Clone, PartialEq)]
pub struct TextValue {
    pub word: u64,
    pub resolution: Resolution,
    /// The string the reference names, or why none was read.
    pub text: Result<String, String>,
}

/// A field's value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Scalar(Scalar),
    Enum(EnumValueMatch),
    Structure(Box<Record>),
    Reference(Reference),
    Array(ArrayValue),
    Map(Box<MapValue>),
    Bitset(Bitset),
    /// A text reference into a text block.
    Text(TextValue),
    /// A text field: 16 bytes whose text storage is not established.
    TextSlot {
        raw: [u8; 16],
    },
    /// An array or map element, key or value descriptor. It describes the
    /// element's type and occupies no storage.
    Descriptor {
        code: u16,
        upper: u16,
        auxiliary: u32,
    },
    /// A field whose type this decoder does not read. The bytes of the storage
    /// the schema implies are kept, and `category` says why the value was not
    /// read: `no_established_width`, `storage_narrower_than_type`,
    /// `field_past_record` or `inline_array_not_decoded`.
    Unresolved {
        code: u16,
        upper: u16,
        auxiliary: u32,
        category: &'static str,
        raw: Vec<u8>,
    },
    /// A value whose stored width is established but whose meaning is not. The
    /// bytes are kept exactly; nothing is claimed about what they mean.
    /// `evidence` says what the width rests on.
    Opaque {
        code: u16,
        upper: u16,
        auxiliary: u32,
        width: u32,
        evidence: WidthEvidence,
        raw: Vec<u8>,
    },
}

impl Value {
    /// `scalar`, `enum`, `structure`, `reference`, `array`, `map`, `bitset`,
    /// `text`, `text_slot`, `descriptor` or `unresolved`.
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Scalar(_) => "scalar",
            Value::Enum(_) => "enum",
            Value::Structure(_) => "structure",
            Value::Reference(_) => "reference",
            Value::Array(_) => "array",
            Value::Map(_) => "map",
            Value::Bitset(_) => "bitset",
            Value::Text(_) => "text",
            Value::TextSlot { .. } => "text_slot",
            Value::Descriptor { .. } => "descriptor",
            Value::Unresolved { .. } => "unresolved",
            Value::Opaque { .. } => "opaque",
        }
    }
}

/// One field of one record.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldValue {
    pub field: Field,
    /// The storage the schema implies: from this field's offset to the next
    /// named field's.
    pub extent: Option<u32>,
    pub value: Value,
}

/// One record of a structure block.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// The record's byte offset in the container.
    pub offset: u32,
    pub structure: u32,
    pub fields: Vec<FieldValue>,
}

impl Record {
    /// The field with `name`, if the record has one.
    pub fn field(&self, name: u32) -> Option<&FieldValue> {
        self.fields.iter().find(|value| value.field.name == name)
    }
}

/// One element of a value pool.
#[derive(Debug, Clone, PartialEq)]
pub enum PoolEntry {
    Text(String),
    /// Bytes a text pool holds that are not UTF-8, kept as stored.
    Bytes(Vec<u8>),
    Hash32(u32),
    Word32(u32),
    Reference(u64),
    Word64(u64),
    Word128([u8; 16]),
}

/// A block's contents.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// Records of the structure the block's type names.
    Records {
        structure: u32,
        stride: u32,
        /// The records the block holds, and the ones that were decoded.
        total: u32,
        records: Vec<Record>,
    },
    Pool {
        kind: PoolKind,
        /// The elements the block holds, and the ones that were decoded.
        total: u32,
        entries: Vec<PoolEntry>,
    },
    /// A pool typed by a field code whose width the schema establishes. The
    /// resource form stores elements this way; the `PSIN` form stores them the
    /// same way, once the block type names a width.
    Elements {
        code: u16,
        width: u32,
        /// What the width claim rests on.
        evidence: WidthEvidence,
        /// The elements the block holds, and the ones that were decoded.
        total: u32,
        entries: Vec<Scalar>,
    },
    /// A pool whose element width is established and whose element values are
    /// not: the bytes are kept exactly as stored, in element order.
    Words {
        code: u16,
        width: u32,
        evidence: WidthEvidence,
        total: u32,
        /// The decoded prefix, `decoded * width` bytes long.
        bytes: Vec<u8>,
    },
    /// A pool of array headers: each element states a count, the same capacity,
    /// and the reference its elements start at. Every header of the block has
    /// to validate for the block to be read this way.
    ArrayHeaders {
        code: u16,
        evidence: WidthEvidence,
        total: u32,
        headers: Vec<ArrayHeader>,
    },
    /// The type names no structure and no known pool, or the block cannot be
    /// divided into records of its structure.
    ///
    /// `category` is the stable key a report aggregates by; `reason` carries the
    /// numbers of the one occurrence, which no two occurrences need share.
    Unsupported {
        category: &'static str,
        reason: String,
    },
}

impl Content {
    /// A block this decoder did not read, with the stable category of the
    /// refusal and the text of the one occurrence.
    pub fn unsupported(category: &'static str, reason: impl Into<String>) -> Self {
        Content::Unsupported {
            category,
            reason: reason.into(),
        }
    }
}

/// One stored array header: a count, the same capacity, and the reference the
/// elements start at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArrayHeader {
    pub count: u32,
    pub capacity: u32,
    pub reference: u64,
}

/// The largest element count an array header may state before the block stops
/// reading as a header pool.
pub const MAX_HEADER_ELEMENTS: u32 = 1 << 20;

/// One instance block.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// The block number a reference stores: counted from one.
    pub index: u32,
    /// The type word from the block table.
    pub id: u32,
    /// The block's byte offset in the container.
    pub offset: u32,
    pub len: u32,
    pub content: Content,
}

/// The metadata resource header the `LRSC` section copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The object type byte after `0DRP`. `0x7a` in every observed container.
    pub object_type: u8,
    /// The number of root objects the resource declares.
    pub roots: u32,
    pub structures: u16,
    pub enums: u16,
    pub blocks: u16,
}

/// A decoded container.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub structures: Vec<Structure>,
    pub enums: Vec<Enumeration>,
    pub blocks: Vec<Block>,
    pub header: Option<Header>,
    /// Whether a read limit cut the document short. A block, a pool, an array
    /// or a map with fewer values than it states is not a complete read, and
    /// the document says so here as well as in its notes.
    pub truncated: bool,
    /// What does not add up and what was not decoded.
    pub issues: Vec<String>,
}

impl Document {
    /// The structures no other structure embeds, in table order.
    pub fn roots(&self) -> Vec<u32> {
        let embedded: HashMap<u32, ()> = self
            .structures
            .iter()
            .flat_map(|structure| structure.fields.iter())
            .filter(|field| field.code() == TYPE_STRUCTURE)
            .map(|field| (field.auxiliary, ()))
            .collect();
        self.structures
            .iter()
            .map(|structure| structure.name)
            .filter(|name| !embedded.contains_key(name))
            .collect()
    }

    /// The structure the schema defines once under `name`, if it does.
    pub fn structure(&self, name: u32) -> Option<&Structure> {
        unique(&self.structures, name, |structure| structure.name)
    }

    /// The enumeration the table defines once under `name`, if it does.
    pub fn enumeration(&self, name: u32) -> Option<&Enumeration> {
        unique(&self.enums, name, |enumeration| enumeration.name)
    }

    /// Every structure defined under `name`.
    pub fn structures_named(&self, name: u32) -> impl Iterator<Item = &Structure> {
        self.structures
            .iter()
            .filter(move |structure| structure.name == name)
    }

    /// Records across every structure block.
    pub fn record_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|block| match &block.content {
                Content::Records { records, .. } => records.len(),
                _ => 0,
            })
            .sum()
    }

    /// Whether the copied header's counts match the decoded tables.
    pub fn header_matches(&self) -> Option<bool> {
        let header = self.header?;
        Some(
            usize::from(header.structures) == self.structures.len()
                && usize::from(header.enums) == self.enums.len()
                && usize::from(header.blocks) == self.blocks.len(),
        )
    }

    /// `decoded` when every block was read to its full extent and nothing in it
    /// was left unsupported; `partial` otherwise.
    ///
    /// One rule, stated here, so a view cannot claim more than the document
    /// holds. The rule is structural, and the container form applies the same
    /// one: a block read to its full extent counts even when its *values* were
    /// not read — an opaque pool, a demoted header pool and a field whose type
    /// has no width all keep their bytes and are reported by the counts. A note
    /// in `issues` records an anomaly; it does not change the verdict, and a
    /// pool whose decoded prefix is shorter than its element count does, because
    /// that block was not read whole.
    pub fn status(&self) -> &'static str {
        let mut records = 0usize;
        let mut decoded = 0usize;
        let mut unsupported = 0usize;
        let mut short = false;
        for block in &self.blocks {
            match &block.content {
                Content::Records {
                    total,
                    records: held,
                    ..
                } => {
                    records += *total as usize;
                    decoded += held.len();
                }
                Content::Pool { total, entries, .. } => {
                    short |= entries.len() < *total as usize;
                }
                Content::Elements { total, entries, .. } => {
                    short |= entries.len() < *total as usize;
                }
                Content::ArrayHeaders { total, headers, .. } => {
                    short |= headers.len() < *total as usize;
                }
                Content::Unsupported { .. } => unsupported += 1,
                Content::Words { .. } => {}
            }
        }
        let whole = decoded == records
            && unsupported == 0
            && !short
            && !self.truncated
            && self.header_matches() != Some(false);
        if whole { "decoded" } else { "partial" }
    }

    fn block(&self, number: u32) -> Option<&Block> {
        self.blocks.get(number.checked_sub(1)? as usize)
    }
}

fn unique<T>(items: &[T], name: u32, key: impl Fn(&T) -> u32) -> Option<&T> {
    let mut found = items.iter().filter(|item| key(item) == name);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Reads `payload` as an `LSCH`-family container.
pub fn decode(payload: &[u8]) -> Result<Document, Error> {
    decode_with(payload, Limits::default())
}

/// Reads `payload` under explicit read limits.
pub fn decode_with(payload: &[u8], limits: Limits) -> Result<Document, Error> {
    if !super::is_psin(payload) {
        return Err(Error::NotPsin);
    }
    let report = parse_framing(payload)?;
    if report.family != Family::Lsch {
        return Err(Error::Unsupported {
            family: report.family.name(),
            first_tag: report
                .sections
                .first()
                .map(|section| section.tag_text())
                .unwrap_or_default(),
        });
    }
    let body_len = report.first_offset as usize;
    if body_len > payload.len() {
        return Err(malformed("the PSIN section runs past the payload"));
    }
    let table = report
        .descriptors
        .as_ref()
        .ok_or_else(|| malformed("the block table does not solve"))?;
    if usize::from(table.count) == 0 || table.descriptors.len() != usize::from(table.count) {
        return Err(malformed(format!(
            "{} block counts fit the table, so the block layout is ambiguous",
            table.candidates.len()
        )));
    }

    let structures = read_section(&report.sections, b"LSCH")
        .map(|section| read_structures(payload, section))
        .transpose()?
        .unwrap_or_default();
    let enums = read_section(&report.sections, b"LENM")
        .map(|section| read_enumerations(payload, section))
        .transpose()?
        .unwrap_or_default();
    let header = read_section(&report.sections, b"LRSC")
        .map(|section| read_header(payload, section))
        .transpose()?
        .flatten();

    let mut issues = Vec::new();
    let mut layout = Vec::with_capacity(table.descriptors.len());
    let mut at = DATA_AREA_START
        .checked_add(table.descriptors.len() * BLOCK_RECORD_LEN)
        .ok_or_else(|| malformed("the block table is too long"))?;
    for (position, descriptor) in table.descriptors.iter().enumerate() {
        let len = descriptor.len as usize;
        let end = at
            .checked_add(len)
            .ok_or_else(|| malformed("a block length overflows"))?;
        if end > body_len {
            return Err(malformed(format!(
                "block {} spans {at:#x}..{end:#x}, past the PSIN section's {body_len:#x} bytes",
                position + 1
            )));
        }
        let padded = end
            .checked_add(15)
            .map(|value| value & !15)
            .ok_or_else(|| malformed("a block offset overflows"))?;
        if padded > body_len {
            return Err(malformed(format!(
                "block {} ends at {end:#x} and its alignment padding passes the section",
                position + 1
            )));
        }
        if payload[end..padded].iter().any(|&byte| byte != 0) {
            issues.push(format!(
                "the alignment padding after block {} is not zero",
                position + 1
            ));
        }
        layout.push((
            position as u32 + 1,
            descriptor.word,
            at as u32,
            descriptor.len,
        ));
        at = padded;
    }
    if at != body_len {
        return Err(malformed(format!(
            "the blocks end at {at:#x}, not at the PSIN section's {body_len:#x} bytes"
        )));
    }

    let mut document = Document {
        structures,
        enums,
        // Every block is described before any of them is decoded, because a
        // reference may name a block that comes later.
        blocks: layout
            .iter()
            .map(|&(index, id, offset, len)| Block {
                index,
                id,
                offset,
                len,
                content: Content::unsupported("not_decoded", "not decoded"),
            })
            .collect(),
        header,
        truncated: false,
        issues,
    };
    let mut budget = Budget {
        limits,
        nodes: 0,
        truncated: Vec::new(),
        issues: Vec::new(),
    };
    let mut contents = Vec::with_capacity(document.blocks.len());
    for block in &document.blocks {
        contents.push(read_block(
            payload,
            &document,
            block.index,
            block.id,
            block.offset,
            block.len,
            &mut budget,
        )?);
    }
    for (block, content) in document.blocks.iter_mut().zip(contents) {
        block.content = content;
    }
    mark_link_availability(&mut document.blocks);
    document.truncated = !budget.truncated.is_empty();
    document.issues.append(&mut budget.truncated);
    document.issues.append(&mut budget.issues);
    if document.header_matches() == Some(false) {
        let header = document.header.expect("checked");
        document.issues.push(format!(
            "the copied resource header counts {} structures, {} enums and {} blocks; the container holds {} structures, {} enums and {} blocks",
            header.structures,
            header.enums,
            header.blocks,
            document.structures.len(),
            document.enums.len(),
            document.blocks.len()
        ));
    }
    Ok(document)
}

fn read_section(sections: &[Section], tag: &[u8; 4]) -> Option<Section> {
    sections.iter().find(|section| &section.tag == tag).copied()
}

/// Marks every record link with whether its target record was decoded.
///
/// A link is valid when its reference binds; that says nothing about whether the
/// target block was read. This pass states the second fact, after every block's
/// content is known, so a link into an unsupported block, or past the records a
/// cut read decoded, is reported as unavailable instead of implying a value.
pub(crate) fn mark_link_availability(blocks: &mut [Block]) {
    let decoded = decoded_counts(blocks.iter().map(|block| &block.content));
    for block in blocks {
        mark_content_availability(&decoded, &mut block.content);
    }
}

/// The records each block decoded, indexed by block number minus one.
pub(crate) fn decoded_counts<'a>(contents: impl Iterator<Item = &'a Content>) -> Vec<usize> {
    contents
        .map(|content| match content {
            Content::Records { records, .. } => records.len(),
            _ => 0,
        })
        .collect()
}

/// Marks the links of one block's records with whether their target record was
/// decoded.
pub(crate) fn mark_content_availability(decoded: &[usize], content: &mut Content) {
    if let Content::Records { records, .. } = content {
        for record in records {
            mark_record_links(record, decoded);
        }
    }
}

fn mark_record_links(record: &mut Record, decoded: &[usize]) {
    for field in &mut record.fields {
        match &mut field.value {
            Value::Structure(inner) => mark_record_links(inner, decoded),
            Value::Array(array) => match &mut array.elements {
                Ok(ArrayElements::Structure { links, .. }) => {
                    for link in links {
                        link.decoded = link_target_decoded(link.target, decoded);
                    }
                }
                Ok(ArrayElements::Records { records }) => {
                    for inner in records {
                        mark_record_links(inner, decoded);
                    }
                }
                _ => {}
            },
            Value::Map(map) => {
                if let Ok(entries) = &mut map.entries {
                    let mut available = 0usize;
                    for link in &mut entries.links {
                        link.decoded = link_target_decoded(link.target, decoded);
                        if link.decoded {
                            available += 1;
                        }
                    }
                    entries.available = available;
                    entries.unavailable = entries.links.len() - available;
                }
            }
            _ => {}
        }
    }
}

fn link_target_decoded(target: Target, decoded: &[usize]) -> bool {
    target
        .block
        .checked_sub(1)
        .map(|index| index as usize)
        .and_then(|index| decoded.get(index))
        .is_some_and(|count| (target.record as usize) < *count)
}

fn body(payload: &[u8], section: Section) -> Result<&[u8], Error> {
    let start = section.offset as usize + 8;
    let end = start
        .checked_add(section.body_len() as usize)
        .ok_or_else(|| malformed("a section length overflows"))?;
    payload.get(start..end).ok_or_else(|| {
        malformed(format!(
            "the {} section runs past the payload",
            section.tag_text()
        ))
    })
}

fn read_structures(payload: &[u8], section: Section) -> Result<Vec<Structure>, Error> {
    let body = body(payload, section)?;
    let mut headers = Vec::new();
    let mut at = 0usize;
    let mut accounted = 0usize;
    while accounted < body.len() {
        let record = body
            .get(at..at + STRUCTURE_LEN)
            .ok_or_else(|| malformed(format!("the structure record at {at:#x} is truncated")))?;
        if record[16..24] != STRUCTURE_MARKER {
            return Err(malformed(format!(
                "the structure record at {at:#x} has no 0xAA marker"
            )));
        }
        let count = u16::from_le_bytes(record[30..32].try_into().expect("2 bytes"));
        accounted = accounted
            .checked_add(STRUCTURE_LEN + FIELD_LEN * usize::from(count))
            .ok_or_else(|| malformed("the field counts overflow"))?;
        if accounted > body.len() {
            return Err(malformed(format!(
                "the structure at {at:#x} declares {count} fields, past the schema's {} bytes",
                body.len()
            )));
        }
        if headers.len() >= MAX_STRUCTURES {
            return Err(Error::Limit(format!(
                "the schema declares more than {MAX_STRUCTURES} structures"
            )));
        }
        headers.push((
            u32::from_le_bytes(record[0..4].try_into().expect("4 bytes")),
            u32::from_le_bytes(record[4..8].try_into().expect("4 bytes")),
            u32::from_le_bytes(record[8..12].try_into().expect("4 bytes")),
            u32::from_le_bytes(record[24..28].try_into().expect("4 bytes")),
            count,
        ));
        at += STRUCTURE_LEN;
    }
    if accounted != body.len() {
        return Err(malformed("the structure records do not cover the schema"));
    }
    let mut structures = Vec::with_capacity(headers.len());
    let mut total = 0usize;
    for (name, signature, flags, size, count) in headers {
        total = total
            .checked_add(usize::from(count))
            .ok_or_else(|| malformed("the field counts overflow"))?;
        if total > MAX_FIELDS {
            return Err(Error::Limit(format!(
                "the schema declares more than {MAX_FIELDS} fields"
            )));
        }
        let mut fields = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let record = body
                .get(at..at + FIELD_LEN)
                .ok_or_else(|| malformed(format!("the field record at {at:#x} is truncated")))?;
            fields.push(Field {
                name: u32::from_le_bytes(record[0..4].try_into().expect("4 bytes")),
                offset: u32::from_le_bytes(record[4..8].try_into().expect("4 bytes")),
                type_word: u32::from_le_bytes(record[8..12].try_into().expect("4 bytes")),
                auxiliary: u32::from_le_bytes(record[12..16].try_into().expect("4 bytes")),
            });
            at += FIELD_LEN;
        }
        structures.push(Structure {
            name,
            signature,
            flags,
            size,
            fields,
        });
    }
    if at != body.len() {
        return Err(malformed("bytes follow the field records"));
    }
    Ok(structures)
}

fn read_enumerations(payload: &[u8], section: Section) -> Result<Vec<Enumeration>, Error> {
    let body = body(payload, section)?;
    let mut headers = Vec::new();
    let mut at = 0usize;
    let mut accounted = 0usize;
    while accounted < body.len() {
        let record = body
            .get(at..at + ENUM_LEN)
            .ok_or_else(|| malformed(format!("the enum record at {at:#x} is truncated")))?;
        if record[8..16] != ENUM_MARKER {
            return Err(malformed(format!(
                "the enum record at {at:#x} has no 0xEE marker"
            )));
        }
        let count = u32::from_le_bytes(record[16..20].try_into().expect("4 bytes"));
        accounted = accounted
            .checked_add(ENUM_LEN + ENUM_VALUE_LEN * count as usize)
            .ok_or_else(|| malformed("the enum value counts overflow"))?;
        if accounted > body.len() {
            return Err(malformed(format!(
                "the enum at {at:#x} declares {count} values, past the table's {} bytes",
                body.len()
            )));
        }
        if headers.len() >= MAX_ENUMS {
            return Err(Error::Limit(format!(
                "the table declares more than {MAX_ENUMS} enums"
            )));
        }
        headers.push((
            u32::from_le_bytes(record[0..4].try_into().expect("4 bytes")),
            u32::from_le_bytes(record[4..8].try_into().expect("4 bytes")),
            count,
        ));
        at += ENUM_LEN;
    }
    if accounted != body.len() {
        return Err(malformed("the enum records do not cover the table"));
    }
    let mut enums = Vec::with_capacity(headers.len());
    let mut total = 0usize;
    for (name, signature, count) in headers {
        total = total
            .checked_add(count as usize)
            .ok_or_else(|| malformed("the enum value counts overflow"))?;
        if total > MAX_ENUM_VALUES {
            return Err(Error::Limit(format!(
                "the table declares more than {MAX_ENUM_VALUES} enum values"
            )));
        }
        let mut values = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let record = body
                .get(at..at + ENUM_VALUE_LEN)
                .ok_or_else(|| malformed(format!("the enum value at {at:#x} is truncated")))?;
            values.push(EnumValue {
                value: u64::from_le_bytes(record[0..8].try_into().expect("8 bytes")),
                name: u32::from_le_bytes(record[8..12].try_into().expect("4 bytes")),
            });
            at += ENUM_VALUE_LEN;
        }
        enums.push(Enumeration {
            name,
            signature,
            values,
        });
    }
    if at != body.len() {
        return Err(malformed("bytes follow the enum values"));
    }
    Ok(enums)
}

fn read_header(payload: &[u8], section: Section) -> Result<Option<Header>, Error> {
    let body = body(payload, section)?;
    if body.len() < 0x40 || &body[0..4] != b"0DRP" {
        return Ok(None);
    }
    Ok(Some(Header {
        object_type: body[4],
        roots: u32::from_le_bytes(body[0x10..0x14].try_into().expect("4 bytes")),
        structures: u16::from_le_bytes(body[0x38..0x3a].try_into().expect("2 bytes")),
        enums: u16::from_le_bytes(body[0x3a..0x3c].try_into().expect("2 bytes")),
        blocks: u16::from_le_bytes(body[0x3c..0x3e].try_into().expect("2 bytes")),
    }))
}

/// Counts the values emitted so far and stops a document that would exceed its
/// limits.
struct Budget {
    limits: Limits,
    nodes: usize,
    truncated: Vec<String>,
    /// Anything else the read found and did not hide: a field whose storage is
    /// narrower than its type, an overlap, a descriptor that does not fit.
    issues: Vec<String>,
}

impl Budget {
    fn spend(&mut self, amount: usize) -> Result<(), Error> {
        let next = self
            .nodes
            .checked_add(amount)
            .ok_or_else(|| Error::Limit("the value count overflows".into()))?;
        if next > self.limits.nodes {
            // The budget is not charged for a read it refuses.
            return Err(Error::Limit(format!(
                "the container needs more than {} values",
                self.limits.nodes
            )));
        }
        self.nodes = next;
        Ok(())
    }

    /// The values this read may still emit.
    fn remaining(&self) -> usize {
        self.limits.nodes.saturating_sub(self.nodes)
    }

    fn note_truncated(&mut self, what: String) {
        self.truncated.push(what);
    }

    /// Records something the read found that is not a truncation.
    fn note(&mut self, what: String) {
        self.issues.push(what);
    }
}

fn read_block(
    payload: &[u8],
    document: &Document,
    index: u32,
    id: u32,
    offset: u32,
    len: u32,
    budget: &mut Budget,
) -> Result<Content, Error> {
    let start = offset as usize;
    let bytes = payload
        .get(start..start + len as usize)
        .ok_or_else(|| malformed(format!("the block at {offset:#x} runs past the payload")))?;
    if let Some(structure) = document.structure(id) {
        if structure.size == 0 {
            return Ok(Content::unsupported(
                "zero_record_size",
                format!("block {index} ({id:#010x}): the structure's record size is zero"),
            ));
        }
        if !len.is_multiple_of(structure.size) {
            return Ok(Content::unsupported(
                "not_whole_records",
                format!(
                    "block {index} of type {id:#010x}: the block's {len} bytes are not a whole number of {} byte records",
                    structure.size
                ),
            ));
        }
        let total = len / structure.size;
        // A block is cut by the budget that is left, so a document whose
        // earlier values used it reports a truncated block instead of failing
        // whole.
        let decoded = total.min(budget.remaining().min(budget.limits.records) as u32);
        budget.spend(decoded as usize)?;
        if decoded < total {
            budget.note_truncated(format!(
                "block {index} holds {total} records; the first {decoded} were decoded"
            ));
        }
        let mut records = Vec::with_capacity(decoded as usize);
        for index in 0..decoded {
            let record_at = offset + index * structure.size;
            records.push(read_record(
                payload,
                document,
                structure,
                record_at,
                budget,
                &mut Vec::new(),
                0,
            )?);
        }
        return Ok(Content::Records {
            structure: structure.name,
            stride: structure.size,
            total,
            records,
        });
    }
    let Some(kind) = PoolKind::of(id) else {
        // A block typed by a code whose element width is established: the same
        // reading the resource form uses, so a pool is not lost because the
        // container stores it rather than the resource.
        let span = |number: u32| {
            document.block(number).map(|block| BlockSpan {
                id: block.id,
                len: block.len,
                stride: block_element_width(block.id)
                    .or_else(|| document.structure(block.id).map(|structure| structure.size)),
            })
        };
        // The budget is what is left, so a pool is cut by the budget and says
        // so rather than failing the whole container. The per-pool element
        // limit still applies on its own.
        let left = budget.remaining().min(budget.limits.elements);
        match element_pool(id, bytes, left, &span) {
            Ok((content, total, note)) => {
                let decoded = element_count(&content);
                budget.spend(decoded)?;
                if let Some(note) = note {
                    budget.note(format!(
                        "block {index} ({id:#010x}) was kept as stored: {note}"
                    ));
                }
                if decoded < total as usize {
                    budget.note_truncated(format!(
                        "block {index} holds {total} elements; the first {decoded} were decoded"
                    ));
                }
                return Ok(content);
            }
            Err(refusal) => {
                return Ok(Content::unsupported(
                    refusal.category(),
                    format!("block {index} of type {id:#010x}: {refusal}"),
                ));
            }
        }
    };
    match reader_pool(bytes, kind, budget)? {
        TypedPool::Entries(total, entries) => Ok(Content::Pool {
            kind,
            total,
            entries,
        }),
        TypedPool::Refused(category, reason) => Ok(Content::unsupported(
            category,
            format!("block {index} of type {id:#010x}: {reason}"),
        )),
    }
}

/// What a typed pool's own bytes yielded, or why they did not divide into it.
enum TypedPool {
    Entries(u32, Vec<PoolEntry>),
    Refused(&'static str, String),
}

fn reader_pool(bytes: &[u8], kind: PoolKind, budget: &mut Budget) -> Result<TypedPool, Error> {
    if kind == PoolKind::Text {
        if bytes.is_empty() {
            return Ok(TypedPool::Entries(0, Vec::new()));
        }
        // A text pool is NUL-terminated strings. The bytes decide the claim: a
        // block that does not end with a NUL is not this layout. A part that is
        // valid UTF-8 is text; a part that is not is kept as bytes rather than
        // lossily decoded, so the text view never invents characters.
        if bytes[bytes.len() - 1] != 0 {
            return Ok(TypedPool::Refused(
                "text_not_terminated",
                "the block does not end with a NUL".to_string(),
            ));
        }
        // The final NUL terminates the last piece, so the count is the number of
        // NULs. Counting them costs no allocation; splitting first would allocate
        // one slice per terminator before the limit applied.
        let total = bytes.iter().filter(|&&byte| byte == 0).count();
        let count = total.min(budget.limits.elements);
        budget.spend(count)?;
        if count < total {
            budget.note_truncated(format!(
                "a text pool holds {total} entries; the first {count} were decoded"
            ));
        }
        let entries = bytes
            .split(|&byte| byte == 0)
            .take(count)
            .map(|piece| match std::str::from_utf8(piece) {
                Ok(text) => PoolEntry::Text(text.to_string()),
                Err(_) => PoolEntry::Bytes(piece.to_vec()),
            })
            .collect();
        return Ok(TypedPool::Entries(total as u32, entries));
    }
    let stride = kind.stride().expect("a sized pool has a stride");
    if !bytes.len().is_multiple_of(stride) {
        return Ok(TypedPool::Refused(
            "not_whole_elements",
            format!(
                "the block's {} bytes are not a whole number of {stride} byte elements",
                bytes.len()
            ),
        ));
    }
    let total = bytes.len() / stride;
    let count = total.min(budget.limits.elements);
    budget.spend(count)?;
    if count < total {
        budget.note_truncated(format!(
            "a {} pool holds {total} entries; the first {count} were decoded",
            kind.name()
        ));
    }
    let mut entries = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(stride).take(count) {
        entries.push(match kind {
            PoolKind::Hash32 => {
                PoolEntry::Hash32(u32::from_le_bytes(chunk.try_into().expect("4 bytes")))
            }
            PoolKind::Word32 => {
                PoolEntry::Word32(u32::from_le_bytes(chunk.try_into().expect("4 bytes")))
            }
            PoolKind::Reference64 => {
                PoolEntry::Reference(u64::from_le_bytes(chunk.try_into().expect("8 bytes")))
            }
            PoolKind::Word64 => {
                PoolEntry::Word64(u64::from_le_bytes(chunk.try_into().expect("8 bytes")))
            }
            PoolKind::Word128 => PoolEntry::Word128(chunk.try_into().expect("16 bytes")),
            PoolKind::Text => unreachable!("handled above"),
        });
    }
    Ok(TypedPool::Entries(total as u32, entries))
}

fn read_record(
    payload: &[u8],
    document: &Document,
    structure: &Structure,
    at: u32,
    budget: &mut Budget,
    active: &mut Vec<(u32, u32)>,
    depth: usize,
) -> Result<Record, Error> {
    let end = at
        .checked_add(structure.size)
        .ok_or_else(|| malformed("a record offset overflows"))?;
    if payload.get(at as usize..end as usize).is_none() {
        return Err(malformed(format!(
            "the record at {at:#x} runs past the container"
        )));
    }
    if depth > budget.limits.depth {
        return Err(Error::Limit(format!(
            "structures nest deeper than {} levels",
            budget.limits.depth
        )));
    }
    if active.contains(&(structure.name, at)) {
        return Err(malformed(format!("the structure at {at:#x} embeds itself")));
    }
    // An embedded record costs the same as a block's record, so one record that
    // embeds the same structures many times cannot multiply the work past the
    // document's budget. The container form spends the same node.
    if depth > 0 {
        budget.spend(1)?;
    }
    active.push((structure.name, at));
    let mut fields = Vec::with_capacity(structure.fields.len());
    for field in &structure.fields {
        let extent = structure.extent(field);
        let value = read_value(
            payload, document, structure, field, extent, at, budget, active, depth,
        )?;
        fields.push(FieldValue {
            field: *field,
            extent,
            value,
        });
    }
    active.pop();
    Ok(Record {
        offset: at,
        structure: structure.name,
        fields,
    })
}

#[allow(clippy::too_many_arguments)]
fn read_value(
    payload: &[u8],
    document: &Document,
    structure: &Structure,
    field: &Field,
    extent: Option<u32>,
    record_at: u32,
    budget: &mut Budget,
    active: &mut Vec<(u32, u32)>,
    depth: usize,
) -> Result<Value, Error> {
    let start = record_at
        .checked_add(field.offset)
        .ok_or_else(|| malformed("a field offset overflows"))?;
    let code = field.code();
    if field.is_descriptor() {
        return Ok(Value::Descriptor {
            code,
            upper: field.upper(),
            auxiliary: field.auxiliary,
        });
    }
    let Some(extent) = extent else {
        // A field whose offset lies outside the record has no storage of its
        // own. Reading from the offset would take the next record's bytes.
        budget.note(format!(
            "field {:#010x} of structure {:#010x} starts at {} and the record is {} bytes",
            field.name, structure.name, field.offset, structure.size
        ));
        return Ok(Value::Unresolved {
            code,
            upper: field.upper(),
            auxiliary: field.auxiliary,
            category: "field_past_record",
            raw: Vec::new(),
        });
    };
    let unresolved = |width: u32| -> Value {
        let len = width.min(extent) as usize;
        Value::Unresolved {
            code,
            upper: field.upper(),
            auxiliary: field.auxiliary,
            category: "no_established_width",
            raw: payload
                .get(start as usize..start as usize + len)
                .unwrap_or_default()
                .to_vec(),
        }
    };
    // A field whose type is wider than its storage keeps the bytes it has, and
    // says which of the two contradicting facts it reports.
    let narrow = |width: u32| -> Value {
        let len = width.min(extent) as usize;
        Value::Unresolved {
            code,
            upper: field.upper(),
            auxiliary: field.auxiliary,
            category: "storage_narrower_than_type",
            raw: payload
                .get(start as usize..start as usize + len)
                .unwrap_or_default()
                .to_vec(),
        }
    };
    // A field may not read past the storage the schema gives it: the next
    // field's bytes are not this field's. A read whose width does not fit is
    // reported and keeps the bytes its extent covers.
    let bounded = |width: u32, budget: &mut Budget| -> bool {
        if width <= extent {
            return true;
        }
        budget.note(format!(
            "field {:#010x} of structure {:#010x}: its type needs {width} bytes and its storage is {extent}",
            field.name, structure.name
        ));
        false
    };
    match code {
        TYPE_STRUCTURE => {
            let Some(target) = document.structure(field.auxiliary) else {
                return Ok(unresolved(extent));
            };
            if target.size == 0 || !bounded(target.size, budget) {
                return Ok(unresolved(extent));
            }
            let record = read_record(payload, document, target, start, budget, active, depth + 1)?;
            Ok(Value::Structure(Box::new(record)))
        }
        TYPE_REFERENCE => {
            if !bounded(8, budget) {
                return Ok(narrow(8));
            }
            match read_u64(payload, start) {
                Some(raw) => Ok(Value::Reference(bind_reference(document, raw))),
                None => Ok(unresolved(8)),
            }
        }
        TYPE_ARRAY
        | TYPE_ARRAY_LENGTH_FIRST
        | TYPE_MAP
        | TYPE_MAP_LENGTH_FIRST
        | TYPE_MAP_CAPACITY_FIRST => {
            let width = field.width().unwrap_or(0);
            if !bounded(width, budget) {
                return Ok(narrow(width));
            }
            match read_span(payload, start, code) {
                Some(words) if matches!(code, TYPE_ARRAY | TYPE_ARRAY_LENGTH_FIRST) => {
                    Ok(Value::Array(read_array(
                        payload, document, structure, field, words, budget,
                    )))
                }
                Some(words) => Ok(Value::Map(Box::new(read_map(
                    payload, document, field, words, budget,
                )))),
                None => Ok(unresolved(width)),
            }
        }
        TYPE_BITSET8 | TYPE_BITSET16 | TYPE_BITSET | TYPE_BITSET64 => {
            // The qualifier is the declared bit count and the code fixes the
            // lane. A count of zero declares no width, so the field is reported
            // rather than sized by a guess. The bytes are kept whole: a set
            // wider than eight bytes is not cut.
            let Some(width) = bitset_width(code, field.upper()) else {
                return Ok(unresolved(extent));
            };
            if !bounded(width, budget) {
                return Ok(narrow(width));
            }
            let lane = bitset_lane(code).expect("a bit set code has a lane");
            match payload.get(start as usize..start as usize + width as usize) {
                Some(bytes) => Ok(Value::Bitset(Bitset {
                    bytes: bytes.to_vec(),
                    bit_count: Some(field.upper()),
                    width,
                    lane,
                    enumeration: field.auxiliary,
                })),
                None => Ok(unresolved(width)),
            }
        }
        TYPE_STRING => {
            if !bounded(16, budget) {
                return Ok(narrow(16));
            }
            match payload.get(start as usize..start as usize + 16) {
                Some(bytes) => Ok(Value::TextSlot {
                    raw: bytes.try_into().expect("16 bytes"),
                }),
                None => Ok(unresolved(16)),
            }
        }
        // `0x50` and `0x53` store their elements at the field's offset. An
        // `0x53` field also carries one word past the elements, which equals
        // the count in every sample of the population; it is not part of the
        // elements and is left as it lies.
        TYPE_INLINE_ARRAY | TYPE_INLINE_ARRAY_2 => read_inline_array(
            payload, document, structure, field, start, extent, budget, active, depth,
        ),
        // `0x54` is an inline array whose element storage does not start at the
        // field's offset: its one observed field has eight bytes it cannot
        // account for, and its element records read coherently only when they
        // start there. One document is not enough to place them, so the field
        // keeps its bytes and says so.
        TYPE_INLINE_ARRAY_3 => Ok(Value::Unresolved {
            code,
            upper: field.upper(),
            auxiliary: field.auxiliary,
            category: "inline_array_not_decoded",
            raw: payload
                .get(start as usize..start as usize + extent as usize)
                .unwrap_or_default()
                .to_vec(),
        }),
        TYPE_ENUM8 | TYPE_ENUM16 | TYPE_ENUM32 => {
            let width = type_width(code, field.upper()).expect("enum width");
            if !bounded(width, budget) {
                return Ok(narrow(width));
            }
            let width = width as usize;
            match payload.get(start as usize..start as usize + width) {
                Some(bytes) => {
                    let value = match width {
                        1 => u32::from(bytes[0]),
                        2 => u32::from(u16::from_le_bytes(bytes.try_into().expect("2 bytes"))),
                        _ => u32::from_le_bytes(bytes.try_into().expect("4 bytes")),
                    };
                    Ok(Value::Enum(enum_match(document, field.auxiliary, value)))
                }
                None => Ok(unresolved(width as u32)),
            }
        }
        _ => {
            if let Some(width) = value_reader_width(code, field.upper()) {
                if !bounded(width, budget) {
                    return Ok(narrow(width));
                }
                return match read_scalar(payload, start, code, field.upper()) {
                    Some(scalar) => Ok(Value::Scalar(scalar)),
                    None => Ok(unresolved(width)),
                };
            }
            // A type whose stored width the population establishes, whose value
            // it does not: the bytes are kept and nothing is claimed about
            // their meaning.
            let Some(opaque) = opaque_width(code, field.upper()) else {
                return Ok(unresolved(extent));
            };
            if !bounded(opaque.width, budget) {
                return Ok(narrow(opaque.width));
            }
            match payload.get(start as usize..start as usize + opaque.width as usize) {
                Some(bytes) => Ok(Value::Opaque {
                    code,
                    upper: field.upper(),
                    auxiliary: field.auxiliary,
                    width: opaque.width,
                    evidence: opaque.evidence,
                    raw: bytes.to_vec(),
                }),
                None => Ok(unresolved(opaque.width)),
            }
        }
    }
}

fn enum_match(document: &Document, enumeration: u32, value: u32) -> EnumValueMatch {
    let Some(table) = document.enumeration(enumeration) else {
        return EnumValueMatch {
            value,
            enumeration,
            matches: Vec::new(),
            defined: false,
        };
    };
    EnumValueMatch {
        value,
        enumeration,
        matches: table.matches(value).copied().collect(),
        defined: true,
    }
}

fn read_u64(payload: &[u8], at: u32) -> Option<u64> {
    let bytes = payload.get(at as usize..at as usize + 8)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

fn read_scalar(payload: &[u8], at: u32, code: u16, upper: u16) -> Option<Scalar> {
    let start = at as usize;
    Some(match code {
        TYPE_BOOL => Scalar::Bool(match *payload.get(start)? {
            0 => false,
            1 => true,
            _ => return None,
        }),
        TYPE_I8 => Scalar::I8(*payload.get(start)? as i8),
        TYPE_U8 => Scalar::U8(*payload.get(start)?),
        TYPE_I16 => Scalar::I16(i16::from_le_bytes(read(payload, start)?)),
        TYPE_U16 => Scalar::U16(u16::from_le_bytes(read(payload, start)?)),
        TYPE_U32 => Scalar::U32(u32::from_le_bytes(read(payload, start)?)),
        TYPE_I32 => Scalar::I32(i32::from_le_bytes(read(payload, start)?)),
        TYPE_U64 => Scalar::U64(u64::from_le_bytes(read(payload, start)?)),
        TYPE_F16 => Scalar::F16(half_to_f32(u16::from_le_bytes(read(payload, start)?))),
        TYPE_F32 => Scalar::F32(f32::from_le_bytes(read(payload, start)?)),
        TYPE_HASH32 => Scalar::Hash32(u32::from_le_bytes(read(payload, start)?)),
        TYPE_HASH64 => Scalar::Hash64(u64::from_le_bytes(read(payload, start)?)),
        // Only the sub-type the research establishes as 64-bit is read.
        TYPE_ID64 if upper == 5 => Scalar::Hash64(u64::from_le_bytes(read(payload, start)?)),
        TYPE_VEC3_12 => Scalar::Vector {
            values: [
                f32::from_le_bytes(read(payload, start)?),
                f32::from_le_bytes(read(payload, start + 4)?),
                f32::from_le_bytes(read(payload, start + 8)?),
                0.0,
            ],
            count: 3,
        },
        TYPE_VEC3_16 | TYPE_VEC4 => Scalar::Vector {
            values: [
                f32::from_le_bytes(read(payload, start)?),
                f32::from_le_bytes(read(payload, start + 4)?),
                f32::from_le_bytes(read(payload, start + 8)?),
                f32::from_le_bytes(read(payload, start + 12)?),
            ],
            count: 4,
        },
        _ => return None,
    })
}

fn read<const N: usize>(payload: &[u8], at: usize) -> Option<[u8; N]> {
    payload.get(at..at.checked_add(N)?)?.try_into().ok()
}

/// IEEE 754 binary16 to binary32.
pub fn half_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exponent = u32::from((bits >> 10) & 0x1f);
    let mantissa = u32::from(bits & 0x3ff);
    let value = match exponent {
        0 if mantissa == 0 => sign,
        // Subnormal: normalize the mantissa.
        0 => {
            let mut mantissa = mantissa;
            let mut shift = 0u32;
            while mantissa & 0x400 == 0 {
                mantissa <<= 1;
                shift += 1;
            }
            let exponent = 127u32.saturating_sub(14 + shift);
            sign | (exponent << 23) | ((mantissa & 0x3ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (mantissa << 13),
        _ => sign | ((exponent + 127 - 15) << 23) | (mantissa << 13),
    };
    f32::from_bits(value)
}

fn bind_reference(document: &Document, word: u64) -> Reference {
    let fault = |fault| Reference {
        word,
        target: None,
        fault: Some(fault),
    };
    if word == 0 {
        return Reference {
            word,
            target: None,
            fault: None,
        };
    }
    let number = (word & 0xf_ffff) as u32;
    let offset = (word >> 20) as u32;
    let Some(block) = document.block(number) else {
        return fault(ReferenceFault::BlockOutside);
    };
    let Some(structure) = document.structure(block.id) else {
        return fault(ReferenceFault::NoStructure);
    };
    if structure.size == 0
        || !offset.is_multiple_of(structure.size)
        || offset
            .checked_add(structure.size)
            .is_none_or(|end| end > block.len)
    {
        return fault(ReferenceFault::NotARecord);
    }
    Reference {
        word,
        target: Some(Target {
            block: number,
            record: offset / structure.size,
            offset,
            structure: structure.name,
        }),
        fault: None,
    }
}

#[derive(Debug, Clone, Copy)]
struct HeaderWords {
    reference: u64,
    count: u32,
    capacity: u32,
    tail: u32,
    leading: Option<u64>,
    layout: SpanLayout,
}

/// The header of an array or a map field, by type code.
///
/// `0x5c` and `0x75` store a 32-bit count, then a 32-bit capacity, then the
/// reference at byte eight. That is the layout a `0x5c` pool element holds and
/// the layout the resource form reads. Reading the pair as two 16-bit words put
/// the capacity on the count's high half — always zero for a count below
/// 65,536 — and the reference four bytes early, so every non-empty value of
/// these two types read a reference that named no block. `0x52` and `0x71`
/// keep their own layouts, which the population corroborates.
fn read_span(payload: &[u8], at: u32, code: u16) -> Option<HeaderWords> {
    let start = at as usize;
    let width = type_width(code, 0)? as usize;
    let bytes = payload.get(start..start + width)?;
    Some(match code {
        TYPE_MAP_LENGTH_FIRST | TYPE_ARRAY_LENGTH_FIRST => HeaderWords {
            count: u32::from_le_bytes(bytes[0..4].try_into().ok()?),
            capacity: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            reference: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            tail: 0,
            leading: None,
            layout: if code == TYPE_MAP_LENGTH_FIRST {
                SpanLayout::LengthBuckets
            } else {
                SpanLayout::LengthFirst
            },
        },
        // The one map form that states its capacity before its entry count.
        TYPE_MAP_CAPACITY_FIRST => HeaderWords {
            capacity: u32::from_le_bytes(bytes[0..4].try_into().ok()?),
            count: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            reference: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            tail: 0,
            leading: None,
            layout: SpanLayout::CapacityFirst,
        },
        TYPE_MAP => HeaderWords {
            leading: Some(u64::from_le_bytes(bytes[0..8].try_into().ok()?)),
            reference: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            count: u32::from(u16::from_le_bytes(bytes[16..18].try_into().ok()?)),
            capacity: u32::from(u16::from_le_bytes(bytes[18..20].try_into().ok()?)),
            tail: u32::from_le_bytes(bytes[20..24].try_into().ok()?),
            layout: SpanLayout::MapLeading,
        },
        _ => HeaderWords {
            reference: u64::from_le_bytes(bytes[0..8].try_into().ok()?),
            count: u32::from(u16::from_le_bytes(bytes[8..10].try_into().ok()?)),
            capacity: u32::from(u16::from_le_bytes(bytes[10..12].try_into().ok()?)),
            tail: u32::from_le_bytes(bytes[12..16].try_into().ok()?),
            leading: None,
            layout: SpanLayout::ReferenceFirst,
        },
    })
}

/// Resolves a word to a block and a byte offset, whatever the block holds.
fn resolve_location(document: &Document, word: u64) -> Resolution {
    if word == 0 {
        return Resolution::Null;
    }
    let number = (word & 0xf_ffff) as u32;
    let offset = (word >> 20) as u32;
    let Some(block) = document.block(number) else {
        return Resolution::Fault(ReferenceFault::BlockOutside);
    };
    if offset > block.len {
        return Resolution::Fault(ReferenceFault::NotARecord);
    }
    Resolution::Located(Location {
        block: number,
        offset,
        len: block.len,
    })
}

fn span(document: &Document, words: HeaderWords) -> Span {
    Span {
        word: words.reference,
        resolution: resolve_location(document, words.reference),
        count: words.count,
        capacity: words.capacity,
        tail: words.tail,
        leading: words.leading,
        layout: words.layout,
    }
}

/// The target a span names, or why it names none.
fn spanned(span: Span) -> Result<Location, ContainerFault> {
    match span.resolution {
        Resolution::Null => Err(ContainerFault::new(
            ContainerFaultKind::NullReference,
            "the header names no reference and states elements",
        )),
        Resolution::Fault(fault) => {
            let kind = match fault {
                ReferenceFault::BlockOutside => ContainerFaultKind::BlockOutsideTable,
                ReferenceFault::NoStructure => ContainerFaultKind::TargetTypeMismatch,
                ReferenceFault::NotARecord => ContainerFaultKind::OffsetPastBlock,
            };
            Err(ContainerFault::new(
                kind,
                format!(
                    "the reference {:#018x} names no location: {}",
                    span.word,
                    fault.text()
                ),
            ))
        }
        Resolution::Located(location) => Ok(location),
    }
}

/// The descriptor field at `index` of the owning structure.
fn element_descriptor(structure: &Structure, index: usize) -> Result<&Field, ContainerFault> {
    structure
        .fields
        .get(index)
        .filter(|descriptor| descriptor.is_descriptor())
        .ok_or_else(|| {
            ContainerFault::new(
                ContainerFaultKind::DescriptorMissing,
                format!(
                    "field {index} of structure {:#010x} is not an element descriptor",
                    structure.name
                ),
            )
        })
}

/// The elements an empty array holds.
///
/// A count of zero means no element value exists to read, so the container is
/// read to its full extent whatever its element descriptor says. A type this
/// decoder does not interpret is kept as the word it is, which reports the gap
/// as a schema gap rather than as a value that was missed.
pub fn empty_elements(code: u16, descriptor: &Field) -> Result<ArrayElements, ContainerFault> {
    Ok(match code {
        TYPE_STRUCTURE => ArrayElements::Structure {
            structure: descriptor.auxiliary,
            stride: 0,
            links: Vec::new(),
        },
        TYPE_REFERENCE => ArrayElements::Reference { links: Vec::new() },
        TYPE_HASH32 => ArrayElements::Hash32 { values: Vec::new() },
        TYPE_ENUM32 | TYPE_ENUM16 | TYPE_ENUM8 => ArrayElements::Enum32 {
            enumeration: descriptor.auxiliary,
            values: Vec::new(),
        },
        code if type_width(code, descriptor.upper()).is_some() => ArrayElements::Scalars {
            code,
            values: Vec::new(),
        },
        // A count of zero means there is no element value to read. The
        // element type may still be one this decoder does not interpret; the
        // container itself was read to its full extent, and the word is kept so
        // the unknown type stays visible.
        _ => ArrayElements::Empty {
            word: descriptor.type_word,
        },
    })
}

/// The target block's bytes from the span's offset to its end.
fn span_bytes<'a>(
    payload: &'a [u8],
    document: &'a Document,
    location: Location,
) -> Result<(&'a Block, &'a [u8]), ContainerFault> {
    let block = document.block(location.block).ok_or_else(|| {
        ContainerFault::new(
            ContainerFaultKind::BlockOutsideTable,
            format!(
                "the reference names block {}, which the block table does not hold",
                location.block
            ),
        )
    })?;
    let start = location.offset as usize;
    if start > block.len as usize {
        return Err(ContainerFault::new(
            ContainerFaultKind::OffsetPastBlock,
            format!(
                "the span starts at {start} and block {} holds {} bytes",
                block.index, block.len
            ),
        ));
    }
    let bytes = payload
        .get(block.offset as usize..block.offset as usize + block.len as usize)
        .ok_or_else(|| {
            ContainerFault::new(
                ContainerFaultKind::OffsetPastBlock,
                format!("block {} runs past the container", block.index),
            )
        })?;
    Ok((block, &bytes[start..]))
}

fn read_array(
    payload: &[u8],
    document: &Document,
    structure: &Structure,
    field: &Field,
    words: HeaderWords,
    budget: &mut Budget,
) -> ArrayValue {
    let header = span(document, words);
    let elements = resolve_array(payload, document, structure, field, header, budget);
    ArrayValue {
        span: header,
        descriptor: field.upper(),
        elements,
    }
}

/// Reads an array's elements from the span its header states.
///
/// The element descriptor's own type decides how the elements are read. A
/// structure element names the block the elements live in; every other element
/// type is read at the stride [`element_stride`] establishes, which is the
/// descriptor's own width when it fits the span and the target block's width
/// otherwise.
fn resolve_array(
    payload: &[u8],
    document: &Document,
    structure: &Structure,
    field: &Field,
    header: Span,
    budget: &mut Budget,
) -> Result<ArrayElements, ContainerFault> {
    // The length word says how many elements the array holds; the capacity
    // word says how many its buffer has room for. A length within the capacity
    // is an ordinary pair, so it is read; a length beyond it contradicts the
    // buffer the header names and is reported instead of being guessed at.
    if header.count > header.capacity {
        return Err(ContainerFault::new(
            ContainerFaultKind::LengthCapacityDiffer,
            format!(
                "the array's {} length exceeds its {} capacity",
                header.count, header.capacity
            ),
        ));
    }
    if header.tail != 0 {
        return Err(ContainerFault::new(
            ContainerFaultKind::TrailingWordNonZero,
            format!("the array's trailing word is {:#x}", header.tail),
        ));
    }
    let descriptor = element_descriptor(structure, usize::from(field.upper()))?;
    let code = descriptor.code();
    if header.count == 0 {
        return empty_elements(code, descriptor);
    }
    let wanted = header.count as usize;
    let location = spanned(header)?;
    let (block, rest) = span_bytes(payload, document, location)?;
    if code != TYPE_STRUCTURE {
        let limit = budget.remaining().min(budget.limits.elements);
        let elements = read_span_elements(
            rest,
            descriptor.type_word,
            block.id,
            wanted,
            limit,
            descriptor.auxiliary,
            &mut |word| bind_reference(document, word),
        )?;
        // The block is the storage, so its width is the stride, but a schema
        // that states another width for the same elements is worth stating.
        if let Some((stated, stored)) = stride_disagreement(descriptor.type_word, block.id) {
            budget.note(format!(
                "the elements of structure {:#010x} field {:#010x} are {:#010x}, which states {stated} bytes, and block {} stores {stored}",
                structure.name, field.name, descriptor.type_word, block.index
            ));
        }
        let count = elements.len();
        budget.spend(count).map_err(|err| {
            ContainerFault::new(ContainerFaultKind::BudgetRefused, err.to_string())
        })?;
        if count < wanted {
            budget.note_truncated(format!(
                "an array names {wanted} elements; the first {count} were decoded"
            ));
        }
        return Ok(elements);
    }
    let element = document.structure(descriptor.auxiliary).ok_or_else(|| {
        ContainerFault::new(
            ContainerFaultKind::ElementStructureUnknown,
            format!(
                "the element descriptor names {:#010x}, which no single structure is",
                descriptor.auxiliary
            ),
        )
    })?;
    if element.size == 0 {
        return Err(ContainerFault::new(
            ContainerFaultKind::ElementStructureUnknown,
            format!(
                "the element structure {:#010x} has a zero record size",
                element.name
            ),
        ));
    }
    if element.name != block.id {
        return Err(ContainerFault::new(
            ContainerFaultKind::TargetTypeMismatch,
            format!(
                "the target block holds {:#010x}, not the element structure {:#010x}",
                block.id, element.name
            ),
        ));
    }
    let start = location.offset as usize;
    if !start.is_multiple_of(element.size as usize) {
        return Err(ContainerFault::new(
            ContainerFaultKind::OffsetMisaligned,
            format!(
                "the array's offset {start} is not a whole multiple of the {} byte record",
                element.size
            ),
        ));
    }
    let available = rest.len() / element.size as usize;
    let count = wanted
        .min(available)
        .min(budget.remaining())
        .min(budget.limits.elements);
    budget
        .spend(count)
        .map_err(|err| ContainerFault::new(ContainerFaultKind::BudgetRefused, err.to_string()))?;
    if count < wanted {
        budget.note_truncated(format!(
            "a structure array names {wanted} records; the first {count} were decoded"
        ));
    }
    let first = (start as u32) / element.size;
    let mut links = Vec::with_capacity(count);
    for index in 0..count as u32 {
        links.push(RecordLink {
            index: first + index,
            target: Target {
                block: location.block,
                record: first + index,
                offset: (start as u32) + index * element.size,
                structure: element.name,
            },
            decoded: true,
        });
    }
    Ok(ArrayElements::Structure {
        structure: element.name,
        stride: element.size,
        links,
    })
}

fn read_words(bytes: &[u8], start: usize, count: usize) -> Vec<u32> {
    (0..count)
        .map(|index| {
            let at = start + index * 4;
            u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
        })
        .collect()
}

fn read_map(
    payload: &[u8],
    document: &Document,
    field: &Field,
    words: HeaderWords,
    budget: &mut Budget,
) -> MapValue {
    let header = span(document, words);
    let entries = resolve_map(payload, document, header, budget);
    MapValue {
        span: header,
        key_descriptor: (field.auxiliary & 0xffff) as u16,
        value_descriptor: (field.auxiliary >> 16) as u16,
        entries,
    }
}

/// Reads a map's entries from the span its header states.
///
/// The two length words are not interchangeable. A `0x71` map states its entry
/// count and the same capacity, and every observed map agrees. A `0x75` map
/// states the entry count and a second word that is 7 to 12 times larger in the
/// four observed maps; what that word counts is not established, so no equality
/// is required of it.
fn resolve_map(
    payload: &[u8],
    document: &Document,
    header: Span,
    budget: &mut Budget,
) -> Result<MapEntries, ContainerFault> {
    // An empty map is an all-zero header: a map that holds nothing stores no
    // leading word either, so the count is checked before the leading word is.
    if header.count == 0 {
        return Ok(MapEntries {
            structure: 0,
            stride: 0,
            links: Vec::new(),
            available: 0,
            unavailable: 0,
        });
    }
    if let Some(leading) = header.leading
        && leading != 1
    {
        return Err(ContainerFault::new(
            ContainerFaultKind::TargetTypeMismatch,
            format!("the map's leading word is {leading:#x}, not one"),
        ));
    }
    if header.tail != 0 {
        return Err(ContainerFault::new(
            ContainerFaultKind::TrailingWordNonZero,
            format!("the map's trailing word is {:#x}", header.tail),
        ));
    }
    // A `0x71` map states its entry count and the same capacity, so a count
    // beyond the capacity contradicts the buffer. A `0x75` map states its entry
    // count and its hash-bucket count, which are different quantities: the two
    // words there are not compared at all.
    if header.layout.checks_capacity() && header.count > header.capacity {
        return Err(ContainerFault::new(
            ContainerFaultKind::LengthCapacityDiffer,
            format!(
                "the map's {} length exceeds its {} capacity",
                header.count, header.capacity
            ),
        ));
    }
    let location = spanned(header)?;
    let (block, rest) = span_bytes(payload, document, location)?;
    let Some(structure) = document.structure(block.id) else {
        return Err(ContainerFault::new(
            ContainerFaultKind::TargetTypeMismatch,
            format!(
                "the map's target block {} holds {:#010x}, which names no single structure",
                block.index, block.id
            ),
        ));
    };
    if structure.size == 0 {
        return Err(ContainerFault::new(
            ContainerFaultKind::ElementStructureUnknown,
            format!(
                "the entry structure {:#010x} has a zero record size",
                structure.name
            ),
        ));
    }
    let start = location.offset as usize;
    if !start.is_multiple_of(structure.size as usize) {
        return Err(ContainerFault::new(
            ContainerFaultKind::OffsetMisaligned,
            format!(
                "the map's offset {start} is not a whole multiple of the {} byte record",
                structure.size
            ),
        ));
    }
    let wanted = header.count as usize;
    let available = rest.len() / structure.size as usize;
    let count = wanted
        .min(available)
        .min(budget.remaining())
        .min(budget.limits.elements);
    budget
        .spend(count)
        .map_err(|err| ContainerFault::new(ContainerFaultKind::BudgetRefused, err.to_string()))?;
    if count < wanted {
        budget.note_truncated(format!(
            "a map names {wanted} entries; the first {count} were decoded"
        ));
    }
    let first = (start as u32) / structure.size;
    let mut links = Vec::with_capacity(count);
    for index in 0..count as u32 {
        links.push(RecordLink {
            index: first + index,
            target: Target {
                block: location.block,
                record: first + index,
                offset: (start as u32) + index * structure.size,
                structure: structure.name,
            },
            decoded: true,
        });
    }
    Ok(MapEntries {
        structure: structure.name,
        stride: structure.size,
        links,
        available: count,
        unavailable: 0,
    })
}

/// Reads an inline array: the elements are stored inside the record that
/// declares them, so the field's own extent is the whole span and the
/// descriptor's width is the only width in play.
#[allow(clippy::too_many_arguments)]
fn read_inline_array(
    payload: &[u8],
    document: &Document,
    structure: &Structure,
    field: &Field,
    start: u32,
    extent: u32,
    budget: &mut Budget,
    active: &mut Vec<(u32, u32)>,
    depth: usize,
) -> Result<Value, Error> {
    let unresolved = |raw: Vec<u8>| Value::Unresolved {
        code: field.code(),
        upper: field.upper(),
        auxiliary: field.auxiliary,
        category: "inline_array_not_decoded",
        raw,
    };
    let bytes = payload
        .get(start as usize..start as usize + extent as usize)
        .unwrap_or_default();
    let Some(element) = structure
        .fields
        .get(usize::from(field.upper()))
        .filter(|element| element.is_descriptor())
    else {
        budget.note(format!(
            "inline array field {:#010x} of structure {:#010x}: field {} is not an element descriptor",
            field.name,
            structure.name,
            field.upper()
        ));
        return Ok(unresolved(bytes.to_vec()));
    };
    // The count is the auxiliary word.
    let count = field.auxiliary as usize;
    if element.code() == TYPE_STRUCTURE {
        let Some(target) = document.structure(element.auxiliary) else {
            return Ok(unresolved(bytes.to_vec()));
        };
        if target.size == 0
            || count
                .checked_mul(target.size as usize)
                .is_none_or(|total| total > extent as usize)
        {
            budget.note(format!(
                "inline array field {:#010x} of structure {:#010x}: {count} records of {} bytes do not fit its {extent} bytes",
                field.name, structure.name, target.size
            ));
            return Ok(unresolved(bytes.to_vec()));
        }
        let read = count.min(budget.remaining()).min(budget.limits.records);
        budget.spend(read)?;
        if read < count {
            budget.note_truncated(format!(
                "an inline array names {count} records; the first {read} were decoded"
            ));
        }
        let mut records = Vec::with_capacity(read);
        for index in 0..read as u32 {
            let at = start + index * target.size;
            records.push(read_record(
                payload,
                document,
                target,
                at,
                budget,
                active,
                depth + 1,
            )?);
        }
        return Ok(Value::Array(ArrayValue {
            span: Span {
                word: 0,
                resolution: Resolution::Null,
                count: count as u32,
                capacity: count as u32,
                tail: 0,
                leading: None,
                layout: SpanLayout::Inline,
            },
            descriptor: field.upper(),
            elements: Ok(ArrayElements::Records { records }),
        }));
    }
    let limit = budget.remaining().min(budget.limits.elements);
    let elements = read_inline_elements(
        bytes,
        element.type_word,
        count,
        limit,
        element.auxiliary,
        &mut |word| bind_reference(document, word),
    );
    match elements {
        Ok(elements) => {
            let read = elements.len();
            budget.spend(read)?;
            if read < count {
                budget.note_truncated(format!(
                    "an inline array names {count} elements; the first {read} were decoded"
                ));
            }
            Ok(Value::Array(ArrayValue {
                span: Span {
                    word: 0,
                    resolution: Resolution::Null,
                    count: count as u32,
                    capacity: count as u32,
                    tail: 0,
                    leading: None,
                    layout: SpanLayout::Inline,
                },
                descriptor: field.upper(),
                elements: Ok(elements),
            }))
        }
        Err(fault) => {
            budget.note(format!(
                "inline array field {:#010x} of structure {:#010x} was kept as stored: {fault}",
                field.name, structure.name
            ));
            Ok(unresolved(bytes.to_vec()))
        }
    }
}

#[cfg(test)]
mod tests;
