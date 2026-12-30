//! Strict Windows path & symlink safety validation.
//!
//! FreshMove never trusts raw file paths from a sender. Every file is represented
//! as a logical `root_id` (e.g. "documents") plus a validated relative path.
//! This module rejects traversal, ADS streams, reserved device names, drive/UNC
//! prefixes, and symlinks/junctions before any filesystem write occurs.

use std::fs;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PathError {
    #[error("path is empty")]
    Empty,
    #[error("path contains null byte")]
    NullByte,
    #[error("path must be relative, not absolute or prefixed")]
    NotRelative,
    #[error("path contains traversal or invalid segment: {0}")]
    InvalidSegment(String),
    #[error("path contains invalid character '{0}'")]
    InvalidChar(char),
    #[error("path segment uses a reserved Windows device name: {0}")]
    ReservedName(String),
    #[error("path segment ends with a dot or space: {0}")]
    TrailingDotOrSpace(String),
    #[error("path escapes approved destination root")]
    EscapesRoot,
    #[error("symlink or junction encountered at {0}")]
    ReparsePoint(String),
    #[error("I/O error validating path: {0}")]
    Io(String),
}

const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validate a relative path string coming from a manifest or scanner.
///
/// Accepts `/` or `\` separators internally and returns normalized forward-slash
/// path segments guaranteed safe on Windows 10/11.
pub fn validate_relative_path(raw: &str) -> Result<Vec<String>, PathError> {
    if raw.is_empty() {
        return Err(PathError::Empty);
    }
    if raw.contains('\0') {
        return Err(PathError::NullByte);
    }
    // Reject leading slashes (absolute, root-relative, or UNC paths like \\server\share).
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(PathError::NotRelative);
    }
    // Reject drive letters (e.g. C:\foo or C:foo) and NTFS Alternate Data Streams (foo:bar).
    if raw.contains(':') {
        return Err(PathError::InvalidChar(':'));
    }

    let mut segments = Vec::new();
    for part in raw.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            return Err(PathError::InvalidSegment(part.to_string()));
        }
        validate_segment(part)?;
        segments.push(part.to_string());
    }

    if segments.is_empty() {
        return Err(PathError::Empty);
    }
    Ok(segments)
}

/// Normalize validated segments into a canonical forward-slash relative path.
pub fn normalize_rel_path(segments: &[String]) -> String {
    segments.join("/")
}

fn validate_segment(seg: &str) -> Result<(), PathError> {
    for ch in seg.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            return Err(PathError::InvalidChar(ch));
        }
    }
    if seg.ends_with('.') || seg.ends_with(' ') {
        return Err(PathError::TrailingDotOrSpace(seg.to_string()));
    }
    // Check base name before the first dot (CON.txt, nul.tar.gz, etc. are all reserved).
    let base = seg.split('.').next().unwrap_or(seg).to_ascii_uppercase();
    if RESERVED_NAMES.contains(&base.as_str()) {
        return Err(PathError::ReservedName(seg.to_string()));
    }
    Ok(())
}

