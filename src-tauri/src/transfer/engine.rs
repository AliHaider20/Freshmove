//! Local "Safe Mover" engine (Step 2).
//!
//! Moves files safely inside one computer without touching Wi-Fi yet:
//! - Strict Windows path & symlink validation on every entry
//! - Small files (< 256 KiB): parallel read-ahead batching, RAM BLAKE3 verify, direct write
//! - Large files (>= 256 KiB): 1 MiB chunked streaming, `.freshmove.part`, resume offset,
//!   single-pass BLAKE3 verify, atomic rename on commit
//! - Non-destructive conflict handling (never overwrites differing existing files)
//! - Crash-proof JSONL resume journal + cooperative cancel flag

use crate::applier::path_guard::{
    ensure_safe_parent_dirs, normalize_rel_path, pick_non_conflicting_path, resolve_safe_dest,
    to_extended_path, validate_relative_path,
};
use crate::transfer::journal::{JournalEntry, TransferJournal};
use crate::transfer::model::{
    ConflictPolicy, ManifestEntry, ScanResult, SkipReason, SkippedItem, TransferOptions,
    TransferProgress, TransferSummary, DEFAULT_EXCLUDED_DIRS, LARGE_CHUNK_SIZE,
    SMALL_BATCH_MAX_BYTES, SMALL_BATCH_MAX_FILES, SMALL_FILE_THRESHOLD,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const PART_SUFFIX: &str = ".freshmove.part";

/// Compute the BLAKE3 hash of an existing file using streaming 1 MiB buffers.
pub fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(to_extended_path(path))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; LARGE_CHUNK_SIZE];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize().to_hex().to_string()))
}

/// Build the temporary `.freshmove.part` path sibling for a destination file.
pub fn part_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(PART_SUFFIX);
    PathBuf::from(os)
}

/// Verify a `.freshmove.part` file matches `expected_size` and `expected_blake3_hex`,
/// then atomically rename it into `final_dest`. Deletes the `.part` file if corrupt.
///
/// Reused by both the local Safe Mover (Step 2) and the network receiver (Step 3).
pub fn commit_verified_part(
    part_path: &Path,
    final_dest: &Path,
    expected_size: u64,
    expected_blake3_hex: &str,
) -> Result<(), SkipReason> {
    let ext_part = to_extended_path(part_path);
    let ext_final = to_extended_path(final_dest);

    let (actual_size, actual_hash) = hash_file(&ext_part).map_err(|e| {
        if is_locked_error(&e) {
            SkipReason::Locked
        } else {
            SkipReason::IoError(e.to_string())
        }
    })?;

    if actual_size != expected_size || actual_hash != expected_blake3_hex {
        let _ = fs::remove_file(&ext_part);
        return Err(SkipReason::IntegrityMismatch);
    }

    fs::rename(&ext_part, &ext_final).map_err(|e| {
        let _ = fs::remove_file(&ext_part);
        SkipReason::IoError(e.to_string())
    })?;

    Ok(())
}

/// True for OneDrive (or other cloud) files that exist only online. Reading one would
/// make Windows download it, so the scanner skips them instead of hanging on them.
pub fn is_cloud_only(meta: &fs::Metadata) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const OFFLINE: u32 = 0x0000_1000;
        const RECALL_ON_OPEN: u32 = 0x0004_0000;
        const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        meta.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = meta;
        false
    }
}

/// Build output that tools mark themselves: `CACHEDIR.TAG` (Cache Directory Tagging
/// standard, written by Cargo's `target/` and others) or a Python virtualenv's `pyvenv.cfg`.
/// Safer than guessing from folder names like "build" or "target".
fn is_rebuildable_dir(dir: &Path) -> bool {
    dir.join("CACHEDIR.TAG").is_file() || dir.join("pyvenv.cfg").is_file()
}

