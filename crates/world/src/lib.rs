//! Headless world placement resolution.
//!
//! The crate resolves a bounded set of ZMAP placements through their ZTYP
//! archetypes to fragment, drawable or dictionary assets. Placement decoding
//! and support traversal have independent limits and completeness outcomes. It
//! does not decode geometry for every placement, build a persistent index,
//! stream, select LOD or present a window.
//!
//! Native field knowledge lives in the research repository. This crate owns the
//! typed application model and the explicit resolution outcomes.

pub mod archetype;
pub mod discovery;
pub mod document;
pub mod identity;
pub mod placement;
pub mod probe;
pub mod resolve;
pub mod transform;

use std::fmt;

pub use archetype::{Archetype, ArchetypeDefinition, AssetType};
pub use discovery::{
    Catalog, DiscoveryDiagnostics, DiscoveryLimits, DiscoveryOutcome, Focus, MapData, MapSummary,
    SupportScope,
};
pub use identity::{ResourceId, WorldBuildId};
pub use placement::{
    EntitySet, EntitySetMember, MapComposition, MapTier, RawPlacement, SourceMap, SourceMapSummary,
};
pub use probe::{
    CompositionReport, ContentSelection, ContentSetReport, EntitySetReport, Placement, ProbeReport,
    ProbeRequest, ProbeStatus, Summary, probe as run_probe,
    probe_with_cancel as run_probe_with_cancel,
};
pub use resolve::{AssetEntry, AssetKind, AssetReference, Candidate};
pub use transform::{Transform, TransformError};

/// A local-space or world-space axis-aligned box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Bounds {
    pub fn contains(&self, point: [f32; 3]) -> bool {
        (0..3).all(|axis| point[axis] >= self.min[axis] && point[axis] <= self.max[axis])
    }

    pub fn union(&mut self, other: Self) {
        for axis in 0..3 {
            self.min[axis] = self.min[axis].min(other.min[axis]);
            self.max[axis] = self.max[axis].max(other.max[axis]);
        }
    }
}

/// A value that either resolved, is absent, has several candidates or is
/// recognised but not supported.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolution<T> {
    Resolved(T),
    Unresolved(UnresolvedReason),
    Ambiguous(Vec<Candidate>),
    Unsupported(UnsupportedReason),
}

impl<T> Resolution<T> {
    pub fn as_resolved(&self) -> Option<&T> {
        match self {
            Self::Resolved(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_resolved(&self) -> bool {
        matches!(self, Self::Resolved(_))
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unresolved(reason) => Some(reason.text()),
            Self::Unsupported(reason) => Some(reason.text()),
            Self::Ambiguous(_) => Some("more than one candidate"),
            Self::Resolved(_) => None,
        }
    }
}

/// Why a requested value was not found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnresolvedReason {
    NoMap,
    NoArchetype,
    NameUnresolved,
    NoAsset,
    AssetNotReadable,
    AssetKindUnsupported,
    BudgetExhausted,
    SupportIncomplete,
    MapDecodeFailed,
    InvalidEntity,
    InvalidTransform,
    NotInScope,
}

impl UnresolvedReason {
    pub fn text(self) -> &'static str {
        match self {
            Self::NoMap => "no placement map in scope",
            Self::NoArchetype => "no archetype definition for the hash",
            Self::NameUnresolved => "the name table holds no unique name",
            Self::NoAsset => "no matching asset entry",
            Self::AssetNotReadable => "the asset entry exists but is not readable",
            Self::AssetKindUnsupported => "the asset kind is recognised but not supported",
            Self::BudgetExhausted => "a discovery budget stopped the search",
            Self::SupportIncomplete => "the support scope is incomplete",
            Self::MapDecodeFailed => "the placement map did not decode",
            Self::InvalidEntity => "the entity record has an invalid shape",
            Self::InvalidTransform => "the entity transform is not valid",
            Self::NotInScope => "the entity is outside the query scope",
        }
    }
}

/// Why a recognised value is not supported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsupportedReason {
    AssetType(u8),
    ZeroQuaternion,
    NonUnitQuaternion(String),
    ZeroScale,
    NonFiniteTransform,
    ParentHierarchyNotApplied,
    GrassInstances,
    DictionaryMemberSelection,
}

impl UnsupportedReason {
    pub fn text(&self) -> &'static str {
        match self {
            Self::AssetType(_) => "the archetype asset type is not supported",
            Self::ZeroQuaternion => "the stored rotation is a zero quaternion",
            Self::NonUnitQuaternion(_) => "the stored rotation is not unit length",
            Self::ZeroScale => "the stored scale has a zero component",
            Self::NonFiniteTransform => "the stored transform has a non-finite component",
            Self::ParentHierarchyNotApplied => "parent hierarchy is present but not applied",
            Self::GrassInstances => "grass instance quantization is not decoded",
            Self::DictionaryMemberSelection => "dictionary member selection is not implemented",
        }
    }
}

impl fmt::Display for UnsupportedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AssetType(value) => write!(f, "{} ({value})", self.text()),
            Self::NonUnitQuaternion(detail) => write!(f, "{}: {detail}", self.text()),
            _ => f.write_str(self.text()),
        }
    }
}

/// Why a probe could not produce a report at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    InvalidRequest(String),
    Open(String),
    Scope(String),
    Io(String),
    Cancelled,
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(reason) => write!(f, "invalid request: {reason}"),
            Self::Open(reason) => write!(f, "cannot open the archive: {reason}"),
            Self::Scope(reason) => write!(f, "cannot open the query scope: {reason}"),
            Self::Io(reason) => f.write_str(reason),
            Self::Cancelled => f.write_str("the operation was cancelled"),
        }
    }
}

impl std::error::Error for ProbeError {}
