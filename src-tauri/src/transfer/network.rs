//! Network transfer over a paired TLS 1.3 stream (Step 3).
//!
//! Protocol (all control messages are length-prefixed JSON frames):
//! 1. Sender -> `Offer` (file list with sizes; nothing is uploaded before approval).
//! 2. Receiver -> `Plan` (accepted? and, per file, where to start: 0, a resume
//!    offset, or SKIP when it already has the file).
//! 3. Sender streams files back-to-back with no per-file round trip:
//!    `Header::Data` + raw bytes + `Trailer` (BLAKE3 of the whole file), or `Header::Skip`.
//! 4. Sender -> `Header::Done`; receiver -> final `TransferSummary`.
//!
//! Small files are verified in RAM and written once; large files go to a resumable
//! `.freshmove.part`, are verified, then atomically renamed (same as the local engine).

use crate::applier::path_guard::{
    ensure_safe_parent_dirs, pick_non_conflicting_path, resolve_safe_dest, to_extended_path,
    validate_relative_path, PathError,
};
use crate::scanner::apps::WingetPackage;
use crate::transfer::engine::{
    commit_verified_part, hash_file, open_read_with_retry, part_path_for,
    read_small_batch_parallel, record_skip, scan_local_root, write_small_file, WriteOutcome,
};
use crate::transfer::journal::{JournalEntry, TransferJournal};
use crate::transfer::model::{
    ConflictPolicy, ManifestEntry, SkipReason, TransferOptions, TransferProgress, TransferSummary,
    LARGE_CHUNK_SIZE, SMALL_BATCH_MAX_FILES, SMALL_FILE_THRESHOLD,
};
use crate::transport::{read_json, write_json, TlsClientStream, TlsServerStream, IDLE_TIMEOUT};
use crate::winprefs::WindowsPrefs;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const SKIP: u64 = u64::MAX;

/// One selected folder or settings item, e.g. `folder:desktop`. The receiver maps the
/// id to its own location (see `scanner::destination_for`); paths never cross the wire.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferedRoot {
    pub id: String,
    /// The root is a single file (its one entry is named after the file).
    pub is_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferedFile {
    /// Index into `Offer::roots`.
    pub root: usize,
    pub rel_path: String,
    pub size: u64,
}

/// What the old PC wants to send; shown to the new PC's user for approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub roots: Vec<OfferedRoot>,
    pub files: Vec<OfferedFile>,
    pub total_bytes: u64,
    pub clutter_files_skipped: u64,
    pub clutter_bytes_skipped: u64,
    /// Apps the old PC's user chose to reinstall; installed only when the new PC's user says so.
    #[serde(default)]
    pub apps: Vec<WingetPackage>,
    /// Light/dark mode and mouse speed to apply on the new PC, if chosen.
    #[serde(default)]
    pub windows: Option<WindowsPrefs>,
}