/// Scan a local directory tree without following symlinks or junctions.
pub fn scan_local_root(
    root_id: &str,
    root_path: &Path,
    exclude_clutter: bool,
) -> io::Result<ScanResult> {
    let canon_root = fs::canonicalize(root_path)?;
    let mut result = ScanResult {
        root_id: root_id.to_string(),
        files: Vec::new(),
        total_bytes: 0,
        small_file_count: 0,
        large_file_count: 0,
        clutter_files_skipped: 0,
        clutter_bytes_skipped: 0,
        symlinks_skipped: 0,
        cloud_only_files_skipped: 0,
        cloud_only_bytes_skipped: 0,
    };

    // A single file (e.g. a browser's `Bookmarks`) is a root of one entry named after itself.
    let root_meta = fs::metadata(&canon_root)?;
    if root_meta.is_file() {
        let name = canon_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if is_cloud_only(&root_meta) {
            result.cloud_only_files_skipped = 1;
            result.cloud_only_bytes_skipped = root_meta.len();
        } else if !name.is_empty() {
            let size = root_meta.len();
            let is_small = size < SMALL_FILE_THRESHOLD;
            result.small_file_count = is_small as u64;
            result.large_file_count = !is_small as u64;
            result.total_bytes = size;
            result.files.push(ManifestEntry {
                root_id: root_id.to_string(),
                rel_path: name,
                size,
                is_small,
            });
        }
        return Ok(result);
    }

    let mut stack = vec![(canon_root.clone(), Vec::<String>::new(), false)];

    while let Some((dir, rel_parts, in_clutter)) = stack.pop() {
        let entries = match fs::read_dir(to_extended_path(&dir)) {
            Ok(e) => e,
            Err(_) => continue,
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();

            // On Windows this comes from the directory listing itself: no extra
            // system call per file, which matters for folders with ~1M files.
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() {
                result.symlinks_skipped += 1;
                continue;
            }

            let mut next_parts = rel_parts.clone();
            next_parts.push(name.clone());

            if meta.is_dir() {
                let is_clutter_dir = exclude_clutter
                    && (in_clutter
                        || DEFAULT_EXCLUDED_DIRS.contains(&name.to_ascii_lowercase().as_str())
                        || is_rebuildable_dir(&path));
                stack.push((path, next_parts, is_clutter_dir));
            } else if meta.is_file() {
                let size = meta.len();
                if in_clutter {
                    result.clutter_files_skipped += 1;
                    result.clutter_bytes_skipped += size;
                    continue;
                }
                if is_cloud_only(&meta) {
                    result.cloud_only_files_skipped += 1;
                    result.cloud_only_bytes_skipped += size;
                    continue;
                }
                let rel_path = normalize_rel_path(&next_parts);
                let is_small = size < SMALL_FILE_THRESHOLD;
                if is_small {
                    result.small_file_count += 1;
                } else {
                    result.large_file_count += 1;
                }
                result.total_bytes += size;
                result.files.push(ManifestEntry {
                    root_id: root_id.to_string(),
                    rel_path,
                    size,
                    is_small,
                });
            }
        }
    }

    // Deterministic order makes progress bars and resume testing predictable.
    result.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(result)
}