/// Returns true if `path` is a symlink or directory junction.
///
/// On Windows std reports both as `is_symlink()` (name-surrogate reparse tags). Other
/// reparse points, notably OneDrive Files On-Demand files and folders, hold real data
/// and must NOT be rejected, or a OneDrive-redirected Desktop/Documents moves nothing.
pub fn is_reparse_point(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Convert a Windows path to an extended-length (`\\?\`) path so paths longer than
/// 260 characters work reliably. No-op on non-Windows or already-extended paths.
pub fn to_extended_path(path: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        // `\\?\` disables Win32 normalization, so `/` must become `\` first.
        let s = path.as_os_str().to_string_lossy().replace('/', r"\");
        if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
            return path.to_path_buf();
        }
        if let Some(unc) = s.strip_prefix(r"\\") {
            return PathBuf::from(format!(r"\\?\UNC\{unc}"));
        }
        if path.is_absolute() {
            return PathBuf::from(format!(r"\\?\{s}"));
        }
    }
    path.to_path_buf()
}

/// Resolve and validate that `root` + `rel_path` stays strictly inside `root`,
/// rejecting any symlink/junction along the way. Does NOT create directories.
pub fn resolve_safe_dest(root: &Path, raw_rel_path: &str) -> Result<PathBuf, PathError> {
    let segments = validate_relative_path(raw_rel_path)?;
    let canon_root = fs::canonicalize(root).map_err(|e| PathError::Io(e.to_string()))?;

    let mut current = canon_root.clone();
    for seg in &segments {
        current.push(seg);
        if fs::symlink_metadata(&current).is_ok() && is_reparse_point(&current) {
            return Err(PathError::ReparsePoint(current.display().to_string()));
        }
    }

    // Confirm no stray prefix or parent component snuck in.
    if current
        .components()
        .any(|c| matches!(c, Component::ParentDir))
        || !current.starts_with(&canon_root)
    {
        return Err(PathError::EscapesRoot);
    }

    Ok(current)
}

/// Create parent directories for a validated destination path one segment at a time,
/// refusing to traverse through any symlink or junction.
pub fn ensure_safe_parent_dirs(root: &Path, raw_rel_path: &str) -> Result<PathBuf, PathError> {
    let segments = validate_relative_path(raw_rel_path)?;
    let canon_root = fs::canonicalize(root).map_err(|e| PathError::Io(e.to_string()))?;

    let mut current = canon_root.clone();
    if segments.len() > 1 {
        for seg in &segments[..segments.len() - 1] {
            current.push(seg);
            if fs::symlink_metadata(&current).is_ok() {
                if is_reparse_point(&current) {
                    return Err(PathError::ReparsePoint(current.display().to_string()));
                }
            } else {
                fs::create_dir(&current).map_err(|e| PathError::Io(e.to_string()))?;
            }
        }
    }

    current.push(&segments[segments.len() - 1]);
    if fs::symlink_metadata(&current).is_ok() && is_reparse_point(&current) {
        return Err(PathError::ReparsePoint(current.display().to_string()));
    }

    if !current.starts_with(&canon_root) {
        return Err(PathError::EscapesRoot);
    }

    Ok(current)
}

/// Pick a safe non-overwriting sibling path like `photo (2).jpg`.
pub fn pick_non_conflicting_path(dest: &Path) -> PathBuf {
    if !dest.exists() {
        return dest.to_path_buf();
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new(""));
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let ext = dest
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for idx in 2u64.. {
        let candidate = parent.join(format!("{stem} ({idx}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("infinite counter exhausted")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_windows_paths() {
        assert_eq!(
            validate_relative_path("Pictures/2026/beach photo.jpg").unwrap(),
            vec!["Pictures", "2026", "beach photo.jpg"]
        );
        assert_eq!(
            validate_relative_path(r"Documents\Taxes\summary (final).pdf").unwrap(),
            vec!["Documents", "Taxes", "summary (final).pdf"]
        );
        assert_eq!(
            validate_relative_path("Notes/café-résumé.txt").unwrap(),
            vec!["Notes", "café-résumé.txt"]
        );
    }

    #[test]
    fn rejects_traversal_and_prefixes() {
        for bad in [
            "",
            "..",
            "../secret.txt",
            "docs/../secret.txt",
            r"docs\..\secret.txt",
            "./file.txt",
            "/etc/passwd",
            r"\Windows\System32\cmd.exe",
            r"\\server\share\file.txt",
            r"C:\Windows\win.ini",
            "C:relative.txt",
            "docs//double.txt",
            "docs/trailing/",
        ] {
            assert!(
                validate_relative_path(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn detects_junctions_but_not_plain_dirs() {
        let root = std::env::temp_dir().join(format!("freshmove-junction-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("real")).unwrap();
        // Junctions need no admin rights, unlike symlinks.
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("link"))
            .arg(root.join("real"))
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "mklink /J failed");
        assert!(is_reparse_point(&root.join("link")));
        assert!(!is_reparse_point(&root.join("real")));
        assert!(resolve_safe_dest(&root, "link/file.txt").is_err());
        let _ = fs::remove_dir(root.join("link"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_ads_reserved_names_and_bad_chars() {
        for bad in [
            "file.txt:hidden",
            "CON",
            "con.txt",
            "PRN.doc",
            "AUX",
            "nul.tar.gz",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9.dat",
            "bad.",
            "bad ",
            "bad\0name",
            "bad<name",
            "bad>name",
            "bad\"name",
            "bad|name",
            "bad?name",
            "bad*name",
        ] {
            assert!(
                validate_relative_path(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }
}
