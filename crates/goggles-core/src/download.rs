//! Installer downloads: parallel files, resumable, checksum-verified.
//!
//! Layout inside a job's download directory:
//!   `<file-id>.part`   bytes received so far (resumed with HTTP Range)
//!   `<file-id>.done`   written after verification; holds the final file name
//!   `<final-name>`     the verified installer file

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use md5::{Digest, Md5};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;

use crate::api::{GogClient, Installer, InstallerFile};
use crate::error::{Error, Result};
use crate::fsutil;

const MAX_ATTEMPTS: u32 = 4;
const WRITE_BUFFER: usize = 1 << 20;

/// A job's byte counts, for progress. `total` starts as GOG's sizes,
/// which its API rounds to whole MiB, and is corrected as each file's exact
/// size is learned, so progress can't read past 100%.
pub struct Progress {
    received: AtomicU64,
    /// Signed: corrections may briefly take it below zero.
    total: AtomicI64,
}

impl Progress {
    /// `files` are the files about to be downloaded; `fallback` is used
    /// when GOG lists no per-file sizes.
    pub fn new(files: &[InstallerFile], fallback: u64) -> Arc<Self> {
        let sum: u64 = files.iter().map(|f| f.size).sum();
        Arc::new(Progress {
            received: AtomicU64::new(0),
            total: AtomicI64::new(
                i64::try_from(if sum > 0 { sum } else { fallback }).unwrap_or(i64::MAX),
            ),
        })
    }