/// Transfer files safely from `src_root` to `dst_root` using the resume journal.
pub fn transfer_local<F>(
    src_root: &Path,
    dst_root: &Path,
    journal_path: &Path,
    options: &TransferOptions,
    cancel_flag: &AtomicBool,
    mut on_progress: F,
) -> io::Result<TransferSummary>
where
    F: FnMut(TransferProgress),
{
    let started = Instant::now();
    fs::create_dir_all(dst_root)?;

    let scan = scan_local_root("local", src_root, options.exclude_clutter)?;
    let (mut journal, state) = TransferJournal::open(journal_path)?;

    let total_files = scan.files.len() as u64;
    let total_bytes = scan.total_bytes;
    let mut files_done = 0u64;
    let mut bytes_done = 0u64;

    let mut summary = TransferSummary::default();
    let mut small_queue: Vec<ManifestEntry> = Vec::new();
    let mut large_queue: Vec<ManifestEntry> = Vec::new();

    for entry in scan.files {
        // Fast skip if journal confirms this exact file already completed.
        if let Some((done_size, _)) = state.completed.get(&entry.rel_path) {
            if *done_size == entry.size {
                if let Ok(dest) = resolve_safe_dest(dst_root, &entry.rel_path) {
                    if dest.exists() {
                        summary.files_skipped_identical += 1;
                        files_done += 1;
                        bytes_done += entry.size;
                        continue;
                    }
                }
            }
        }
        if entry.is_small {
            small_queue.push(entry);
        } else {
            large_queue.push(entry);
        }
    }

    // 1. Small files: batched parallel read-ahead, RAM BLAKE3 verification, single direct write.
    let mut batch_start = 0usize;
    while batch_start < small_queue.len() {
        if cancel_flag.load(Ordering::Relaxed) {
            summary.cancelled = true;
            journal.flush()?;
            summary.elapsed_ms = started.elapsed().as_millis() as u64;
            return Ok(summary);
        }

        let mut batch_end = batch_start;
        let mut batch_bytes = 0u64;
        while batch_end < small_queue.len()
            && (batch_end - batch_start) < SMALL_BATCH_MAX_FILES
            && (batch_bytes + small_queue[batch_end].size <= SMALL_BATCH_MAX_BYTES
                || batch_end == batch_start)
        {
            batch_bytes += small_queue[batch_end].size;
            batch_end += 1;
        }

        let batch = &small_queue[batch_start..batch_end];
        let loaded = read_small_batch_parallel(src_root, batch, options.locked_file_retries);

        for (entry, read_res) in batch.iter().zip(loaded) {
            let (bytes, hash_hex) = match read_res {
                Ok(pair) => pair,
                Err(reason) => {
                    record_skip(&mut summary, &entry.rel_path, reason);
                    files_done += 1;
                    bytes_done += entry.size;
                    continue;
                }
            };

            // Verify RAM integrity before writing directly to destination (no `.part` double-scan).
            if blake3::hash(&bytes).to_hex().as_str() != hash_hex.as_str() {
                record_skip(&mut summary, &entry.rel_path, SkipReason::IntegrityMismatch);
                files_done += 1;
                bytes_done += entry.size;
                continue;
            }

            match write_small_file(
                dst_root,
                &entry.rel_path,
                &bytes,
                &hash_hex,
                options.conflict_policy,
            ) {
                Ok(WriteOutcome::Moved) => {
                    summary.files_moved += 1;
                    summary.bytes_moved += bytes.len() as u64;
                    journal.record(&JournalEntry::Completed {
                        rel_path: entry.rel_path.clone(),
                        size: bytes.len() as u64,
                        blake3_hex: hash_hex,
                    })?;
                }
                Ok(WriteOutcome::SkippedIdentical) => {
                    summary.files_skipped_identical += 1;
                    journal.record(&JournalEntry::Completed {
                        rel_path: entry.rel_path.clone(),
                        size: bytes.len() as u64,
                        blake3_hex: hash_hex,
                    })?;
                }
                Ok(WriteOutcome::SkippedExisting) => {
                    record_skip(&mut summary, &entry.rel_path, SkipReason::AlreadyExists);
                }
                Err(reason) => {
                    record_skip(&mut summary, &entry.rel_path, reason);
                }
            }

            files_done += 1;
            bytes_done += entry.size;
        }

        // Flush once per batch instead of per 4 KiB file.
        journal.flush()?;
        on_progress(TransferProgress {
            phase: "small-files".to_string(),
            files_done,
            total_files,
            bytes_done,
            total_bytes,
            current_file: batch.last().map(|e| e.rel_path.clone()),
        });

        batch_start = batch_end;
    }

    // 2. Large files: 1 MiB chunked streaming, resumable `.freshmove.part`, atomic rename.
    for entry in large_queue {
        if cancel_flag.load(Ordering::Relaxed) {
            summary.cancelled = true;
            journal.flush()?;
            summary.elapsed_ms = started.elapsed().as_millis() as u64;
            return Ok(summary);
        }

        let resume_offset = state
            .partials
            .get(&entry.rel_path)
            .filter(|(_, total)| *total == entry.size)
            .map(|(off, _)| *off)
            .unwrap_or(0);

        match transfer_large_file(
            src_root,
            dst_root,
            &entry,
            resume_offset,
            options,
            cancel_flag,
            &mut journal,
            |chunk_bytes| {
                on_progress(TransferProgress {
                    phase: "large-files".to_string(),
                    files_done,
                    total_files,
                    bytes_done: bytes_done + chunk_bytes,
                    total_bytes,
                    current_file: Some(entry.rel_path.clone()),
                });
            },
        ) {
            Ok(LargeOutcome::Moved {
                bytes_sent,
                resumed,
            }) => {
                summary.files_moved += 1;
                summary.bytes_moved += bytes_sent;
                summary.bytes_resumed += resumed;
            }
            Ok(LargeOutcome::SkippedIdentical) => {
                summary.files_skipped_identical += 1;
            }
            Ok(LargeOutcome::SkippedExisting) => {
                record_skip(&mut summary, &entry.rel_path, SkipReason::AlreadyExists);
            }
            Ok(LargeOutcome::Cancelled) => {
                summary.cancelled = true;
                journal.flush()?;
                summary.elapsed_ms = started.elapsed().as_millis() as u64;
                return Ok(summary);
            }
            Err(reason) => {
                record_skip(&mut summary, &entry.rel_path, reason);
            }
        }

        files_done += 1;
        bytes_done += entry.size;
        on_progress(TransferProgress {
            phase: "large-files".to_string(),
            files_done,
            total_files,
            bytes_done,
            total_bytes,
            current_file: Some(entry.rel_path.clone()),
        });
    }

    journal.flush()?;
    summary.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(summary)
}

