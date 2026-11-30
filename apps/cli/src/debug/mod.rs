//! Diagnostic commands.
//!
//! These tools exist for development, format research and regression
//! investigation. They report implementation detail on purpose, and they are
//! not part of the public archive interface.

use clap::Subcommand;

use crate::CliError;

pub mod archive;

#[derive(Subcommand)]
pub enum Command {
    /// Native table-of-contents, recovery-scan and resource diagnostics
    #[command(subcommand)]
    Archive(archive::Command),
    /// Name-hash indexing, candidate harvesting and LUT export
    #[command(subcommand)]
    Names(crate::names::Command),
    /// Archive-wide string and hash discovery over an installation
    #[command(subcommand)]
    Discovery(crate::discovery::Command),
}

pub fn run(command: Command) -> Result<(), CliError> {
    match command {
        Command::Archive(command) => archive::run(command).map_err(CliError::failure),
        Command::Names(command) => crate::names::run(command).map_err(CliError::failure),
        Command::Discovery(command) => crate::discovery::run(command),
    }
}