impl Offer {
    /// Unique per file across roots; used for the resume journal and skip reports.
    fn key(&self, f: &OfferedFile) -> String {
        format!("{}/{}", self.roots[f.root].id, f.rel_path)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    accepted: bool,
    start_at: Vec<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
enum Header {
    Data { i: usize },
    Skip { i: usize, reason: SkipReason },
    Done,
}

#[derive(Serialize, Deserialize)]
struct Trailer {
    /// false when the source changed or could not be fully read while sending.
    ok: bool,
    blake3: String,
}

fn protocol_err(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn progress(
    phase: &str,
    files_done: u64,
    total_files: u64,
    bytes_done: u64,
    total_bytes: u64,
    current: &str,
) -> TransferProgress {
    TransferProgress {
        phase: phase.to_string(),
        files_done,
        total_files,
        bytes_done,
        total_bytes,
        current_file: Some(current.to_string()),
    }
}

fn source_file(src_root: &Path, rel_path: &str, retries: u32) -> Result<File, SkipReason> {
    let path = resolve_safe_dest(src_root, rel_path).map_err(|e| match e {
        PathError::ReparsePoint(_) => SkipReason::SymlinkOrJunction,
        other => SkipReason::UnsafePath(other.to_string()),
    })?;
    open_read_with_retry(&path, retries)
}

/// Old PC: offer the selected `(root id, path)` roots and apps, wait for approval, then
/// stream everything. Returns the receiver's summary (or `cancelled` if `cancel` was set).
pub fn send_selection<F>(
    stream: &mut TlsClientStream,
    roots: &[(String, PathBuf)],
    apps: &[WingetPackage],
    windows: Option<&WindowsPrefs>,
    options: &TransferOptions,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> io::Result<TransferSummary>
where
    F: FnMut(TransferProgress),
{
    let started = Instant::now();
    let mut offer = Offer {
        roots: Vec::new(),
        files: Vec::new(),
        total_bytes: 0,
        clutter_files_skipped: 0,
        clutter_bytes_skipped: 0,
        apps: apps.to_vec(),
        windows: windows.cloned(),
    };
    // Where to read each root's entries from (a file root is read from its folder).
    let mut read_roots: Vec<PathBuf> = Vec::new();
    let mut files: Vec<ManifestEntry> = Vec::new();
    let mut file_root: Vec<usize> = Vec::new();
    for (id, path) in roots {
        let scan = scan_local_root(id, path, options.exclude_clutter)?;
        let is_file = path.is_file();
        let r = offer.roots.len();
        offer.roots.push(OfferedRoot {
            id: id.clone(),
            is_file,
        });
        read_roots.push(match (is_file, path.parent()) {
            (true, Some(parent)) => parent.to_path_buf(),
            _ => path.clone(),
        });
        offer.total_bytes += scan.total_bytes;
        offer.clutter_files_skipped += scan.clutter_files_skipped;
        offer.clutter_bytes_skipped += scan.clutter_bytes_skipped;
        for f in scan.files {
            offer.files.push(OfferedFile {
                root: r,
                rel_path: f.rel_path.clone(),
                size: f.size,
            });
            files.push(f);
            file_root.push(r);
        }
    }
    let scan_total_bytes = offer.total_bytes;
    write_json(stream, &offer)?;
    stream.flush()?;

    // The new PC's user may take a while to approve.
    stream.sock.set_read_timeout(None)?;
    let plan: Plan = read_json(stream)?;
    stream.sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
    if !plan.accepted {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the new PC declined the transfer",
        ));
    }
    if plan.start_at.len() != files.len() {
        return Err(protocol_err("receiver plan does not match the offer"));
    }

    let total_files = files.len() as u64;
    let total_bytes = scan_total_bytes;
    let wanted: Vec<usize> = (0..files.len())
        .filter(|&i| plan.start_at[i] != SKIP)
        .collect();
    let mut files_done = total_files - wanted.len() as u64;
    let mut bytes_done: u64 = (0..files.len())
        .filter(|&i| plan.start_at[i] == SKIP)
        .map(|i| files[i].size)
        .sum();
    let (small, large): (Vec<usize>, Vec<usize>) =
        wanted.into_iter().partition(|&i| files[i].is_small);

    let mut w = BufWriter::with_capacity(LARGE_CHUNK_SIZE, &mut *stream);
    let mut cancelled = false;

    // 1. Small files: parallel read-ahead per batch (one root per batch), streamed back-to-back.
    let batches: Vec<&[usize]> = small
        .chunk_by(|&a, &b| file_root[a] == file_root[b])
        .flat_map(|group| group.chunks(SMALL_BATCH_MAX_FILES))
        .collect();
    for batch in batches {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let entries: Vec<ManifestEntry> = batch.iter().map(|&i| files[i].clone()).collect();
        let src_root = &read_roots[file_root[batch[0]]];
        let loaded = read_small_batch_parallel(src_root, &entries, options.locked_file_retries);
        for (&i, res) in batch.iter().zip(loaded) {
            match res {
                Ok((bytes, hash)) if bytes.len() as u64 == files[i].size => {
                    write_json(&mut w, &Header::Data { i })?;
                    w.write_all(&bytes)?;
                    write_json(
                        &mut w,
                        &Trailer {
                            ok: true,
                            blake3: hash,
                        },
                    )?;
                }
                Ok(_) => write_json(
                    &mut w,
                    &Header::Skip {
                        i,
                        reason: SkipReason::IoError("file changed while moving".into()),
                    },
                )?,
                Err(reason) => write_json(&mut w, &Header::Skip { i, reason })?,
            }
            files_done += 1;
            bytes_done += files[i].size;
        }
        if let Some(&last) = batch.last() {
            on_progress(progress(
                "small-files",
                files_done,
                total_files,
                bytes_done,
                total_bytes,
                &files[last].rel_path,
            ));
        }
    }

    // 2. Large files: read from 0 (to hash the whole file), send only from the resume offset.
    let mut buf = vec![0u8; LARGE_CHUNK_SIZE];
    'large: for &i in &large {
        if cancelled {
            break;
        }
        let entry = &files[i];
        let off = plan.start_at[i];
        if off > entry.size {
            return Err(protocol_err(
                "receiver asked to resume past the end of a file",
            ));
        }
        let src_root = &read_roots[file_root[i]];
        let mut file = match source_file(src_root, &entry.rel_path, options.locked_file_retries) {
            Ok(f) => f,
            Err(reason) => {
                write_json(&mut w, &Header::Skip { i, reason })?;
                files_done += 1;
                bytes_done += entry.size;
                continue;
            }
        };
        write_json(&mut w, &Header::Data { i })?;
        let mut hasher = blake3::Hasher::new();
        let mut pos = 0u64;
        let mut ok = true;
        while pos < entry.size {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break 'large;
            }
            let want = (entry.size - pos).min(buf.len() as u64) as usize;
            let mut n = if ok {
                file.read(&mut buf[..want]).unwrap_or(0)
            } else {
                0
            };
            if n == 0 {
                // File shrank or became unreadable: keep the stream in sync, mark it bad.
                ok = false;
                buf[..want].fill(0);
                n = want;
            }
            hasher.update(&buf[..n]);
            let end = pos + n as u64;
            if end > off {
                let skip = off.saturating_sub(pos) as usize;
                w.write_all(&buf[skip..n])?;
            }
            pos = end;
            on_progress(progress(
                "large-files",
                files_done,
                total_files,
                bytes_done + pos,
                total_bytes,
                &entry.rel_path,
            ));
        }
        if ok {
            let mut extra = [0u8; 1];
            // Still more data means the file grew while we sent it.
            ok = matches!(file.read(&mut extra), Ok(0));
        }
        write_json(
            &mut w,
            &Trailer {
                ok,
                blake3: hasher.finalize().to_hex().to_string(),
            },
        )?;
        files_done += 1;
        bytes_done += entry.size;
        on_progress(progress(
            "large-files",
            files_done,
            total_files,
            bytes_done,
            total_bytes,
            &entry.rel_path,
        ));
    }

