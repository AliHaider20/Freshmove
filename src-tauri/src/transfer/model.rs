//! Data models for FreshMove transfers.

use serde::{Deserialize, Serialize};

/// Files strictly smaller than 256 KiB are batched in memory and written once
/// after BLAKE3 verification (avoids `.part` + rename double-touch on Windows).
pub const SMALL_FILE_THRESHOLD: u64 = 256 * 1024;

/// Streaming chunk size for large files (1 MiB).
pub const LARGE_CHUNK_SIZE: usize = 1024 * 1024;

/// Max small files bundled per read-ahead batch.
pub const SMALL_BATCH_MAX_FILES: usize = 100;

/// Max total uncompressed bytes per read-ahead batch (4 MiB).
pub const SMALL_BATCH_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Lowercase directory names treated as rebuildable clutter by default.
pub const DEFAULT_EXCLUDED_DIRS: &[&str] = &[
    "node_modules",
    ".cache",
    "$recycle.bin",
    "system volume information",
    "__pycache__",
];

/// Conflict handling on the destination PC. Defaults are strictly non-destructive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ConflictPolicy {
    /// Skip if the destination file has the exact same BLAKE3 hash; otherwise
    /// save the incoming file alongside it as `name (2).ext`.
    #[default]
    SkipIdenticalKeepBoth,
    /// Skip any file that already exists at the destination path.
    SkipExisting,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferOptions {
    pub exclude_clutter: bool,
    pub conflict_policy: ConflictPolicy,
    /// Number of retry attempts for transiently locked files.
    pub locked_file_retries: u32,
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            exclude_clutter: true,
            conflict_policy: ConflictPolicy::SkipIdenticalKeepBoth,
            locked_file_retries: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub root_id: String,
    pub rel_path: String,
    pub size: u64,
    pub is_small: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanResult {
    pub root_id: String,
    pub files: Vec<ManifestEntry>,
    pub total_bytes: u64,
    pub small_file_count: u64,
    pub large_file_count: u64,
    pub clutter_files_skipped: u64,
    pub clutter_bytes_skipped: u64,
    pub symlinks_skipped: u64,
    /// OneDrive files that are online-only (not downloaded to this PC).
    pub cloud_only_files_skipped: u64,
    pub cloud_only_bytes_skipped: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    IdenticalAlreadyPresent,
    AlreadyExists,
    Locked,
    SymlinkOrJunction,
    UnsafePath(String),
    IoError(String),
    IntegrityMismatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedItem {
    pub rel_path: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferProgress {
    pub phase: String,
    pub files_done: u64,
    pub total_files: u64,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub current_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TransferSummary {
    pub files_moved: u64,
    pub bytes_moved: u64,
    pub bytes_resumed: u64,
    pub files_skipped_identical: u64,
    pub files_skipped_other: u64,
    pub files_failed: u64,
    pub cancelled: bool,
    pub skipped: Vec<SkippedItem>,
    pub elapsed_ms: u64,
}
