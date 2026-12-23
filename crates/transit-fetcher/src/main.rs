mod manifest;
mod sync;

use std::collections::HashSet;
use std::path::PathBuf;
use std::process;

use clap::{Parser, Subcommand};

use manifest::FetchManifest;

#[derive(Debug, Parser)]
#[command(name = "transit-fetcher", about = "Sync GTFS feeds and OSM extracts")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create a starter feed manifest
    Init {
        /// Output path for the manifest JSON
        #[arg(default_value = "data/feeds.json")]
        manifest: PathBuf,
    },
    /// Sync enabled feeds in parallel (cron-friendly)
    Sync {
        /// Path to the manifest JSON
        #[arg(default_value = "data/feeds.json")]
        manifest: PathBuf,
        /// Only sync specific feed/extract IDs (comma-separated)
        #[arg(long, value_delimiter = ',')]
        only: Option<Vec<String>>,
        /// Also sync enabled OSM `.osm.pbf` extracts
        #[arg(long)]
        with_osm: bool,
        /// Ignore cached ETag/Last-Modified and re-download
        #[arg(long)]
        force: bool,
    },
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Command::Init { manifest } => {
            let starter = FetchManifest::starter_poland();
            if let Err(error) = starter.save(&manifest) {
                eprintln!("Error writing {}: {error}", manifest.display());
                process::exit(1);
            }
            println!("Wrote starter feed manifest -> {}", manifest.display());
        }
        Command::Sync {
            manifest: manifest_path,
            only,
            with_osm,
            force,
        } => {
            let only_ids: Option<HashSet<String>> = only.map(|items| {
                items
                    .into_iter()
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect()
            });

            let manifest = match FetchManifest::load(&manifest_path) {
                Ok(loaded_manifest) => loaded_manifest,
                Err(error) => {
                    eprintln!(
                        "Failed to load manifest '{}': {error}",
                        manifest_path.display()
                    );
                    process::exit(1);
                }
            };

            match sync::run_sync(&manifest, only_ids.as_ref(), with_osm, force) {
                Ok(summary) => {
                    println!(
                        "Sync complete: updated={}, unchanged={}, skipped={}, failed={}",
                        summary.updated, summary.unchanged, summary.skipped, summary.failed
                    );
                    if summary.failed > 0 {
                        process::exit(2);
                    }
                }
                Err(error) => {
                    eprintln!("Sync error: {error}");
                    process::exit(1);
                }
            }
        }
    }
}
