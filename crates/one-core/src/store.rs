//! The on-disk transcript: atomic writes, change detection by hash, history snapshots.

use crate::transcript::{self, Item, LineError};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Write a file atomically (temp file in the same directory, then rename).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// What [`TranscriptFile::check`] found on disk.
#[derive(Debug)]
pub enum DiskState {
    /// The file is what we last wrote.
    Unchanged,
    /// Someone (usually the model) changed the file and it parses.
    Edited { items: Vec<Item>, bytes: usize },
    /// The file changed but does not parse.
    Invalid { errors: Vec<LineError> },
    /// The file is gone.
    Missing,
}

pub struct TranscriptFile {
    path: PathBuf,
    history_dir: PathBuf,
    last_hash: Option<[u8; 32]>,
    last_bytes: usize,
    version: u64,
}

impl TranscriptFile {
    pub fn new(path: PathBuf, history_dir: PathBuf) -> Self {
        Self {
            path,
            history_dir,
            last_hash: None,
            last_bytes: 0,
            version: 0,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn history_dir(&self) -> &Path {
        &self.history_dir
    }

    /// Size in bytes of the version we last wrote.
    pub fn last_bytes(&self) -> usize {
        self.last_bytes
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Continue numbering snapshots after existing ones (used on resume).
    pub fn set_version(&mut self, v: u64) {
        self.version = v;
    }

    /// Write `items` (atomically), remember its hash, and snapshot it to `.history/<version>.jsonl`.
    pub fn write(&mut self, items: &[Item]) -> std::io::Result<()> {
        let text = transcript::serialize(items);
        let bytes = text.as_bytes();
        let hash = sha256(bytes);
        if self.last_hash == Some(hash) && self.path.exists() {
            return Ok(());
        }
        write_atomic(&self.path, bytes)?;
        self.last_hash = Some(hash);
        self.last_bytes = bytes.len();
        self.version += 1;
        std::fs::create_dir_all(&self.history_dir)?;
        write_atomic(
            &self.history_dir.join(format!("{:05}.jsonl", self.version)),
            bytes,
        )?;
        write_atomic(&self.history_dir.join("last_good.jsonl"), bytes)?;
        Ok(())
    }

    /// Adopt the current file contents as "ours" without writing (e.g. on resume).
    pub fn mark_current(&mut self) -> std::io::Result<()> {
        let bytes = std::fs::read(&self.path)?;
        self.last_hash = Some(sha256(&bytes));
        self.last_bytes = bytes.len();
        Ok(())
    }

    /// Compare the file on disk with what we last wrote.
    pub fn check(&self) -> DiskState {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return DiskState::Missing,
            Err(e) => {
                return DiskState::Invalid {
                    errors: vec![LineError {
                        line: 0,
                        message: format!("cannot read file: {e}"),
                    }],
                };
            }
        };
        if Some(sha256(&bytes)) == self.last_hash {
            return DiskState::Unchanged;
        }
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(e) => {
                return DiskState::Invalid {
                    errors: vec![LineError {
                        line: 0,
                        message: format!("not valid UTF-8: {e}"),
                    }],
                };
            }
        };
        match transcript::parse(&text) {
            Ok(items) => DiskState::Edited {
                items,
                bytes: text.len(),
            },
            Err(errors) => DiskState::Invalid { errors },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_edits_and_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = TranscriptFile::new(dir.path().join("t.jsonl"), dir.path().join(".history"));
        assert!(matches!(f.check(), DiskState::Missing));
        f.write(&[Item::user("a"), Item::user("b")]).unwrap();
        assert!(matches!(f.check(), DiskState::Unchanged));
        assert!(dir.path().join(".history/00001.jsonl").exists());

        std::fs::write(f.path(), "{\"role\":\"user\",\"text\":\"a\"}\n").unwrap();
        match f.check() {
            DiskState::Edited { items, .. } => assert_eq!(items, vec![Item::user("a")]),
            other => panic!("{other:?}"),
        }

        std::fs::write(f.path(), "{oops\n").unwrap();
        assert!(matches!(f.check(), DiskState::Invalid { .. }));
    }

    #[test]
    fn identical_write_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = TranscriptFile::new(dir.path().join("t.jsonl"), dir.path().join(".history"));
        f.write(&[Item::user("a")]).unwrap();
        f.write(&[Item::user("a")]).unwrap();
        assert_eq!(f.version(), 1);
    }
}
