mod archive;
mod census;
mod context;
mod debug;
mod inspect;
mod metadata;
mod names;
mod native;
mod nested;
mod output;
mod probe;
mod registry;
mod rows;
mod verify;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use lforge_core::BuildInfo;

/// Exit codes shared by every command. A recovery-based success still exits 0;
/// it reports its mode instead of failing.
pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_PARTIAL: u8 = 3;
pub const EXIT_UNRESOLVED: u8 = 4;
pub const EXIT_UNSUPPORTED: u8 = 5;

#[derive(Parser)]
#[command(
    name = "lforge",
    version,
    about = "Leonida Forge command-line interface",
    after_help = "Exit codes:\n  \
        0  success, including a successful recovery-based operation\n  \
        1  the operation failed\n  \
        2  invalid usage\n  \
        3  partial completion: some entries were written and some failed\n  \
        4  a requested entry could not be resolved in the selected access mode\n  \
        5  the content is recognised but not supported"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print application and build information
    Info {
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Open, navigate, search, inspect and extract GTA VI archives
    Archive {
        #[command(flatten)]
        options: archive::GroupOptions,
        #[command(subcommand)]
        command: archive::Command,
    },
    /// Diagnostic tools for development, format research and regressions
    #[command(subcommand)]
    Debug(debug::Command),
}

/// A command failure with the exit code that describes it.
#[derive(Debug)]
pub struct CliError {
    pub message: String,
    pub code: u8,
}

impl CliError {
    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_FAILURE,
        }
    }

    pub fn partial(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_PARTIAL,
        }
    }

    pub fn unresolved(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_UNRESOLVED,
        }
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_UNSUPPORTED,
        }
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        CliError::failure(message)
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        CliError::failure(message)
    }
}

fn main() -> ExitCode {
    // The argument parser needs more stack than Windows gives the main thread
    // once the command tree is built. Run the interface on a thread with a
    // known stack instead of depending on what the linker picks.
    const STACK: usize = 16 * 1024 * 1024;
    match std::thread::Builder::new()
        .name("lforge".to_string())
        .stack_size(STACK)
        .spawn(run)
    {
        Ok(handle) => handle
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(err) => {
            eprintln!("error: cannot start the command thread: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Info { json } => info(json),
        Command::Archive { options, command } => archive::run(options, command),
        Command::Debug(command) => debug::run(command),
    };
    report(result)
}

fn report(result: Result<(), CliError>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {}", err.message);
            ExitCode::from(err.code)
        }
    }
}

fn info(json: bool) -> Result<(), CliError> {
    let info = BuildInfo::current();
    if !json {
        println!("{} {}", info.name, info.version);
        println!("os:      {}", info.os);
        println!("arch:    {}", info.arch);
        println!("profile: {}", info.profile);
        return Ok(());
    }
    match serde_json::to_string_pretty(&info) {
        Ok(output) => {
            println!("{output}");
            Ok(())
        }
        Err(err) => Err(CliError::failure(format!(
            "failed to serialize build information: {err}"
        ))),
    }
}