    pub fn done(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    /// Never less than what has arrived.
    pub fn total(&self) -> u64 {
        u64::try_from(self.total.load(Ordering::Relaxed))
            .unwrap_or(0)
            .max(self.done())
    }

    /// Swap a file's estimated size for its exact one.
    fn correct(&self, estimate: u64, exact: u64) {
        if estimate == 0 {
            // Not part of the per-file sum the total started from.
            return;
        }
        let delta = exact as i128 - estimate as i128;
        let delta = i64::try_from(delta).unwrap_or(0);
        self.total.fetch_add(delta, Ordering::Relaxed);
    }
}

pub struct DownloadOptions {
    pub parallel_files: usize,
    pub require_checksums: bool,
}

/// Download every file of `installer` into `dir`. Returns the verified file
/// paths in the installer's own order (the first is the one to run/extract).
/// `progress` is updated as bytes arrive and exact sizes are learned.
pub async fn download_installer(
    api: &Arc<GogClient>,
    installer: &Installer,
    dir: &Path,
    opts: &DownloadOptions,
    cancel: &CancellationToken,
    progress: &Arc<Progress>,
) -> Result<Vec<PathBuf>> {
    download_files(api, &installer.files, dir, opts, cancel, progress).await
}

/// Download `files` into `dir`, as [`download_installer`] does. Each file's
/// `id` names its partial and marker files, so ids must be unique in `dir`.
pub async fn download_files(
    api: &Arc<GogClient>,
    files: &[InstallerFile],
    dir: &Path,
    opts: &DownloadOptions,
    cancel: &CancellationToken,
    progress: &Arc<Progress>,
) -> Result<Vec<PathBuf>> {
    fsutil::create_private_dir(dir)?;
    let limit = Arc::new(tokio::sync::Semaphore::new(opts.parallel_files.max(1)));
    let tasks: Vec<_> = files
        .iter()
        .cloned()
        .map(|file| {
            let (api, dir, cancel, progress, limit) = (
                Arc::clone(api),
                dir.to_path_buf(),
                cancel.clone(),
                Arc::clone(progress),
                Arc::clone(&limit),
            );
            let require = opts.require_checksums;
            tokio::spawn(async move {
                let _permit = limit.acquire_owned().await.map_err(|_| Error::Cancelled)?;
                download_one_with_retry(&api, &file, &dir, require, &cancel, &progress).await
            })
        })
        .collect();
    let mut paths = Vec::with_capacity(tasks.len());
    let mut first_err = None;
    for t in tasks {
        match t.await? {
            Ok(p) => paths.push(p),
            Err(e) => {
                // Stop the sibling downloads, but keep the first real error.
                cancel.cancel();
                if first_err.is_none() || matches!(first_err, Some(Error::Cancelled)) {
                    first_err = Some(e);
                }
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(paths),
    }
}

async fn download_one_with_retry(
    api: &Arc<GogClient>,
    file: &InstallerFile,
    dir: &Path,
    require_checksums: bool,
    cancel: &CancellationToken,
    progress: &Progress,
) -> Result<PathBuf> {
    let file_key =
        fsutil::safe_file_name(&file.id).ok_or_else(|| Error::UnsafePath(file.id.clone()))?;
    let done_marker = dir.join(format!("{file_key}.done"));

    // Already downloaded and verified on an earlier run?
    if let Ok(name) = tokio::fs::read_to_string(&done_marker).await
        && let Some(name) = fsutil::safe_file_name(name.trim())
    {
        let path = dir.join(&name);
        // (Not compared with `file.size`: the API rounds it to whole MiB.
        // The file was size- and checksum-verified before the marker was written.)
        if let Ok(meta) = tokio::fs::metadata(&path).await
            && meta.is_file()
        {
            progress.correct(file.size, meta.len());
            progress.received.fetch_add(meta.len(), Ordering::Relaxed);
            return Ok(path);
        }
    }

    let mut attempt = 0;
    // Whether this file's exact size is in the total yet (once per file,
    // not per attempt).
    let sized = AtomicBool::new(false);
    loop {
        attempt += 1;
        let tally = Tally {
            progress,
            mine: AtomicU64::new(0),
            sized: &sized,
        };
        match download_one(api, file, &file_key, dir, require_checksums, cancel, &tally).await {
            Ok(path) => {
                tokio::fs::write(
                    &done_marker,
                    path.file_name().unwrap_or_default().as_encoded_bytes(),
                )
                .await?;
                return Ok(path);
            }
            Err(e @ (Error::Http(_) | Error::Incomplete | Error::Status(500..=599)))
                if attempt < MAX_ATTEMPTS =>
            {
                // Undo only this attempt's own bytes (other files are
                // downloading concurrently); the resumed attempt recounts
                // whatever is already on disk.
                tally.rollback();
                let wait = Duration::from_secs(2u64.pow(attempt));
                tracing::warn!("download of {file_key} failed ({e}); retrying in {wait:?}");
                tokio::select! {
                    _ = cancel.cancelled() => return Err(Error::Cancelled),
                    _ = tokio::time::sleep(wait) => {}
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// Bytes counted by one download attempt, mirrored into the job-wide total.
struct Tally<'a> {
    progress: &'a Progress,
    mine: AtomicU64,
    /// Whether the file's exact size is in the job's total yet.
    sized: &'a AtomicBool,
}

impl Tally<'_> {
    fn add(&self, n: u64) {
        self.mine.fetch_add(n, Ordering::Relaxed);
        self.progress.received.fetch_add(n, Ordering::Relaxed);
    }
    /// Put the file's exact size in the job's total, once.
    fn exact_size(&self, estimate: u64, exact: u64) {
        if !self.sized.swap(true, Ordering::Relaxed) {
            self.progress.correct(estimate, exact);
        }
    }
    fn rollback(&self) {
        self.progress
            .received
            .fetch_sub(self.mine.swap(0, Ordering::Relaxed), Ordering::Relaxed);
    }
}

async fn download_one(
    api: &Arc<GogClient>,
    file: &InstallerFile,
    file_key: &str,
    dir: &Path,
    require_checksums: bool,
    cancel: &CancellationToken,
    received: &Tally<'_>,
) -> Result<PathBuf> {
    // Download links expire, so resolve them fresh on every attempt.
    let link = api.resolve_downlink(&file.downlink).await?;
    let checksum = match link.checksum {
        Some(u) => api.fetch_checksum(u).await.unwrap_or_default(),
        None => Default::default(),
    };
    let expected_md5 = checksum.md5;
    if expected_md5.is_none() && require_checksums {
        return Err(Error::Install(format!(
            "GOG publishes no checksum for {file_key}, and checksums are required in settings"
        )));
    }

    let part = dir.join(format!("{file_key}.part"));
    let mut have = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if checksum.size.is_some_and(|exact| have > exact) {
        have = 0;
    }

    let mut req = api.http().get(link.cdn.clone());
    if have > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let resp = req.send().await?;
    let status = resp.status();
    if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        // Our partial file is complete or invalid: start over.
        let _ = tokio::fs::remove_file(&part).await;
        return Err(Error::Incomplete);
    }
    if !status.is_success() {
        return Err(Error::Status(status.as_u16()));
    }
    let resuming = have > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT;
    if !resuming {
        have = 0;
    }
    // Exact size: from the checksum file if GOG has one, else from the CDN.
    // Never `file.size`, which the products API rounds to whole MiB.
    let exact_size = checksum.size.or_else(|| {
        if resuming {
            content_range_total(resp.headers())
        } else {
            resp.content_length().filter(|&n| n > 0)
        }
    });
    if let Some(exact) = exact_size {
        received.exact_size(file.size, exact);
    }

    // The real file name is the last path segment of the final CDN URL.
    let final_name = resp
        .url()
        .path_segments()
        .and_then(|mut s| s.next_back().map(str::to_owned))
        .and_then(|s| fsutil::safe_file_name(&s))
        .unwrap_or_else(|| format!("{file_key}.bin"));

    // Hash what we already have, then keep hashing as bytes stream in.
    let mut hasher = if resuming {
        hash_prefix(part.clone()).await?
    } else {
        Md5::new()
    };
    let f = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(resuming)
        .truncate(!resuming)
        .open(&part)
        .await?;
    let mut out = BufWriter::with_capacity(WRITE_BUFFER, f);
    received.add(have);

    let mut stream = resp.bytes_stream();
    let mut total = have;
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                out.flush().await?;
                return Err(Error::Cancelled);
            }
            next = stream.next() => match next {
                Some(Ok(chunk)) => {
                    total += chunk.len() as u64;
                    if exact_size.is_some_and(|exact| total > exact) {
                        drop(out);
                        let _ = tokio::fs::remove_file(&part).await;
                        return Err(Error::Api(format!("{file_key} is larger than GOG said it would be")));
                    }
                    hasher.update(&chunk);
                    out.write_all(&chunk).await?;
                    received.add(chunk.len() as u64);
                }
                Some(Err(e)) => {
                    out.flush().await?;
                    return Err(e.into());
                }
                None => break,
            }
        }
    }
    out.flush().await?;
    out.into_inner().sync_all().await?;

    if exact_size.is_some_and(|exact| total != exact) {
        return Err(Error::Incomplete);
    }
    let actual = hex::encode(hasher.finalize());
    if let Some(expected) = expected_md5 {
        if actual != expected {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(Error::Checksum(final_name));
        }
    } else {
        tracing::warn!("{final_name}: GOG provides no checksum; verified size only");
    }

    let dest = dir.join(&final_name);
    tokio::fs::rename(&part, &dest).await?;
    Ok(dest)
}

async fn hash_prefix(path: PathBuf) -> Result<Md5> {
    tokio::task::spawn_blocking(move || -> Result<Md5> {
        use std::io::Read;
        let mut f = std::fs::File::open(&path)?;
        let mut h = Md5::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(h)
    })
    .await?
}

/// Total length from `Content-Range: bytes <start>-<end>/<total>`.
fn content_range_total(h: &reqwest::header::HeaderMap) -> Option<u64> {
    h.get(reqwest::header::CONTENT_RANGE)?
        .to_str()
        .ok()?
        .rsplit_once('/')?
        .1
        .trim()
        .parse()
        .ok()
        .filter(|&n| n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_total_follows_exact_sizes() {
        let f = |id: &str, size: u64| InstallerFile {
            id: id.into(),
            size,
            downlink: String::new(),
        };
        // Two files GOG rounds to 2 MiB and 1 MiB.
        let p = Progress::new(&[f("a", 2 << 20), f("b", 1 << 20)], 0);
        assert_eq!(p.total(), 3 << 20);
        p.correct(2 << 20, (2 << 20) - 1000);
        p.correct(1 << 20, (1 << 20) + 10);
        assert_eq!(p.total(), (3 << 20) - 990);
        // Never below what arrived.
        p.received.store(4 << 20, Ordering::Relaxed);
        assert_eq!(p.total(), 4 << 20);
        // No per-file sizes: the fallback stands, uncorrected.
        let p = Progress::new(&[f("a", 0)], 500);
        p.correct(0, 700);
        assert_eq!(p.total(), 500);
    }

    #[test]
    fn content_range_parsing() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(
            reqwest::header::CONTENT_RANGE,
            "bytes 100-1029701999/1029702000".parse().unwrap(),
        );
        assert_eq!(content_range_total(&h), Some(1029702000));
        h.insert(
            reqwest::header::CONTENT_RANGE,
            "bytes 0-9/*".parse().unwrap(),
        );
        assert_eq!(content_range_total(&h), None);
    }
}
