use std::path::PathBuf;

use clap::Args;
use transit_matcher::error::{MatcherError, MatcherResult};
use transit_matcher::report::{MatchReport, diff_reports, print_report_diff};

#[derive(Debug, Args)]
pub struct DiffReportsArgs {
    #[arg(help = "Baseline MatchReport JSON path")]
    pub old_report: PathBuf,
    #[arg(help = "Candidate MatchReport JSON path")]
    pub new_report: PathBuf,
    #[arg(long, help = "Emit ReportDiff as JSON")]
    pub json: bool,
}

pub fn run(args: DiffReportsArgs) -> MatcherResult<()> {
    let old = MatchReport::load_json(&args.old_report)?;
    let new = MatchReport::load_json(&args.new_report)?;
    let diff = diff_reports(&old, &new);
    if args.json {
        let raw_json = serde_json::to_string_pretty(&diff)
            .map_err(|error| MatcherError::serialization("stdout", error.to_string()))?;
        println!("{raw_json}");
    } else {
        print_report_diff(&diff);
    }
    Ok(())
}