pub(crate) enum WriteOutcome {
    Moved,
    SkippedIdentical,
    SkippedExisting,
}

enum LargeOutcome {
    Moved { bytes_sent: u64, resumed: u64 },
    SkippedIdentical,
    SkippedExisting,
    Cancelled,
}

/// File bytes plus BLAKE3 hex, or why the file was skipped.
pub(crate) type SmallRead = Result<(Vec<u8>, String), SkipReason>;

pub(crate) fn read_small_batch_parallel(
    src_root: &Path,
    batch: &[ManifestEntry],
    retries: u32,
) -> Vec<SmallRead> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(4)
        .min(batch.len().max(1));

    let chunk_len = batch.len().div_ceil(workers);
    let mut results: Vec<Vec<SmallRead>> = Vec::new();

    std::thread::scope(|scope| {
        let handles: Vec<_> = batch
            .chunks(chunk_len)
            .map(|slice| {
                scope.spawn(move || {
                    slice
                        .iter()
                        .map(|entry| read_small_file_with_retry(src_root, &entry.rel_path, retries))
                        .collect::<Vec<_>>()
                })
            })
            .collect();

        for handle in handles {
            results.push(handle.join().expect("read-ahead worker panicked"));
        }
    });

    results.into_iter().flatten().collect()
}

fn read_small_file_with_retry(
    src_root: &Path,
    rel_path: &str,
    retries: u32,
) -> Result<(Vec<u8>, String), SkipReason> {
    if let Err(e) = validate_relative_path(rel_path) {
        return Err(SkipReason::UnsafePath(e.to_string()));
    }
    let src_path = resolve_safe_dest(src_root, rel_path).map_err(|e| match e {
        crate::applier::path_guard::PathError::ReparsePoint(_) => SkipReason::SymlinkOrJunction,
        other => SkipReason::UnsafePath(other.to_string()),
    })?;

    for attempt in 0..=retries {
        match fs::read(to_extended_path(&src_path)) {
            Ok(bytes) => {
                let hash = blake3::hash(&bytes).to_hex().to_string();
                return Ok((bytes, hash));
            }
            Err(e) if is_locked_error(&e) && attempt < retries => {
                std::thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
            }
            Err(e) if is_locked_error(&e) => return Err(SkipReason::Locked),
            Err(e) => return Err(SkipReason::IoError(e.to_string())),
        }
    }
    Err(SkipReason::Locked)
}

pub(crate) fn write_small_file(
    dst_root: &Path,
    rel_path: &str,
    bytes: &[u8],
    expected_hash: &str,
    policy: ConflictPolicy,
) -> Result<WriteOutcome, SkipReason> {
    let dest = ensure_safe_parent_dirs(dst_root, rel_path)
        .map_err(|e| SkipReason::UnsafePath(e.to_string()))?;

    let final_dest = if dest.exists() {
        match policy {
            ConflictPolicy::SkipExisting => return Ok(WriteOutcome::SkippedExisting),
            ConflictPolicy::SkipIdenticalKeepBoth => {
                if let Ok((_, existing_hash)) = hash_file(&dest) {
                    if existing_hash == expected_hash {
                        return Ok(WriteOutcome::SkippedIdentical);
                    }
                }
                pick_non_conflicting_path(&dest)
            }
        }
    } else {
        dest
    };

    let mut file = File::create(to_extended_path(&final_dest)).map_err(|e| {
        if is_locked_error(&e) {
            SkipReason::Locked
        } else {
            SkipReason::IoError(e.to_string())
        }
    })?;
    file.write_all(bytes)
        .map_err(|e| SkipReason::IoError(e.to_string()))?;

    Ok(WriteOutcome::Moved)
}

