use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use gakode_core::{Paths, Secret};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use crate::error::AccountError;

/// Serializes read-modify-write updates to `credentials.json` within this
/// process: two logins racing in the same process each load the latest
/// on-disk state before saving, so neither loses the other's entry.
static CREDENTIALS_WRITE_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

/// Loads, lets `f` mutate, then saves `credentials.json`, holding
/// [`CREDENTIALS_WRITE_LOCK`] for the whole sequence.
pub(crate) async fn update(
    paths: &Paths,
    f: impl FnOnce(&mut CredentialsFile) + Send,
) -> Result<(), AccountError> {
    let _guard = CREDENTIALS_WRITE_LOCK.lock().await;
    let mut creds = CredentialsFile::load(paths)?;
    f(&mut creds);
    creds.save(paths)
}

/// On-disk shape of `credentials.json` (IF-04): a provider name maps to a
/// provider-specific JSON object (`githubToken` or `apiKey`), so this stays
/// untyped per provider rather than one fixed schema.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CredentialsFile {
    pub version: u32,
    #[serde(default)]
    pub providers: BTreeMap<String, Value>,
}

impl CredentialsFile {
    pub fn load(paths: &Paths) -> Result<Self, AccountError> {
        let path = paths.credentials();
        match std::fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                version: 1,
                providers: BTreeMap::new(),
            }),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, paths: &Paths) -> Result<(), AccountError> {
        let path = paths.credentials();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            set_mode(parent, 0o700)?;
        }
        let body = serde_json::to_vec_pretty(self)?;
        let tmp_path = path.with_extension("json.tmp");
        {
            use std::io::Write;
            // Request mode 0600 at creation itself (not a chmod afterwards),
            // so the file is never briefly readable at a looser mode.
            #[cfg(unix)]
            let mut file = {
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&tmp_path)?
            };
            #[cfg(not(unix))]
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp_path)?;
            file.write_all(&body)?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp_path, &path)?;
        Ok(())
    }

    pub fn github_token(&self) -> Option<Secret> {
        self.providers
            .get("github-copilot")
            .and_then(|v| v.get("githubToken"))
            .and_then(|v| v.as_str())
            .map(|s| Secret::new(s.to_string()))
    }

    pub fn set_github_token(&mut self, token: &Secret) {
        self.version = 1;
        self.providers.insert(
            "github-copilot".to_string(),
            serde_json::json!({ "githubToken": token.expose() }),
        );
    }

    pub fn api_key(&self, provider: &str) -> Option<Secret> {
        self.providers
            .get(provider)
            .and_then(|v| v.get("apiKey"))
            .and_then(|v| v.as_str())
            .map(|s| Secret::new(s.to_string()))
    }

    pub fn set_api_key(&mut self, provider: &str, key: &Secret) {
        self.version = 1;
        self.providers.insert(
            provider.to_string(),
            serde_json::json!({ "apiKey": key.expose() }),
        );
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}
