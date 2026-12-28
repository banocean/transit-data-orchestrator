mod cli;

use clap::{Parser, Subcommand};
use transit_matcher::profiles::default_catalog;

use crate::cli::config::ConfigAction;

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
    #[command(about = "Inspect, diff, and validate built-in country/region/feed profiles")]
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

fn main() {
    let cli = Cli::parse();
    let catalog = default_catalog();
    let result = match cli.command {
        Command::Config { action } => cli::config::run(&catalog, action),
    };
    if let Err(error) = result {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
