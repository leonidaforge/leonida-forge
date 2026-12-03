//! `lforge debug world probe`: bounded world placement resolution.

use std::path::PathBuf;

use clap::Subcommand;
use lforge_world::{DiscoveryLimits, ProbeError, ProbeRequest, ProbeStatus};

use crate::CliError;

#[derive(Subcommand)]
pub enum Command {
    /// Resolve placements around a world position
    Probe {
        /// A root archive, a directory containing levels.rpf, or a canonical nested archive
        archive_root: PathBuf,
        /// Query position in metres, x,y,z
        #[arg(long, allow_hyphen_values = true)]
        at: String,
        /// Query radius in metres
        #[arg(long)]
        radius: f32,
        /// A local GTA VI executable, required for a processed table of contents
        #[arg(long = "exe")]
        executable: Option<PathBuf>,
        /// Deepest nested support archive level to visit
        #[arg(long, default_value_t = 8)]
        depth: usize,
        /// Most support archives to open
        #[arg(long, default_value_t = 4096)]
        archive_budget: usize,
        /// Most placement maps to decode
        #[arg(long, default_value_t = 256)]
        map_budget: usize,
        /// Most placement payload bytes to read
        #[arg(long, default_value_t = 512 * 1024 * 1024)]
        placement_byte_budget: u64,
        /// Most support ZTYP payload bytes to read
        #[arg(long, default_value_t = 256 * 1024 * 1024)]
        decoded_byte_budget: u64,
        /// Print the stable JSON report
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: Command) -> Result<(), CliError> {
    match command {
        Command::Probe {
            archive_root,
            at,
            radius,
            executable,
            depth,
            archive_budget,
            map_budget,
            placement_byte_budget,
            decoded_byte_budget,
            json,
        } => probe(
            archive_root,
            &at,
            radius,
            executable,
            DiscoveryLimits {
                max_depth: depth,
                max_archives: archive_budget,
                max_maps: map_budget,
                max_decoded_bytes: placement_byte_budget,
                max_support_decoded_bytes: decoded_byte_budget,
            },
            json,
        ),
    }
}

fn probe(
    archive: PathBuf,
    at: &str,
    radius: f32,
    executable: Option<PathBuf>,
    limits: DiscoveryLimits,
    json: bool,
) -> Result<(), CliError> {
    let at = parse_at(at)?;
    let request = ProbeRequest {
        archive,
        at,
        radius,
        executable,
        limits,
    };
    let report = lforge_world::run_probe(&request).map_err(|err| match err {
        ProbeError::InvalidRequest(_) => CliError::usage(err.to_string()),
        _ => CliError::failure(err.to_string()),
    })?;
    if json {
        println!(
            "{}",
            report
                .json()
                .map_err(|err| CliError::failure(err.to_string()))?
        );
    } else {
        print!("{}", report.text());
    }
    match report.status {
        ProbeStatus::Complete => Ok(()),
        ProbeStatus::Partial => Err(CliError::partial(
            "the probe reached a discovery budget and is partial",
        )),
        ProbeStatus::Unresolved => Err(CliError::unresolved(
            "one or more selected placements did not resolve",
        )),
        ProbeStatus::Unsupported => Err(CliError::unsupported(
            "one or more selected placements are recognised but unsupported",
        )),
    }
}

fn parse_at(text: &str) -> Result<[f32; 3], CliError> {
    let values: Vec<f32> = text
        .split(',')
        .map(|value| {
            value
                .trim()
                .parse::<f32>()
                .map_err(|_| CliError::usage("--at needs three finite numbers, x,y,z"))
        })
        .collect::<Result<_, _>>()?;
    if values.len() != 3 || !values.iter().all(|value| value.is_finite()) {
        return Err(CliError::usage("--at needs three finite numbers, x,y,z"));
    }
    Ok([values[0], values[1], values[2]])
}
