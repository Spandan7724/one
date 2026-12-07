//! Credentials: API keys and Sign in with ChatGPT tokens, stored in `~/.config/one/auth.json` (0600).

pub mod chatgpt;
pub mod pkce;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AuthFile {
    /// Stable per-host identifier for Sign in with ChatGPT (`ext_agent_host_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    /// API keys by provider id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chatgpt: Option<chatgpt::ChatGptCredentials>,
}

/// The auth file on disk. All writes are atomic and 0600.
#[derive(Debug, Clone)]
pub struct AuthStore {
    path: PathBuf,
}

impl AuthStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> anyhow::Result<AuthFile> {
        match std::fs::read_to_string(&self.path) {
            Ok(t) if t.trim().is_empty() => Ok(AuthFile::default()),
            Ok(t) => serde_json::from_str(&t)
                .map_err(|e| anyhow::anyhow!("{}: {e}", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AuthFile::default()),
            Err(e) => Err(anyhow::anyhow!("{}: {e}", self.path.display())),
        }
    }

    pub fn save(&self, file: &AuthFile) -> anyhow::Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".auth.json.tmp{}", std::process::id()));
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(serde_json::to_string_pretty(file)?.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Load, modify, save — under an exclusive lock so concurrent `one` processes don't race.
    pub fn update<T>(
        &self,
        f: impl FnOnce(&mut AuthFile) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let _lock = self.lock()?;
        let mut file = self.load()?;
        let out = f(&mut file)?;
        self.save(&file)?;
        Ok(out)
    }

    /// An exclusive advisory lock on `auth.json.lock`, released on drop.
    pub fn lock(&self) -> anyhow::Result<std::fs::File> {
        let lock_path = self.path.with_extension("json.lock");
        if let Some(dir) = lock_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(lock_path)?;
        f.lock()?;
        Ok(f)
    }

    /// The API key for a provider: environment variable first, then auth.json.
    pub fn api_key(&self, provider: &str, env_var: Option<&str>) -> Option<String> {
        if let Some(v) = env_var
            .and_then(|v| std::env::var(v).ok())
            .filter(|v| !v.trim().is_empty())
        {
            return Some(v);
        }
        self.load().ok()?.keys.get(provider).cloned()
    }

    pub fn set_api_key(&self, provider: &str, key: &str) -> anyhow::Result<()> {
        self.update(|f| {
            f.keys.insert(provider.to_string(), key.trim().to_string());
            Ok(())
        })
    }

    pub fn remove_api_key(&self, provider: &str) -> anyhow::Result<bool> {
        self.update(|f| Ok(f.keys.remove(provider).is_some()))
    }

    /// The stable host id, created on first use (UUIDv4 URN, one of the documented formats).
    pub fn host_id(&self) -> anyhow::Result<String> {
        self.update(|f| {
            Ok(f.host_id
                .get_or_insert_with(|| format!("urn:uuid:{}", uuid::Uuid::new_v4()))
                .clone())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn keys_roundtrip_with_0600() {
        let dir = tempfile::tempdir().unwrap();
        let s = AuthStore::new(dir.path().join("auth.json"));
        s.set_api_key("openai", "sk-test\n").unwrap();
        assert_eq!(s.api_key("openai", None).as_deref(), Some("sk-test"));
        let mode = std::fs::metadata(s.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(s.remove_api_key("openai").unwrap());
        assert_eq!(s.api_key("openai", None), None);
    }

    #[test]
    fn host_id_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let s = AuthStore::new(dir.path().join("auth.json"));
        let a = s.host_id().unwrap();
        assert!(a.starts_with("urn:uuid:"));
        assert_eq!(a, s.host_id().unwrap());
    }
}
