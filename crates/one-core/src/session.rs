//! A session directory: transcript, outputs, meta, journal, history.

use crate::meter::Meter;
use crate::store::write_atomic;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    pub id: String,
    pub cwd: PathBuf,
    pub provider: String,
    pub model: String,
    pub created: chrono::DateTime<chrono::Utc>,
    pub updated: chrono::DateTime<chrono::Utc>,
    /// First user message, shortened (for session lists).
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub meter: Meter,
    /// Number of bash calls so far (names `outputs/<n>.txt`).
    #[serde(default)]
    pub tool_calls: u64,
    /// Next transcript item id.
    #[serde(default)]
    pub next_item_id: u64,
}

pub struct Session {
    pub dir: PathBuf,
    pub meta: Meta,
}

impl Session {
    /// Create a new session directory under `sessions_dir`.
    pub fn create(
        sessions_dir: &Path,
        cwd: &Path,
        provider: &str,
        model: &str,
    ) -> std::io::Result<Self> {
        let now = chrono::Utc::now();
        let suffix: u32 = rand::random::<u32>() & 0xffff;
        let id = format!("{}-{suffix:04x}", now.format("%Y%m%d-%H%M%S"));
        let dir = sessions_dir.join(&id);
        std::fs::create_dir_all(dir.join("outputs"))?;
        let meta = Meta {
            id,
            cwd: cwd.to_path_buf(),
            provider: provider.into(),
            model: model.into(),
            created: now,
            updated: now,
            title: String::new(),
            meter: Meter::default(),
            tool_calls: 0,
            next_item_id: 1,
        };
        let s = Self { dir, meta };
        s.save_meta()?;
        Ok(s)
    }

    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(dir.join("meta.json"))?;
        let meta: Meta = serde_json::from_str(&text)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            meta,
        })
    }

    pub fn transcript_path(&self) -> PathBuf {
        self.dir.join("transcript.jsonl")
    }
    pub fn outputs_dir(&self) -> PathBuf {
        self.dir.join("outputs")
    }
    pub fn history_dir(&self) -> PathBuf {
        self.dir.join(".history")
    }

    pub fn save_meta(&self) -> std::io::Result<()> {
        let mut m = self.meta.clone();
        m.updated = chrono::Utc::now();
        write_atomic(
            &self.dir.join("meta.json"),
            serde_json::to_string_pretty(&m)?.as_bytes(),
        )
    }

    /// Append one event to `journal.jsonl` (best effort).
    pub fn journal(&self, kind: &str, data: serde_json::Value) {
        let line =
            serde_json::json!({"t": chrono::Utc::now().to_rfc3339(), "kind": kind, "data": data});
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("journal.jsonl"))
        {
            let _ = writeln!(f, "{line}");
        }
    }

    /// List sessions, newest first.
    pub fn list(sessions_dir: &Path) -> Vec<Meta> {
        let mut out: Vec<Meta> = std::fs::read_dir(sessions_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let text = std::fs::read_to_string(e.path().join("meta.json")).ok()?;
                serde_json::from_str(&text).ok()
            })
            .collect();
        out.sort_by_key(|m| std::cmp::Reverse(m.updated));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_open_list() {
        let dir = tempfile::tempdir().unwrap();
        let s = Session::create(dir.path(), Path::new("/w"), "p", "m").unwrap();
        assert!(s.outputs_dir().is_dir());
        let s2 = Session::open(&s.dir).unwrap();
        assert_eq!(s2.meta.id, s.meta.id);
        s.journal("x", serde_json::json!({"a":1}));
        assert!(s.dir.join("journal.jsonl").exists());
        assert_eq!(Session::list(dir.path()).len(), 1);
    }
}