    if !cancelled {
        write_json(&mut w, &Header::Done)?;
    }
    w.flush()?;
    drop(w);

    if cancelled {
        return Ok(TransferSummary {
            cancelled: true,
            elapsed_ms: started.elapsed().as_millis() as u64,
            ..Default::default()
        });
    }
    // The receiver may still be verifying the last large file.
    stream.sock.set_read_timeout(None)?;
    read_json(stream)
}

/// New PC: receive one offer. `dest_for` maps each root to the folder its files go
/// into (`None` = refuse that root). `approve` sees the offer before any file data is
/// accepted. A dropped connection returns `Err` after saving resume state.
pub fn receive_selection<D, A, F>(
    stream: &mut TlsServerStream,
    dest_for: D,
    journal_dir: &Path,
    options: &TransferOptions,
    approve: A,
    mut on_progress: F,
) -> io::Result<(Offer, TransferSummary)>
where
    D: Fn(&OfferedRoot) -> Option<PathBuf>,
    A: FnOnce(&Offer) -> bool,
    F: FnMut(TransferProgress),
{
    let started = Instant::now();

    // The old PC's user may still be choosing what to move.
    stream.sock.set_read_timeout(None)?;
    let offer: Offer = read_json(stream)?;
    stream.sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
    if offer.files.iter().any(|f| f.root >= offer.roots.len()) {
        return Err(protocol_err("offer refers to a root it does not list"));
    }

    let mut summary = TransferSummary::default();
    if !approve(&offer) {
        write_json(
            stream,
            &Plan {
                accepted: false,
                start_at: Vec::new(),
            },
        )?;
        stream.flush()?;
        summary.cancelled = true;
        return Ok((offer, summary));
    }

    // Each root's destination folder, created up front. `None` = this PC refuses it.
    let root_dirs: Vec<Option<PathBuf>> = offer
        .roots
        .iter()
        .map(|r| dest_for(r).filter(|d| fs::create_dir_all(d).is_ok()))
        .collect();

    let mut files_per_root = vec![0usize; offer.roots.len()];
    for f in &offer.files {
        files_per_root[f.root] += 1;
    }

    // One journal per distinct offer: a retry of the same move resumes, while a move
    // from another PC can't mistake its files for ones already received.
    let fingerprint = blake3::hash(&serde_json::to_vec(&(&offer.roots, &offer.files))?);
    fs::create_dir_all(journal_dir)?;
    let journal_path = journal_dir.join(format!("receive-{}.jsonl", &fingerprint.to_hex()[..16]));
    let (mut journal, state) = TransferJournal::open(&journal_path)?;
    let n = offer.files.len();
    let mut start_at = vec![0u64; n];
    for (i, f) in offer.files.iter().enumerate() {
        let key = offer.key(f);
        // A single-file root (e.g. `Bookmarks`) may only bring that one plain file.
        let bad_file_root = offer.roots[f.root].is_file
            && (files_per_root[f.root] != 1 || f.rel_path.contains(['/', '\\']));
        let Some(dst_root) = root_dirs[f.root].as_ref().filter(|_| !bad_file_root) else {
            record_skip(
                &mut summary,
                &key,
                SkipReason::UnsafePath("no matching place on this PC".into()),
            );
            start_at[i] = SKIP;
            continue;
        };
        // Untrusted input: reject unsafe paths before receiving a single byte.
        let dest = match validate_relative_path(&f.rel_path)
            .and_then(|_| resolve_safe_dest(dst_root, &f.rel_path))
        {
            Ok(d) => d,
            Err(e) => {
                let reason = match e {
                    PathError::ReparsePoint(_) => SkipReason::SymlinkOrJunction,
                    other => SkipReason::UnsafePath(other.to_string()),
                };
                record_skip(&mut summary, &key, reason);
                start_at[i] = SKIP;
                continue;
            }
        };
        if dest.exists() {
            if state
                .completed
                .get(&key)
                .is_some_and(|(size, _)| *size == f.size)
            {
                summary.files_skipped_identical += 1;
                start_at[i] = SKIP;
                continue;
            }
            if options.conflict_policy == ConflictPolicy::SkipExisting {
                record_skip(&mut summary, &key, SkipReason::AlreadyExists);
                start_at[i] = SKIP;
                continue;
            }
        }
        if f.size >= SMALL_FILE_THRESHOLD {
            if let Some((off, total)) = state.partials.get(&key) {
                let part_len =
                    fs::metadata(to_extended_path(&part_path_for(&dest))).map(|m| m.len());
                if *total == f.size && part_len.is_ok_and(|len| len >= *off) {
                    start_at[i] = *off;
                }
            }
        }
    }
    write_json(
        stream,
        &Plan {
            accepted: true,
            start_at: start_at.clone(),
        },
    )?;
    stream.flush()?;

    let total_files = n as u64;
    let total_bytes = offer.total_bytes;
    let mut files_done = start_at.iter().filter(|s| **s == SKIP).count() as u64;
    let mut bytes_done: u64 = (0..n)
        .filter(|&i| start_at[i] == SKIP)
        .map(|i| offer.files[i].size)
        .sum();
    let mut handled = vec![false; n];

    let mut r = BufReader::with_capacity(LARGE_CHUNK_SIZE, &mut *stream);
    loop {
        let (i, skip_reason) = match read_json::<Header>(&mut r)? {
            Header::Done => break,
            Header::Data { i } => (i, None),
            Header::Skip { i, reason } => (i, Some(reason)),
        };
        if i >= n || start_at[i] == SKIP || handled[i] {
            return Err(protocol_err("sender sent a file it was not asked for"));
        }
        handled[i] = true;
        let f = &offer.files[i];
        let key = offer.key(f);
        // Planned files always have a destination (others were marked SKIP).
        let Some(dst_root) = root_dirs[f.root].as_deref() else {
            return Err(protocol_err("sender sent a file it was not asked for"));
        };
        if let Some(reason) = skip_reason {
            record_skip(&mut summary, &key, reason);
            files_done += 1;
            bytes_done += f.size;
            continue;
        }

        if f.size < SMALL_FILE_THRESHOLD {
            let mut bytes = vec![0u8; f.size as usize];
            r.read_exact(&mut bytes)?;
            let t: Trailer = read_json(&mut r)?;
            if !t.ok {
                record_skip(
                    &mut summary,
                    &key,
                    SkipReason::IoError("file changed on the old PC".into()),
                );
            } else if blake3::hash(&bytes).to_hex().as_str() != t.blake3 {
                record_skip(&mut summary, &key, SkipReason::IntegrityMismatch);
            } else {
                let have_it = match write_small_file(
                    dst_root,
                    &f.rel_path,
                    &bytes,
                    &t.blake3,
                    options.conflict_policy,
                ) {
                    Ok(WriteOutcome::Moved) => {
                        summary.files_moved += 1;
                        summary.bytes_moved += f.size;
                        true
                    }
                    Ok(WriteOutcome::SkippedIdentical) => {
                        summary.files_skipped_identical += 1;
                        true
                    }
                    Ok(WriteOutcome::SkippedExisting) => {
                        record_skip(&mut summary, &key, SkipReason::AlreadyExists);
                        false
                    }
                    Err(reason) => {
                        record_skip(&mut summary, &key, reason);
                        false
                    }
                };
                if have_it {
                    journal.record(&JournalEntry::Completed {
                        rel_path: key.to_string(),
                        size: f.size,
                        blake3_hex: t.blake3,
                    })?;
                }
            }
            files_done += 1;
            bytes_done += f.size;
            if files_done.is_multiple_of(SMALL_BATCH_MAX_FILES as u64) {
                journal.flush()?;
                on_progress(progress(
                    "small-files",
                    files_done,
                    total_files,
                    bytes_done,
                    total_bytes,
                    &f.rel_path,
                ));
            }
        } else {
            let base = bytes_done;
            receive_large(
                &mut r,
                dst_root,
                f,
                &key,
                start_at[i],
                &mut journal,
                &mut summary,
                &mut |pos| {
                    on_progress(progress(
                        "large-files",
                        files_done,
                        total_files,
                        base + pos,
                        total_bytes,
                        &f.rel_path,
                    ))
                },
            )?;
            files_done += 1;
            bytes_done += f.size;
        }
    }
    drop(r);

    journal.flush()?;
    summary.elapsed_ms = started.elapsed().as_millis() as u64;
    on_progress(TransferProgress {
        phase: "done".into(),
        files_done,
        total_files,
        bytes_done,
        total_bytes,
        current_file: None,
    });
    write_json(stream, &summary)?;
    stream.flush()?;
    Ok((offer, summary))
}

