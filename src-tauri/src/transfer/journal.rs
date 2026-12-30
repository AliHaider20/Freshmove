//! Crash-proof append-only JSONL resume journal.
//!
//! Records completed files and partial byte offsets for large files. If a power
//! cut or crash leaves a half-written trailing line, `load()` ignores just that
//! corrupted tail and preserves every prior confirmed record.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum JournalEntry {
    Completed {
        rel_path: String,
        size: u64,
        blake3_hex: String,
    },
    Partial {
        rel_path: String,
        offset: u64,
        total_size: u64,
    },
}

#[derive(Debug, Default)]
pub struct JournalState {
    pub completed: HashMap<String, (u64, String)>,
    pub partials: HashMap<String, (u64, u64)>,
    pub ignored_corrupt_lines: usize,
}

pub struct TransferJournal {
    path: PathBuf,
    writer: BufWriter<File>,
    pending_since_flush: usize,
}

impl TransferJournal {
    pub fn open(path: &Path) -> std::io::Result<(Self, JournalState)> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let state = Self::load_state(path)?;
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok((
            Self {
                path: path.to_path_buf(),
                writer: BufWriter::new(file),
                pending_since_flush: 0,
            },
            state,
        ))
    }

    pub fn load_state(path: &Path) -> std::io::Result<JournalState> {
        let mut state = JournalState::default();
        if !path.exists() {
            return Ok(state);
        }
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => {
                    state.ignored_corrupt_lines += 1;
                    break;
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<JournalEntry>(trimmed) {
                Ok(JournalEntry::Completed {
                    rel_path,
                    size,
                    blake3_hex,
                }) => {
                    state.partials.remove(&rel_path);
                    state.completed.insert(rel_path, (size, blake3_hex));
                }
                Ok(JournalEntry::Partial {
                    rel_path,
                    offset,
                    total_size,
                }) => {
                    if !state.completed.contains_key(&rel_path) {
                        state.partials.insert(rel_path, (offset, total_size));
                    }
                }
                Err(_) => {
                    state.ignored_corrupt_lines += 1;
                }
            }
        }
        Ok(state)
    }

    pub fn record(&mut self, entry: &JournalEntry) -> std::io::Result<()> {
        serde_json::to_writer(&mut self.writer, entry)?;
        self.writer.write_all(b"\n")?;
        self.pending_since_flush += 1;
        Ok(())
    }

    pub fn flush_if_needed(&mut self, threshold: usize) -> std::io::Result<()> {
        if self.pending_since_flush >= threshold {
            self.flush()?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        self.writer.flush()?;
        self.pending_since_flush = 0;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_truncated_trailing_line() {
        let dir =
            std::env::temp_dir().join(format!("freshmove_journal_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jpath = dir.join("session.jsonl");

        {
            let (mut j, state) = TransferJournal::open(&jpath).unwrap();
            assert!(state.completed.is_empty());
            j.record(&JournalEntry::Completed {
                rel_path: "a.txt".into(),
                size: 12,
                blake3_hex: "deadbeef".into(),
            })
            .unwrap();
            j.record(&JournalEntry::Partial {
                rel_path: "big.bin".into(),
                offset: 1024,
                total_size: 4096,
            })
            .unwrap();
            j.flush().unwrap();
        }

        // Simulate power cut mid-line.
        let mut f = OpenOptions::new().append(true).open(&jpath).unwrap();
        f.write_all(b"{\"type\":\"completed\",\"rel_pa").unwrap();
        drop(f);

        let (_j2, state) = TransferJournal::open(&jpath).unwrap();
        assert_eq!(state.ignored_corrupt_lines, 1);
        assert!(state.completed.contains_key("a.txt"));
        assert_eq!(state.partials.get("big.bin"), Some(&(1024, 4096)));

        let _ = fs::remove_dir_all(&dir);
    }
}