#[allow(clippy::too_many_arguments)]
fn transfer_large_file<F>(
    src_root: &Path,
    dst_root: &Path,
    entry: &ManifestEntry,
    resume_hint: u64,
    options: &TransferOptions,
    cancel_flag: &AtomicBool,
    journal: &mut TransferJournal,
    mut on_chunk: F,
) -> Result<LargeOutcome, SkipReason>
where
    F: FnMut(u64),
{
    let src_path = resolve_safe_dest(src_root, &entry.rel_path).map_err(|e| match e {
        crate::applier::path_guard::PathError::ReparsePoint(_) => SkipReason::SymlinkOrJunction,
        other => SkipReason::UnsafePath(other.to_string()),
    })?;

    let dest = ensure_safe_parent_dirs(dst_root, &entry.rel_path)
        .map_err(|e| SkipReason::UnsafePath(e.to_string()))?;

    let (src_size, src_hash) = hash_with_retry(&src_path, options.locked_file_retries)?;

    let final_dest = if dest.exists() {
        match options.conflict_policy {
            ConflictPolicy::SkipExisting => return Ok(LargeOutcome::SkippedExisting),
            ConflictPolicy::SkipIdenticalKeepBoth => {
                if let Ok((ex_size, ex_hash)) = hash_file(&dest) {
                    if ex_size == src_size && ex_hash == src_hash {
                        journal
                            .record(&JournalEntry::Completed {
                                rel_path: entry.rel_path.clone(),
                                size: src_size,
                                blake3_hex: src_hash,
                            })
                            .map_err(|e| SkipReason::IoError(e.to_string()))?;
                        return Ok(LargeOutcome::SkippedIdentical);
                    }
                }
                pick_non_conflicting_path(&dest)
            }
        }
    } else {
        dest
    };

    let part_path = part_path_for(&final_dest);
    let ext_part = to_extended_path(&part_path);

    // Determine verified resumable offset inside `.freshmove.part`.
    let mut offset = 0u64;
    if resume_hint > 0 && resume_hint <= src_size && ext_part.exists() {
        if let Ok(meta) = fs::metadata(&ext_part) {
            if meta.len() >= resume_hint {
                offset = resume_hint;
            }
        }
    }

    let mut src_file = open_read_with_retry(&src_path, options.locked_file_retries)?;
    let mut part_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&ext_part)
        .map_err(|e| SkipReason::IoError(e.to_string()))?;

    if offset > 0 {
        part_file
            .set_len(offset)
            .map_err(|e| SkipReason::IoError(e.to_string()))?;
        part_file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| SkipReason::IoError(e.to_string()))?;
        src_file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| SkipReason::IoError(e.to_string()))?;
        on_chunk(offset);
    } else {
        part_file
            .set_len(0)
            .map_err(|e| SkipReason::IoError(e.to_string()))?;
    }

    let mut buf = vec![0u8; LARGE_CHUNK_SIZE];
    let mut written_this_run = 0u64;
    let mut current_offset = offset;
    let mut chunks_since_checkpoint = 0usize;

    loop {
        if cancel_flag.load(Ordering::Relaxed) {
            part_file
                .flush()
                .map_err(|e| SkipReason::IoError(e.to_string()))?;
            journal
                .record(&JournalEntry::Partial {
                    rel_path: entry.rel_path.clone(),
                    offset: current_offset,
                    total_size: src_size,
                })
                .map_err(|e| SkipReason::IoError(e.to_string()))?;
            journal
                .flush()
                .map_err(|e| SkipReason::IoError(e.to_string()))?;
            return Ok(LargeOutcome::Cancelled);
        }

        let n = src_file
            .read(&mut buf)
            .map_err(|e| SkipReason::IoError(e.to_string()))?;
        if n == 0 {
            break;
        }
        part_file
            .write_all(&buf[..n])
            .map_err(|e| SkipReason::IoError(e.to_string()))?;
        current_offset += n as u64;
        written_this_run += n as u64;
        chunks_since_checkpoint += 1;

        if chunks_since_checkpoint >= 4 {
            part_file
                .flush()
                .map_err(|e| SkipReason::IoError(e.to_string()))?;
            journal
                .record(&JournalEntry::Partial {
                    rel_path: entry.rel_path.clone(),
                    offset: current_offset,
                    total_size: src_size,
                })
                .map_err(|e| SkipReason::IoError(e.to_string()))?;
            journal
                .flush_if_needed(4)
                .map_err(|e| SkipReason::IoError(e.to_string()))?;
            chunks_since_checkpoint = 0;
        }
        on_chunk(current_offset);
    }

    part_file
        .flush()
        .map_err(|e| SkipReason::IoError(e.to_string()))?;
    drop(part_file);

    commit_verified_part(&part_path, &final_dest, src_size, &src_hash)?;

    journal
        .record(&JournalEntry::Completed {
            rel_path: entry.rel_path.clone(),
            size: src_size,
            blake3_hex: src_hash,
        })
        .map_err(|e| SkipReason::IoError(e.to_string()))?;
    journal
        .flush()
        .map_err(|e| SkipReason::IoError(e.to_string()))?;

    Ok(LargeOutcome::Moved {
        bytes_sent: written_this_run,
        resumed: offset,
    })
}