fn open_part(part: &Path, off: u64) -> io::Result<File> {
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(to_extended_path(part))?;
    file.set_len(off)?;
    file.seek(SeekFrom::Start(off))?;
    Ok(file)
}

/// Receive one large file into its `.freshmove.part`. Disk problems skip the file but
/// keep reading so the stream stays in sync; `Err` means the connection itself failed.
#[allow(clippy::too_many_arguments)]
fn receive_large(
    r: &mut impl Read,
    dst_root: &Path,
    f: &OfferedFile,
    key: &str,
    off: u64,
    journal: &mut TransferJournal,
    summary: &mut TransferSummary,
    on_bytes: &mut dyn FnMut(u64),
) -> io::Result<()> {
    let mut problem: Option<SkipReason> = None;
    let dest: Option<PathBuf> = match ensure_safe_parent_dirs(dst_root, &f.rel_path) {
        Ok(d) => Some(d),
        Err(e) => {
            problem = Some(SkipReason::UnsafePath(e.to_string()));
            None
        }
    };
    let part = dest.as_deref().map(part_path_for);
    let mut file = match part.as_deref().map(|p| open_part(p, off)) {
        Some(Ok(file)) => Some(file),
        Some(Err(e)) => {
            problem = Some(SkipReason::IoError(e.to_string()));
            None
        }
        None => None,
    };

    let mut buf = vec![0u8; LARGE_CHUNK_SIZE];
    let mut pos = off;
    let mut chunks = 0usize;
    let checkpoint = |journal: &mut TransferJournal, pos: u64| {
        journal.record(&JournalEntry::Partial {
            rel_path: key.to_string(),
            offset: pos,
            total_size: f.size,
        })
    };
    while pos < f.size {
        let want = (f.size - pos).min(buf.len() as u64) as usize;
        if let Err(e) = r.read_exact(&mut buf[..want]) {
            // Connection lost: remember how far we got so the next run resumes here.
            if file.as_mut().is_some_and(|fl| fl.flush().is_ok()) {
                checkpoint(journal, pos)?;
                journal.flush()?;
            }
            return Err(e);
        }
        if let Some(fl) = file.as_mut() {
            if let Err(e) = fl.write_all(&buf[..want]) {
                problem = Some(SkipReason::IoError(e.to_string()));
                file = None;
            }
        }
        pos += want as u64;
        chunks += 1;
        if chunks % 4 == 0 && file.is_some() {
            checkpoint(journal, pos)?;
            journal.flush_if_needed(4)?;
        }
        on_bytes(pos);
    }
    let t: Trailer = read_json(r)?;
    drop(file);

    let (Some(dest), Some(part)) = (dest, part) else {
        record_skip(
            summary,
            key,
            problem.unwrap_or(SkipReason::UnsafePath("bad path".into())),
        );
        return Ok(());
    };
    if problem.is_some() || !t.ok {
        let _ = fs::remove_file(to_extended_path(&part));
        let reason = problem.unwrap_or(SkipReason::IoError("file changed on the old PC".into()));
        record_skip(summary, key, reason);
        return Ok(());
    }

    let completed = |journal: &mut TransferJournal| -> io::Result<()> {
        journal.record(&JournalEntry::Completed {
            rel_path: key.to_string(),
            size: f.size,
            blake3_hex: t.blake3.clone(),
        })?;
        journal.flush()
    };
    let final_dest = if dest.exists() {
        if hash_file(&dest).is_ok_and(|(size, hash)| size == f.size && hash == t.blake3) {
            let _ = fs::remove_file(to_extended_path(&part));
            summary.files_skipped_identical += 1;
            return completed(journal);
        }
        pick_non_conflicting_path(&dest)
    } else {
        dest
    };
    match commit_verified_part(&part, &final_dest, f.size, &t.blake3) {
        Ok(()) => {
            summary.files_moved += 1;
            summary.bytes_moved += f.size - off;
            summary.bytes_resumed += off;
            completed(journal)
        }
        Err(reason) => {
            record_skip(summary, key, reason);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::{accept_paired, connect_paired, PairingCode};
    use crate::transport;
    use std::net::TcpListener;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("freshmove-net-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn bytes(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed;
        (0..len)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 33) as u8
            })
            .collect()
    }

    type Mapper = Box<dyn Fn(&OfferedRoot) -> Option<PathBuf> + Send>;

    /// Pair two endpoints over loopback and run one transfer.
    fn run_roots(
        roots: Vec<(String, PathBuf)>,
        apps: Vec<WingetPackage>,
        dest_for: Mapper,
        journal: &Path,
        approve: bool,
        cancel_after_bytes: Option<u64>,
    ) -> (
        io::Result<TransferSummary>,
        io::Result<(Offer, TransferSummary)>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut code = PairingCode::new().unwrap();
        let typed = code.code().to_string();
        let journal = journal.to_path_buf();
        let receiver = std::thread::spawn(move || {
            let (mut s, _) = accept_paired(
                &listener,
                transport::server_config().unwrap(),
                &mut code,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
            receive_selection(
                &mut s,
                dest_for,
                &journal,
                &TransferOptions::default(),
                |_| approve,
                |_| {},
            )
        });

        let (mut s, _) = connect_paired(addr, &typed).unwrap();
        let cancel = AtomicBool::new(false);
        let sent = send_selection(
            &mut s,
            &roots,
            &apps,
            None,
            &TransferOptions::default(),
            &cancel,
            |p| {
                if cancel_after_bytes.is_some_and(|limit| p.bytes_done > limit) {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        );
        drop(s); // closes the connection, like the old PC going away
        (sent, receiver.join().unwrap())
    }

    /// One folder root, received into `dst`.
    fn run(
        src: &Path,
        dst: &Path,
        journal: &Path,
        approve: bool,
        cancel_after_bytes: Option<u64>,
    ) -> (io::Result<TransferSummary>, io::Result<TransferSummary>) {
        let dst = dst.to_path_buf();
        let (sent, recv) = run_roots(
            vec![("folder:test".into(), src.to_path_buf())],
            Vec::new(),
            Box::new(move |_| Some(dst.clone())),
            journal,
            approve,
            cancel_after_bytes,
        );
        (sent, recv.map(|(_, s)| s))
    }

    #[test]
    fn moves_several_roots_and_a_single_file_root_with_apps() {
        let root = temp_dir("multi");
        let (docs, cfg) = (root.join("old/Docs"), root.join("old/AppData"));
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&cfg).unwrap();
        fs::write(docs.join("same-name.txt"), b"from docs").unwrap();
        fs::write(cfg.join("Bookmarks"), b"{\"bookmarks\":1}").unwrap();
        fs::write(cfg.join("Cookies"), b"must not travel").unwrap();
        let new_docs = root.join("new/Documents");
        let new_profile = root.join("new/Profile");
        let apps = vec![WingetPackage {
            id: "Git.Git".into(),
            version: None,
            source: "winget".into(),
        }];

        let (nd, np) = (new_docs.clone(), new_profile.clone());
        let (sent, recv) = run_roots(
            vec![
                ("folder:documents".into(), docs.clone()),
                ("settings:chrome-bookmarks:0".into(), cfg.join("Bookmarks")),
                ("settings:unknown:0".into(), docs.clone()),
            ],
            apps.clone(),
            Box::new(move |r| match r.id.as_str() {
                "folder:documents" => Some(nd.clone()),
                "settings:chrome-bookmarks:0" if r.is_file => Some(np.clone()),
                _ => None, // the new PC refuses ids it doesn't know
            }),
            &root.join("j.jsonl"),
            true,
            None,
        );
        let (offer, summary) = recv.unwrap();
        assert_eq!(sent.unwrap().files_moved, 2);
        assert_eq!(summary.files_moved, 2, "{:?}", summary.skipped);
        assert_eq!(offer.apps, apps);
        assert_eq!(
            fs::read(new_docs.join("same-name.txt")).unwrap(),
            b"from docs"
        );
        assert_eq!(
            fs::read(new_profile.join("Bookmarks")).unwrap(),
            b"{\"bookmarks\":1}"
        );
        assert!(!new_profile.join("Cookies").exists());
        assert!(summary
            .skipped
            .iter()
            .any(|s| s.rel_path == "settings:unknown:0/same-name.txt"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn moves_folder_over_encrypted_link_and_skips_on_rerun() {
        let root = temp_dir("e2e");
        let (src, dst, journal) = (root.join("old"), root.join("new"), root.join("j.jsonl"));
        fs::create_dir_all(src.join("Docs/Deep")).unwrap();
        fs::create_dir_all(src.join("app/node_modules/x")).unwrap();
        for k in 0..250 {
            fs::write(
                src.join(format!("Docs/Deep/note{k}.txt")),
                bytes(100 + k * 7, k as u64),
            )
            .unwrap();
        }
        fs::write(src.join("Docs/empty.txt"), b"").unwrap();
        fs::write(src.join("video.bin"), bytes(3 * 1024 * 1024 + 11, 99)).unwrap();
        fs::write(src.join("app/node_modules/x/junk.js"), b"junk").unwrap();

        let (sent, recv) = run(&src, &dst, &journal, true, None);
        let (sent, recv) = (sent.unwrap(), recv.unwrap());
        assert_eq!(recv.files_moved, 252, "{:?}", recv.skipped);
        assert_eq!(sent.files_moved, recv.files_moved);
        assert_eq!(recv.files_failed, 0);
        assert!(!dst.join("app/node_modules/x/junk.js").exists());
        for rel in [
            "Docs/Deep/note0.txt",
            "Docs/Deep/note249.txt",
            "Docs/empty.txt",
            "video.bin",
        ] {
            assert_eq!(
                hash_file(&src.join(rel)).unwrap(),
                hash_file(&dst.join(rel)).unwrap(),
                "{rel}"
            );
        }

        let (_, again) = run(&src, &dst, &journal, true, None);
        let again = again.unwrap();
        assert_eq!(again.files_moved, 0);
        assert_eq!(again.files_skipped_identical, 252);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resumes_large_file_after_connection_drop() {
        let root = temp_dir("resume");
        let (src, dst, journal) = (root.join("old"), root.join("new"), root.join("j.jsonl"));
        fs::create_dir_all(&src).unwrap();
        let big = bytes(12 * 1024 * 1024 + 5, 7);
        fs::write(src.join("big.iso"), &big).unwrap();

        let (sent, recv) = run(&src, &dst, &journal, true, Some(6 * 1024 * 1024));
        assert!(sent.unwrap().cancelled);
        assert!(recv.is_err(), "receiver should see the dropped connection");
        assert!(!dst.join("big.iso").exists());

        let (_, recv) = run(&src, &dst, &journal, true, None);
        let recv = recv.unwrap();
        assert_eq!(recv.files_moved, 1);
        assert!(
            recv.bytes_resumed >= 4 * 1024 * 1024,
            "resumed only {}",
            recv.bytes_resumed
        );
        assert_eq!(fs::read(dst.join("big.iso")).unwrap(), big);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn declined_offer_sends_nothing() {
        let root = temp_dir("decline");
        let (src, dst, journal) = (root.join("old"), root.join("new"), root.join("j.jsonl"));
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), b"secret").unwrap();

        let (sent, recv) = run(&src, &dst, &journal, false, None);
        assert_eq!(sent.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(recv.unwrap().cancelled);
        assert!(!dst.join("a.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
