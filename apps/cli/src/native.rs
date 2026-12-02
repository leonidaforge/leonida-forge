//! Re-exports of the shared archive access API.
//!
//! The implementations live in `lforge_core::access` so that the CLI, the
//! exporter and the desktop application share one access strategy, one
//! executable loader and one native table-of-contents reader.

#[allow(unused_imports)]
pub use lforge_core::access::{
    Alternates, Authentication, ContentsState, NameTableSource, NameTables, NestedError,
    NestedLimits, Opened, RawState, ScanLimits, collect_archives, contents_state, load_name_tables,
    load_name_tables_with_schema, open_metadata, open_metadata_at, open_metadata_cancellable,
    open_nested, raw_state, transformed_payload,
};
