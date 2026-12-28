mod cli;

use clap::{Parser, Subcommand};
use transit_matcher::profiles::default_catalog;

use crate::cli::config::ConfigAction;
use crate::cli::diff_reports::DiffReportsArgs;
use crate::cli::explain::ExplainArgs;
use crate::cli::run::RunArgs;
use crate::cli::verify::VerifyArgs;

#[derive(Debug, Parser)]
#[command(
    name = "transit-matcher",
    about = "Offline GTFS-to-OSM map-matching engine producing TransitSnapshot (.rkyv) archives"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(about = "Run GTFS-to-OSM map-matching and export a TransitSnapshot (.rkyv)")]
    Run(RunArgs),
    #[command(about = "Inspect and verify an exported TransitSnapshot (.rkyv)")]
    Verify(VerifyArgs),
    #[command(about = "Explain candidate matching and scoring for a stop in a feed")]
    Explain(ExplainArgs),
    #[command(about = "Inspect, diff, and validate built-in country/region/feed profiles")]
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    #[command(about = "Compare two MatchReport JSON files and print regression deltas")]
    DiffReports(DiffReportsArgs),
}

fn main() {
    let cli = Cli::parse();
    let catalog = default_catalog();
    let result = match cli.command {
        Command::Run(args) => cli::run::run(&catalog, args),
        Command::Verify(args) => cli::verify::run(args),
        Command::Explain(args) => cli::explain::run(&catalog, args),
        Command::Config { action } => cli::config::run(&catalog, action),
        Command::DiffReports(args) => cli::diff_reports::run(args),
    };
    if let Err(error) = result {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
