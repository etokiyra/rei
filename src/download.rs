use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use rayon::prelude::*;
use reqwest::blocking::Client;
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::ui;

#[derive(Clone, Debug)]
pub struct Job {
    pub name: String,
    pub filename: String,
    pub servers: Vec<String>,
    pub sha256: Option<String>,
    pub size: i64,
    pub path: PathBuf,
}

pub fn prefetch(config: &Config, jobs: &[Job]) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let client = Client::builder()
        .user_agent(concat!("rei/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .context("building the HTTP client")?;

    let multi = MultiProgress::new();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(config.parallel_downloads as usize)
        .build()
        .context("building the download thread pool")?;

    let results: Vec<Result<()>> = pool.install(|| {
        jobs.par_iter()
            .map(|job| fetch_one(&client, &multi, job))
            .collect()
    });

    let mut failed = 0;
    for result in results {
        if let Err(err) = result {
            failed += 1;
            ui::warn(&format!("{err}"));
        }
    }
    if failed == jobs.len() {
        bail!("all package downloads failed");
    }
    Ok(())
}

fn fetch_one(client: &Client, multi: &MultiProgress, job: &Job) -> Result<()> {
    if valid_cache(job) {
        return Ok(());
    }
    if let Some(parent) = job.path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }

    let bar = multi.add(
        ProgressBar::new(job.size.max(0) as u64).with_style(
            ProgressStyle::with_template(
                "{spinner} {msg:30} {bytes:>10}/{total_bytes:>10} [{bar:28}] {eta:>4}",
            )?
            .progress_chars("=>-")
            .tick_chars("|/-\\"),
        ),
    );
    bar.set_message(job.name.clone());
    bar.enable_steady_tick(Duration::from_millis(120));

    let mut last_error = None;
    for server in &job.servers {
        let url = format!("{}/{}", server.trim_end_matches('/'), job.filename);
        match download(client, &url, &job.path, &bar, job.sha256.as_deref()) {
            Ok(()) => {
                bar.finish_and_clear();
                let _ = download_signature(client, &url, &job.path);
                return Ok(());
            }
            Err(err) => {
                last_error = Some(err);
            }
        }
    }

    bar.finish_and_clear();
    match last_error {
        Some(err) => Err(err.context(format!("downloading {}", job.name))),
        None => bail!("no servers configured for {}", job.name),
    }
}

fn download(
    client: &Client,
    url: &str,
    dest: &Path,
    bar: &ProgressBar,
    sha256: Option<&str>,
) -> Result<()> {
    let mut response = client.get(url).send().with_context(|| url.to_string())?;
    if !response.status().is_success() {
        bail!("{} returned HTTP {}", url, response.status());
    }
    if let Some(len) = response.content_length() {
        bar.set_length(len);
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new("/tmp"));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let read = response.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        temp.write_all(&buffer[..read])?;
        bar.inc(read as u64);
    }
    temp.flush()?;

    if let Some(expected) = sha256 {
        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            bail!(
                "checksum mismatch for {}: expected {expected}, got {actual}",
                dest.display()
            );
        }
    }
    temp.persist(dest)
        .map_err(|err| err.error)
        .with_context(|| format!("writing {}", dest.display()))?;
    Ok(())
}

fn download_signature(client: &Client, url: &str, dest: &Path) -> Result<()> {
    let sig_url = format!("{url}.sig");
    let sig_path = PathBuf::from(format!("{}.sig", dest.display()));
    if sig_path.is_file() {
        return Ok(());
    }
    let response = client.get(&sig_url).send()?;
    if !response.status().is_success() {
        return Ok(());
    }
    let bytes = response.bytes()?;
    fs::write(&sig_path, &bytes)?;
    Ok(())
}

fn valid_cache(job: &Job) -> bool {
    if !job.path.is_file() {
        return false;
    }
    let Some(expected) = job.sha256.as_deref() else {
        return true;
    };
    let Ok(mut file) = File::open(&job.path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buffer[..n]),
            Err(_) => return false,
        }
    }
    hex::encode(hasher.finalize()).eq_ignore_ascii_case(expected)
}
