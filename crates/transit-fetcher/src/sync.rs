use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;

use crate::manifest::{FeedCacheEntry, FetchManifest, FetchState};

const MAX_CONCURRENT_PER_HOST: usize = 2;
const MAX_DOWNLOAD_ATTEMPTS: usize = 2;
const RETRY_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub struct SyncSummary {
    pub updated: usize,
    pub unchanged: usize,
    pub skipped: usize,
    pub failed: usize,
}

#[derive(Debug)]
enum FetchOutcome {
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

/// Limits concurrent connections to any single upstream host (e.g. Geofabrik) to avoid throttling.
struct HostLimiter {
    max_per_host: usize,
    active_by_host: Mutex<HashMap<String, usize>>,
    condvar: Condvar,
}

struct HostPermit<'a> {
    limiter: &'a HostLimiter,
    host: String,
}

impl HostLimiter {
    fn new(max_per_host: usize) -> Self {
        Self {
            max_per_host: max_per_host.max(1),
            active_by_host: Mutex::new(HashMap::new()),
            condvar: Condvar::new(),
        }
    }

    fn acquire(&self, host: String) -> HostPermit<'_> {
        let mut counts = self.active_by_host.lock().unwrap();
        while counts.get(&host).copied().unwrap_or(0) >= self.max_per_host {
            counts = self.condvar.wait(counts).unwrap();
        }
        *counts.entry(host.clone()).or_insert(0) += 1;
        HostPermit {
            limiter: self,
            host,
        }
    }
}

impl Drop for HostPermit<'_> {
    fn drop(&mut self) {
        let mut counts = self.limiter.active_by_host.lock().unwrap();
        if let Some(active) = counts.get_mut(&self.host) {
            *active = active.saturating_sub(1);
            if *active == 0 {
                counts.remove(&self.host);
            }
        }
        self.limiter.condvar.notify_all();
    }
}

fn extract_host(url: &str) -> String {
    let without_scheme = url
        .split_once("://")
        .map_or(url, |(_, remainder)| remainder);
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    authority
        .split(':')
        .next()
        .unwrap_or(authority)
        .to_ascii_lowercase()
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

fn read_up_to(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buffer.len() {
        match reader.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(bytes_read) => total += bytes_read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

fn is_retryable_ureq_error(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::Status(status, _) => *status == 429 || *status >= 500,
        ureq::Error::Transport(_) => true,
    }
}

/// Downloads `job.url` atomically to `job.destination` (via `<destination>.part` + rename), using
/// `ETag`/`Last-Modified` to skip unchanged files (`304 Not Modified`) and optionally validating
/// ZIP magic bytes (`PK\x03\x04`).
fn download_atomic_once(
    agent: &ureq::Agent,
    key: &str,
    job: &DownloadJob<'_>,
    force: bool,
    state: &Mutex<FetchState>,
) -> Result<FetchOutcome, (String, bool)> {
    if let Some(parent) = job.destination.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| (error.to_string(), false))?;
    }

    let mut request = agent.get(job.url);
    for (header_key, header_value) in job.headers {
        request = request.set(header_key, &expand_env_vars(header_value));
    }

    if !force && job.destination.exists() {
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

    let response = request
        .call()
        .map_err(|error| (error.to_string(), is_retryable_ureq_error(&error)))?;
    if response.status() == 304 {
        return Ok(FetchOutcome::NotModified);
    }

    let etag = response.header("ETag").map(str::to_string);
    let last_modified = response.header("Last-Modified").map(str::to_string);

    let part_path = job.destination.with_extension(format!(
        "{}.part",
        job.destination
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("tmp")
    ));

    let mut reader = response.into_reader();
    let mut head = [0u8; 4];
    let header_bytes_read =
        read_up_to(&mut reader, &mut head).map_err(|error| (error.to_string(), true))?;
    if job.validate_zip && (header_bytes_read < 4 || &head != b"PK\x03\x04") {
        return Err((
            format!(
                "downloaded payload from {} is not a valid ZIP archive",
                job.url
            ),
            false,
        ));
    }

    let write_result = (|| -> io::Result<u64> {
        let mut output_file = File::create(&part_path)?;
        output_file.write_all(&head[..header_bytes_read])?;
        let copied = io::copy(&mut reader, &mut output_file)? + header_bytes_read as u64;
        output_file.flush()?;
        Ok(copied)
    })();

    let copied = match write_result {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = fs::remove_file(&part_path);
            return Err((error.to_string(), true));
        }
    };

    if let Err(error) = fs::rename(&part_path, &job.destination) {
        let _ = fs::remove_file(&part_path);
        return Err((error.to_string(), false));
    }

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

fn download_with_retry(
    agent: &ureq::Agent,
    key: &str,
    job: &DownloadJob<'_>,
    force: bool,
    state: &Mutex<FetchState>,
) -> Result<FetchOutcome, String> {
    let mut last_error = String::new();
    for attempt in 1..=MAX_DOWNLOAD_ATTEMPTS {
        match download_atomic_once(agent, key, job, force, state) {
            Ok(outcome) => return Ok(outcome),
            Err((error, retryable)) => {
                last_error = error;
                if !retryable || attempt == MAX_DOWNLOAD_ATTEMPTS {
                    break;
                }
                thread::sleep(RETRY_DELAY);
            }
        }
    }
    Err(last_error)
}

pub fn run_sync(
    manifest: &FetchManifest,
    only_ids: Option<&HashSet<String>>,
    include_osm: bool,
    force: bool,
    concurrency: usize,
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
    let host_limiter = HostLimiter::new(MAX_CONCURRENT_PER_HOST);
    let next_job_index = AtomicUsize::new(0);
    let worker_count = jobs.len().min(concurrency.max(1));

    thread::scope(|scope| {
        for _ in 0..worker_count {
            let agent = &agent;
            let state = &state;
            let summary_mutex = &summary_mutex;
            let host_limiter = &host_limiter;
            let next_job_index = &next_job_index;
            let jobs = &jobs;

            scope.spawn(move || {
                loop {
                    let index = next_job_index.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(index) else {
                        break;
                    };

                    let _permit = host_limiter.acquire(extract_host(job.url));
                    let key = format!("{}:{}", job.kind, job.id);
                    let start_time = Instant::now();
                    match download_with_retry(agent, &key, job, force, state) {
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
                }
            });
        }
    });

    state.into_inner().unwrap().save(state_path)?;
    Ok(summary_mutex.into_inner().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_normalized_host_from_urls() {
        assert_eq!(
            extract_host("https://download.geofabrik.de/europe/poland-latest.osm.pbf"),
            "download.geofabrik.de"
        );
        assert_eq!(
            extract_host("http://Example.COM:8080/gtfs.zip"),
            "example.com"
        );
    }

    #[test]
    fn expands_missing_env_vars_to_empty_string() {
        assert_eq!(
            expand_env_vars("Bearer ${TRANSIT_FETCHER_NONEXISTENT_VAR}"),
            "Bearer "
        );
    }
}
