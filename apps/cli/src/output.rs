//! The archive export output rules, shared with the desktop.
//!
//! The implementation lives in `lforge_core::output`, so the CLI and the
//! desktop apply one set of path rules. This module keeps the CLI's existing
//! import paths and behaviour.

pub use lforge_core::output::{
    BUFFER, Target, ensure_not_input, resolved, write_error, write_file,
};
