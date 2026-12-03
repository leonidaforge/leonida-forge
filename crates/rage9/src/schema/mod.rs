//! Metadata schema identification: which hash domain a stored 32-bit word
//! belongs to, which identifiers a corpus of decoded metadata documents
//! actually stores, and which names outside the payload reproduce them.
//!
//! Three facts are kept apart, because conflating them is how a hash match
//! turns into a false claim:
//!
//! - [`hash::Domain`] says what a name is hashed *for*. A metadata identifier
//!   is case-sensitive; an archive path is not.
//! - [`inventory::Inventory`] says what the decoder establishes as a stored
//!   identifier. A 32-bit word the decoder cannot place is not an identifier,
//!   whatever a candidate string happens to hash to.
//! - [`catalog::Catalog`] says which texts reproduce those identifiers, from
//!   which source, and whether any of them was independently established.
//!
//! This module reads decoded documents and produces evidence. It never changes
//! a document: a stored hash stays the identity, and an identifier with no
//! candidate stays unresolved.

pub mod catalog;
pub mod hash;
pub mod index;
pub mod inventory;

pub use catalog::{
    Candidate, Candidates, Catalog, CatalogError, CategoryCoverage, Contribution, Coverage,
    Resolution, Source, Status, Tally,
};
pub use hash::{Domain, identifier_hash};
pub use index::{DerivedNames, NameIndex};
pub use inventory::{Category, Identifier, Inventory, Resource};