pub(crate) fn open_read_with_retry(path: &Path, retries: u32) -> Result<File, SkipReason> {
    let ext = to_extended_path(path);
    for attempt in 0..=retries {
        match File::open(&ext) {
            Ok(f) => return Ok(f),
            Err(e) if is_locked_error(&e) && attempt < retries => {
                std::thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
            }
            Err(e) if is_locked_error(&e) => return Err(SkipReason::Locked),
            Err(e) => return Err(SkipReason::IoError(e.to_string())),
        }
    }
    Err(SkipReason::Locked)
}

fn hash_with_retry(path: &Path, retries: u32) -> Result<(u64, String), SkipReason> {
    for attempt in 0..=retries {
        match hash_file(path) {
            Ok(res) => return Ok(res),
            Err(e) if is_locked_error(&e) && attempt < retries => {
                std::thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
            }
            Err(e) if is_locked_error(&e) => return Err(SkipReason::Locked),
            Err(e) => return Err(SkipReason::IoError(e.to_string())),
        }
    }
    Err(SkipReason::Locked)
}

pub(crate) fn record_skip(summary: &mut TransferSummary, rel_path: &str, reason: SkipReason) {
    match reason {
        SkipReason::IntegrityMismatch | SkipReason::IoError(_) | SkipReason::UnsafePath(_) => {
            summary.files_failed += 1;
        }
        _ => {
            summary.files_skipped_other += 1;
        }
    }
    summary.skipped.push(SkippedItem {
        rel_path: rel_path.to_string(),
        reason,
    });
}

