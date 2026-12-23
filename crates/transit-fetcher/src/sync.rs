use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;

use crate::manifest::{FeedCacheEntry, FetchManifest, FetchState};

#[derive(Debug, Default)]
pub struct SyncSummary {
    pub updated: usize,
    pub unchanged: usize,
    pub skipped: usize,
    pub failed: usize,
}

#[derive(Debug)]
pub enum FetchOutcome {
    Updated(u64),
    NotModified,
}

struct DownloadJob<'a> {
    kind: &'static str,
    id: &'a str,
    url: &'a str,
    destination: PathBuf,
    headers: &'a HashMap<String, String>,
    validate_zip: bool,
}

fn expand_env_vars(raw: &str) -> String {
    let mut output = raw.to_string();
    while let Some(start) = output.find("${") {
        let Some(relative_end) = output[start + 2..].find('}') else {
            break;
        };
        let end = start + 2 + relative_end;
        let variable_name = &output[start + 2..end];
        let value = std::env::var(variable_name).unwrap_or_default();
        output.replace_range(start..=end, &value);
    }
    output
}

/// Downloads `url` atomically to `destination` (via `<destination>.part` + rename), using `ETag`/`Last-Modified`
/// to skip unchanged files (`304 Not Modified`) and optionally validating ZIP magic bytes (`PK\x03\x04`).
fn download_atomic(
    agent: &ureq::Agent,
    key: &str,
    url: &str,
    destination: &Path,
    headers: &HashMap<String, String>,
    validate_zip: bool,
    force: bool,
    state: &Mutex<FetchState>,
) -> Result<FetchOutcome, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(parent) = destination.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut request = agent.get(url);
    for (header_key, header_value) in headers {
        request = request.set(header_key, &expand_env_vars(header_value));
    }

    if !force && destination.exists() {
        let cached = state.lock().unwrap().entries.get(key).cloned();
        if let Some(cached) = cached {
            if let Some(ref etag) = cached.etag {
                request = request.set("If-None-Match", etag);
            }
            if let Some(ref last_modified) = cached.last_modified {
                request = request.set("If-Modified-Since", last_modified);
            }
        }
    }

    let response = request.call()?;
    if response.status() == 304 {
        return Ok(FetchOutcome::NotModified);
    }

    let etag = response.header("ETag").map(str::to_string);
    let last_modified = response.header("Last-Modified").map(str::to_string);

    let part_path = destination.with_extension(format!(
        "{}.part",
        destination
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("tmp")
    ));

    let mut reader = response.into_reader();
    let mut head = [0u8; 4];
    let header_bytes_read = reader.read(&mut head)?;
    if validate_zip && (header_bytes_read < 4 || &head != b"PK\x03\x04") {
        return Err(format!("downloaded payload from {url} is not a valid ZIP archive").into());
    }

    let mut output_file = File::create(&part_path)?;
    output_file.write_all(&head[..header_bytes_read])?;
    let copied = io::copy(&mut reader, &mut output_file)? + header_bytes_read as u64;
    output_file.flush()?;
    drop(output_file);

    fs::rename(&part_path, destination)?;
    state.lock().unwrap().entries.insert(
        key.to_string(),
        FeedCacheEntry {
            etag,
            last_modified,
            bytes: copied,
            updated_at_utc: Utc::now().to_rfc3339(),
        },
    );
    Ok(FetchOutcome::Updated(copied))
}

pub fn run_sync(
    manifest: &FetchManifest,
    only_ids: Option<&HashSet<String>>,
    include_osm: bool,
    force: bool,
) -> Result<SyncSummary, Box<dyn std::error::Error>> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(300))
        .user_agent("transit-fetcher/0.1")
        .build();

    let state_path = Path::new(&manifest.state_file);
    let state = Mutex::new(FetchState::load(state_path));
    let mut summary = SyncSummary::default();
    let empty_headers = HashMap::new();
    let mut jobs: Vec<DownloadJob<'_>> = Vec::new();

    for feed in &manifest.gtfs_feeds {
        if !feed.enabled || only_ids.is_some_and(|set| !set.contains(&feed.id)) {
            summary.skipped += 1;
            continue;
        }
        jobs.push(DownloadJob {
            kind: "gtfs",
            id: &feed.id,
            url: &feed.url,
            destination: Path::new(&manifest.gtfs_dir).join(&feed.output),
            headers: &feed.headers,
            validate_zip: true,
        });
    }

    if include_osm {
        for osm in &manifest.osm_extracts {
            if !osm.enabled || only_ids.is_some_and(|set| !set.contains(&osm.id)) {
                summary.skipped += 1;
                continue;
            }
            jobs.push(DownloadJob {
                kind: "osm",
                id: &osm.id,
                url: &osm.url,
                destination: Path::new(&manifest.osm_dir).join(&osm.output),
                headers: &empty_headers,
                validate_zip: false,
            });
        }
    }

    let summary_mutex = Mutex::new(summary);

    thread::scope(|scope| {
        for job in &jobs {
            let agent = &agent;
            let state = &state;
            let summary_mutex = &summary_mutex;
            scope.spawn(move || {
                let key = format!("{}:{}", job.kind, job.id);
                let start_time = Instant::now();
                match download_atomic(
                    agent,
                    &key,
                    job.url,
                    &job.destination,
                    job.headers,
                    job.validate_zip,
                    force,
                    state,
                ) {
                    Ok(FetchOutcome::Updated(bytes)) => {
                        println!(
                            "[OK]   {}/{} -> {} ({:.2} MB in {:.2?})",
                            job.kind,
                            job.id,
                            job.destination.display(),
                            bytes as f64 / (1024.0 * 1024.0),
                            start_time.elapsed()
                        );
                        summary_mutex.lock().unwrap().updated += 1;
                    }
                    Ok(FetchOutcome::NotModified) => {
                        println!("[SKIP] {}/{} (304 Not Modified)", job.kind, job.id);
                        summary_mutex.lock().unwrap().unchanged += 1;
                    }
                    Err(error) => {
                        eprintln!("[FAIL] {}/{} ({}): {error}", job.kind, job.id, job.url);
                        summary_mutex.lock().unwrap().failed += 1;
                    }
                }
            });
        }
    });

    state.into_inner().unwrap().save(state_path)?;
    Ok(summary_mutex.into_inner().unwrap())
}
