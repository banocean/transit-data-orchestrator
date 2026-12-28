use std::path::PathBuf;

use clap::Args;
use transit_matcher::error::{MatcherError, MatcherResult};
use transit_matcher::report::verify::{build_verification_summary, print_verification_report};
use transit_registry::snapshot::TransitSnapshot;

#[derive(Debug, Args)]
pub struct VerifyArgs {
    #[arg(help = "Path to a TransitSnapshot (.rkyv) file")]
    pub snapshot: PathBuf,
    #[arg(long, help = "Optional search query inspecting matching stops and routes")]
    pub query: Option<String>,
    #[arg(long, help = "Emit VerificationSummary as JSON")]
    pub json: bool,
}

pub fn run(args: VerifyArgs) -> MatcherResult<()> {
    let snapshot = TransitSnapshot::load(&args.snapshot)
        .map_err(|error| MatcherError::snapshot(&args.snapshot, error.to_string()))?;
    if args.json {
        let summary = build_verification_summary(&snapshot.registry, Some(&snapshot.schedules));
        let raw_json = serde_json::to_string_pretty(&summary)
            .map_err(|error| MatcherError::serialization("stdout", error.to_string()))?;
        println!("{raw_json}");
    } else {
        let version = snapshot.schema_version;
        let exported_at = &snapshot.exported_at_utc;
        let display_path = args.snapshot.display();
        println!("Loaded TransitSnapshot v{version} (exported {exported_at}) from {display_path}");
        print_verification_report(
            &snapshot.registry,
            Some(&snapshot.schedules),
            args.query.as_deref(),
        );
    }
    Ok(())
}