fn is_locked_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        // ERROR_SHARING_VIOLATION (32) or ERROR_LOCK_VIOLATION (33).
        if matches!(err.raw_os_error(), Some(32 | 33)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "freshmove_engine_{label}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pseudo_random_bytes(len: usize, seed: u8) -> Vec<u8> {
        let mut x = seed.wrapping_add(17) as u64;
        (0..len)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 33) as u8
            })
            .collect()
    }

    #[test]
    fn moves_mixed_small_and_large_files_with_matching_hashes() {
        let root = make_temp_dir("mixed");
        let src = root.join("old_pc");
        let dst = root.join("new_pc");
        let journal = root.join("journal.jsonl");

        fs::create_dir_all(src.join("Documents/Taxes")).unwrap();
        fs::create_dir_all(src.join("Videos")).unwrap();
        fs::create_dir_all(src.join("Project/node_modules/pkg")).unwrap();

        let small_data = b"hello freshmove!".to_vec();
        let large_data = pseudo_random_bytes(2 * 1024 * 1024 + 137, 42);
        fs::write(src.join("Documents/Taxes/note.txt"), &small_data).unwrap();
        fs::write(src.join("Videos/clip.bin"), &large_data).unwrap();
        fs::write(src.join("Project/node_modules/pkg/index.js"), b"junk").unwrap();

        let cancel = AtomicBool::new(false);
        let summary = transfer_local(
            &src,
            &dst,
            &journal,
            &TransferOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();

        assert!(!summary.cancelled);
        assert_eq!(summary.files_moved, 2);
        assert_eq!(summary.files_failed, 0);
        assert!(!dst.join("Project/node_modules/pkg/index.js").exists());

        assert_eq!(
            hash_file(&src.join("Documents/Taxes/note.txt")).unwrap(),
            hash_file(&dst.join("Documents/Taxes/note.txt")).unwrap()
        );
        assert_eq!(
            hash_file(&src.join("Videos/clip.bin")).unwrap(),
            hash_file(&dst.join("Videos/clip.bin")).unwrap()
        );

        // Re-running is idempotent: skips everything already moved.
        let second = transfer_local(
            &src,
            &dst,
            &journal,
            &TransferOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(second.files_moved, 0);
        assert_eq!(second.files_skipped_identical, 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_self_tagged_build_dirs_as_clutter() {
        let root = make_temp_dir("cachedir");
        fs::create_dir_all(root.join("proj/target/debug")).unwrap();
        fs::create_dir_all(root.join("proj/.venv/Lib")).unwrap();
        fs::create_dir_all(root.join("proj/target-notes")).unwrap();
        fs::write(
            root.join("proj/target/CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55",
        )
        .unwrap();
        fs::write(root.join("proj/target/debug/app.exe"), b"exe").unwrap();
        fs::write(root.join("proj/.venv/pyvenv.cfg"), b"home = x").unwrap();
        fs::write(root.join("proj/.venv/Lib/x.py"), b"x").unwrap();
        fs::write(root.join("proj/target-notes/keep.txt"), b"keep").unwrap();

        let scan = scan_local_root("t", &root, true).unwrap();
        let kept: Vec<_> = scan.files.iter().map(|f| f.rel_path.as_str()).collect();
        assert_eq!(kept, vec!["proj/target-notes/keep.txt"]);
        assert_eq!(scan.clutter_files_skipped, 4);
        assert_eq!(scan_local_root("t", &root, false).unwrap().files.len(), 5);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn non_destructive_conflict_policy_keeps_both() {
        let root = make_temp_dir("conflict");
        let src = root.join("old_pc");
        let dst = root.join("new_pc");
        let journal = root.join("journal.jsonl");

        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();

        fs::write(src.join("report.txt"), b"new version from old pc").unwrap();
        fs::write(dst.join("report.txt"), b"different file already on new pc").unwrap();

        let cancel = AtomicBool::new(false);
        let summary = transfer_local(
            &src,
            &dst,
            &journal,
            &TransferOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(summary.files_moved, 1);
        assert_eq!(
            fs::read(dst.join("report.txt")).unwrap(),
            b"different file already on new pc"
        );
        assert_eq!(
            fs::read(dst.join("report (2).txt")).unwrap(),
            b"new version from old pc"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resumes_large_file_from_partial_checkpoint() {
        let root = make_temp_dir("resume");
        let src = root.join("old_pc");
        let dst = root.join("new_pc");
        let journal_path = root.join("journal.jsonl");

        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();

        let full = pseudo_random_bytes(3 * 1024 * 1024, 99);
        fs::write(src.join("big.bin"), &full).unwrap();

        // Simulate an interrupted transfer at 1 MiB.
        let part_offset = 1024 * 1024u64;
        let final_dest = dst.join("big.bin");
        let part = part_path_for(&final_dest);
        fs::write(&part, &full[..part_offset as usize]).unwrap();

        let (mut j, _) = TransferJournal::open(&journal_path).unwrap();
        j.record(&JournalEntry::Partial {
            rel_path: "big.bin".into(),
            offset: part_offset,
            total_size: full.len() as u64,
        })
        .unwrap();
        j.flush().unwrap();
        drop(j);

        let cancel = AtomicBool::new(false);
        let summary = transfer_local(
            &src,
            &dst,
            &journal_path,
            &TransferOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(summary.files_moved, 1);
        assert_eq!(summary.bytes_resumed, part_offset);
        assert_eq!(summary.bytes_moved, full.len() as u64 - part_offset);
        assert!(!part.exists());
        assert_eq!(
            hash_file(&src.join("big.bin")).unwrap(),
            hash_file(&final_dest).unwrap()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_single_byte_corruption_and_cleans_part() {
        let root = make_temp_dir("corrupt");
        let expected = pseudo_random_bytes(512 * 1024, 7);
        let expected_hash = blake3::hash(&expected).to_hex().to_string();

        let final_dest = root.join("video.mp4");
        let part = part_path_for(&final_dest);

        let mut corrupted = expected.clone();
        corrupted[12345] ^= 0x01; // Flip a single bit!
        fs::write(&part, &corrupted).unwrap();

        let err = commit_verified_part(&part, &final_dest, expected.len() as u64, &expected_hash)
            .unwrap_err();
        assert_eq!(err, SkipReason::IntegrityMismatch);
        assert!(
            !final_dest.exists(),
            "corrupted file must never be committed"
        );
        assert!(!part.exists(), "corrupted .part file must be removed");

        let _ = fs::remove_dir_all(&root);
    }
}
