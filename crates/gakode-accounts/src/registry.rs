use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gakode_contracts::{
    Check, CheckStatus, Initiator, ModelClient, ModelError, ModelErrorKind, ModelInfo,
    ModelRegistry, Prepared, RequestAuth, SettingsHandle, WireApi,
};
use gakode_core::config::{ModelRef, ProviderConfig};
use gakode_core::{Paths, Secret};
use gakode_openai::{ChatCompletions, Responses};
use gakode_wire::AnthropicMessages;
use gakode_wire::http::Http;
use tokio::sync::Mutex as AsyncMutex;

use crate::copilot::{CopilotEndpoints, CopilotModelEntry, CopilotSession};
use crate::error::AccountError;
use crate::store::CredentialsFile;

const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 32_000;
/// The Copilot model catalog is cached, but not forever: a limit keeps it
/// from drifting from the account's real entitlements (newly enabled
/// models, policy changes) without refetching on every call.
const DEFAULT_CATALOG_TTL: Duration = Duration::from_secs(300);

fn model_key(model: &ModelRef) -> String {
    format!("{}/{}", model.provider, model.model)
}

/// A unique-enough per-request id (ECA's `copilot-headers` sends a random
/// UUID; ours does not need to be cryptographically random, only distinct).
fn request_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = u128::from(COUNTER.fetch_add(1, Ordering::Relaxed));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = u128::from(std::process::id());
    let mixed = nanos ^ (pid << 32) ^ counter;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (mixed >> 96) as u32,
        (mixed >> 80) as u16,
        0x4000 | ((mixed >> 64) as u16 & 0x0fff),
        0x8000 | ((mixed >> 48) as u16 & 0x3fff),
        (mixed as u64) & 0xffff_ffff_ffff,
    )
}

/// Copilot's chat request headers, matching ECA's `copilot-headers` (which
/// merges in `ide-headers`) exactly: see "Upstream facts" in the plan,
/// fetched from
/// https://github.com/editor-code-assistant/eca/blob/master/src/eca/modules/providers/copilot.clj.
/// `Copilot-Vision-Request` is sent unconditionally, not only when the
/// request actually carries an image, just like ECA's source.
fn copilot_headers(
    token: &Secret,
    initiator: Initiator,
    wire_api: WireApi,
) -> Vec<(String, Secret)> {
    let mut headers = vec![
        (
            "authorization".to_string(),
            Secret::new(format!("Bearer {}", token.expose())),
        ),
        (
            "openai-intent".to_string(),
            Secret::new("conversation-panel".to_string()),
        ),
        ("x-request-id".to_string(), Secret::new(request_id())),
        (
            "x-initiator".to_string(),
            Secret::new(
                match initiator {
                    Initiator::User => "user",
                    Initiator::Agent => "agent",
                }
                .to_string(),
            ),
        ),
        ("vscode-sessionid".to_string(), Secret::new(String::new())),
        ("vscode-machineid".to_string(), Secret::new(String::new())),
        (
            "copilot-vision-request".to_string(),
            Secret::new("true".to_string()),
        ),
        (
            "editor-version".to_string(),
            Secret::new("vscode/1.107.0".to_string()),
        ),
        (
            "editor-plugin-version".to_string(),
            Secret::new("copilot-chat/0.35.0".to_string()),
        ),
        (
            "copilot-integration-id".to_string(),
            Secret::new("vscode-chat".to_string()),
        ),
    ];
    if wire_api == WireApi::Messages {
        headers.push((
            "anthropic-beta".to_string(),
            Secret::new("interleaved-thinking-2025-05-14".to_string()),
        ));
    }
    headers
}

struct CopilotAuth {
    session: Arc<CopilotSession>,
    wire_api: WireApi,
}

#[async_trait]
impl RequestAuth for CopilotAuth {
    async fn prepare(
        &self,
        initiator: Initiator,
        _has_images: bool,
    ) -> Result<Prepared, ModelError> {
        let (token, api_url) = self.session.access_token().await?;
        Ok(Prepared {
            base_url: api_url,
            headers: copilot_headers(&token, initiator, self.wire_api),
        })
    }

    async fn invalidate(&self) {
        self.session.invalidate().await;
    }
}

struct ApiKeyAuth {
    base_url: String,
    key: Secret,
}

#[async_trait]
impl RequestAuth for ApiKeyAuth {
    async fn prepare(
        &self,
        _initiator: Initiator,
        _has_images: bool,
    ) -> Result<Prepared, ModelError> {
        Ok(Prepared {
            base_url: self.base_url.clone(),
            headers: vec![("x-api-key".to_string(), self.key.clone())],
        })
    }

    async fn invalidate(&self) {}
}

type CatalogCache = Option<(Arc<BTreeMap<String, CopilotModelEntry>>, Instant)>;

/// Credentials, Copilot, key login and the model registry (IF-04).
pub struct Accounts {
    settings: Arc<SettingsHandle>,
    paths: Paths,
    endpoints: CopilotEndpoints,
    catalog_ttl: Duration,
    copilot: AsyncMutex<Option<Arc<CopilotSession>>>,
    copilot_models: AsyncMutex<CatalogCache>,
    api_keys: AsyncMutex<BTreeMap<String, Secret>>,
}

impl Accounts {
    pub fn new(settings: Arc<SettingsHandle>, paths: &Paths) -> Result<Arc<Self>, AccountError> {
        Self::new_with_endpoints(settings, paths, CopilotEndpoints::default())
    }

    /// Same as [`Accounts::new`], with injectable Copilot endpoints for tests.
    pub fn new_with_endpoints(
        settings: Arc<SettingsHandle>,
        paths: &Paths,
        endpoints: CopilotEndpoints,
    ) -> Result<Arc<Self>, AccountError> {
        Self::new_with_endpoints_and_catalog_ttl(settings, paths, endpoints, DEFAULT_CATALOG_TTL)
    }

    /// Same as [`Accounts::new_with_endpoints`], with an injectable model
    /// catalog cache lifetime for tests.
    pub fn new_with_endpoints_and_catalog_ttl(
        settings: Arc<SettingsHandle>,
        paths: &Paths,
        endpoints: CopilotEndpoints,
        catalog_ttl: Duration,
    ) -> Result<Arc<Self>, AccountError> {
        let creds = CredentialsFile::load(paths)?;
        let copilot = creds
            .github_token()
            .map(|t| Arc::new(CopilotSession::new(endpoints.clone(), t)));
        let mut api_keys = BTreeMap::new();
        for provider in creds.providers.keys() {
            if let Some(key) = creds.api_key(provider) {
                api_keys.insert(provider.clone(), key);
            }
        }
        Ok(Arc::new(Self {
            settings,
            paths: paths.clone(),
            endpoints,
            catalog_ttl,
            copilot: AsyncMutex::new(copilot),
            copilot_models: AsyncMutex::new(None),
            api_keys: AsyncMutex::new(api_keys),
        }))
    }

    pub async fn check(&self) -> Vec<Check> {
        let settings = self.settings.current();
        let mut checks = Vec::new();
        for (name, cfg) in &settings.config.providers {
            match cfg {
                ProviderConfig::Copilot => {
                    checks.push(self.check_copilot(name).await);
                }
                ProviderConfig::Anthropic {
                    base_url,
                    api_key_file,
                } => {
                    checks.push(self.check_api_key(name, base_url, api_key_file.as_deref()));
                }
                ProviderConfig::ClaudeCode { .. } => {}
            }
        }
        checks
    }

    async fn check_copilot(&self, name: &str) -> Check {
        let session = self.copilot.lock().await.clone();
        let Some(session) = session else {
            return Check {
                name: name.to_string(),
                status: CheckStatus::Warn,
                detail: "not logged in; run `gakode login copilot`".to_string(),
            };
        };
        match session.access_token().await {
            Ok(_) => Check {
                name: name.to_string(),
                status: CheckStatus::Ok,
                detail: "token valid".to_string(),
            },
            // AccountError::to_string() never interpolates a token (see
            // error.rs); a failed renewal already reads "run `gakode login
            // copilot`" on its own.
            Err(e) => Check {
                name: name.to_string(),
                status: CheckStatus::Fail,
                detail: e.to_string(),
            },
        }
    }

    fn check_api_key(&self, name: &str, base_url: &str, api_key_file: Option<&Path>) -> Check {
        if let Some(path) = api_key_file {
            return if path.exists() {
                Check {
                    name: name.to_string(),
                    status: CheckStatus::Ok,
                    detail: "key file present".to_string(),
                }
            } else {
                Check {
                    name: name.to_string(),
                    status: CheckStatus::Fail,
                    detail: format!("missing key file {}", path.display()),
                }
            };
        }
        let has_key = self
            .api_keys
            .try_lock()
            .map(|m| m.contains_key(name))
            .unwrap_or(false);
        if has_key {
            Check {
                name: name.to_string(),
                status: CheckStatus::Ok,
                detail: format!("key stored for {base_url}"),
            }
        } else {
            Check {
                name: name.to_string(),
                status: CheckStatus::Warn,
                detail: "not logged in; run `gakode login <provider> <key>`".to_string(),
            }
        }
    }

    /// `apiKeyFile` wins over a stored key (IF-04) and is read fresh every
    /// call, so a key rotated by hand or by another process is always
    /// picked up, refresh() or not.
    fn resolve_anthropic_key(
        &self,
        provider: &str,
        api_key_file: Option<&Path>,
    ) -> Result<Secret, AccountError> {
        if let Some(path) = api_key_file {
            let raw = std::fs::read_to_string(path)?;
            return Ok(Secret::new(raw.trim().to_string()));
        }
        self.api_keys
            .try_lock()
            .ok()
            .and_then(|m| m.get(provider).cloned())
            .ok_or_else(|| AccountError::NoCredentials(provider.to_string()))
    }

    /// The account's Copilot model catalog, single-flighted (the whole
    /// check-then-maybe-fetch-then-store sequence runs under one lock
    /// acquisition) and cached for at most `catalog_ttl`.
    async fn copilot_catalog(
        &self,
    ) -> Result<Arc<BTreeMap<String, CopilotModelEntry>>, AccountError> {
        let mut cached = self.copilot_models.lock().await;
        if let Some((map, fetched_at)) = cached.as_ref()
            && fetched_at.elapsed() < self.catalog_ttl
        {
            return Ok(map.clone());
        }
        let session = self
            .copilot
            .lock()
            .await
            .clone()
            .ok_or_else(|| AccountError::NoCredentials("github-copilot".to_string()))?;
        let entries = session.models().await?;
        let map: Arc<BTreeMap<String, CopilotModelEntry>> = Arc::new(entries.into_iter().collect());
        *cached = Some((map.clone(), Instant::now()));
        Ok(map)
    }

    /// Which wire API Copilot serves `model` over (IF-04: Messages, then
    /// Responses, then Chat, picked from the account's `/models` catalog).
    /// A model absent from the catalog and one present but without a known
    /// wire API are distinguished: the former is the caller's mistake
    /// (`InvalidRequest`), the latter is a real but currently unusable
    /// model (`Unsupported`).
    pub async fn copilot_wire_api(&self, model: &str) -> Result<WireApi, ModelError> {
        let catalog = self.copilot_catalog().await.map_err(ModelError::from)?;
        let entry = catalog.get(model).ok_or_else(|| ModelError {
            kind: ModelErrorKind::InvalidRequest,
            status: None,
            message: format!("model '{model}' is not in github-copilot's model list"),
        })?;
        entry.wire_api.ok_or_else(|| ModelError {
            kind: ModelErrorKind::Unsupported,
            status: None,
            message: format!("model '{model}' does not support a known wire api"),
        })
    }
}

#[async_trait]
impl ModelRegistry for Accounts {
    async fn info(&self, model: &ModelRef) -> Result<ModelInfo, ModelError> {
        let settings = self.settings.current();
        let key = model_key(model);
        let engine = settings.engine_kind(model).ok_or_else(|| ModelError {
            kind: ModelErrorKind::InvalidRequest,
            status: None,
            message: format!("model '{key}' is not configured"),
        })?;
        let cfg = settings.config.models.get(&key);
        // Context and output limits: config.json first, then the
        // provider's own list (Copilot's /models catalog), then the
        // hardcoded default.
        let catalog_entry = if matches!(
            settings.config.providers.get(&model.provider),
            Some(ProviderConfig::Copilot)
        ) {
            self.copilot_catalog()
                .await
                .ok()
                .and_then(|c| c.get(&model.model).cloned())
        } else {
            None
        };
        let context_tokens = cfg
            .and_then(|c| c.context_tokens)
            .or_else(|| catalog_entry.as_ref().and_then(|e| e.context_tokens));
        let max_output_tokens = cfg
            .and_then(|c| c.max_output_tokens)
            .or_else(|| catalog_entry.as_ref().and_then(|e| e.max_output_tokens))
            .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);
        let price = cfg.and_then(|c| c.price.clone());
        Ok(ModelInfo {
            model: model.clone(),
            engine,
            context_tokens,
            max_output_tokens,
            price,
            images: true,
        })
    }

    async fn client(&self, model: &ModelRef) -> Result<Arc<dyn ModelClient>, ModelError> {
        let settings = self.settings.current();
        let provider_cfg = settings
            .config
            .providers
            .get(&model.provider)
            .ok_or_else(|| ModelError {
                kind: ModelErrorKind::InvalidRequest,
                status: None,
                message: format!("unknown provider '{}'", model.provider),
            })?;
        match provider_cfg {
            ProviderConfig::Copilot => {
                let session = self
                    .copilot
                    .lock()
                    .await
                    .clone()
                    .ok_or_else(|| ModelError {
                        kind: ModelErrorKind::Auth,
                        status: None,
                        message: "github-copilot: not logged in; run `gakode login copilot`"
                            .to_string(),
                    })?;
                let wire_api = self.copilot_wire_api(&model.model).await?;
                let http = Http::new()?;
                let auth: Arc<dyn RequestAuth> = Arc::new(CopilotAuth { session, wire_api });
                let client: Arc<dyn ModelClient> = match wire_api {
                    WireApi::Messages => {
                        Arc::new(AnthropicMessages::new(http, model.provider.clone(), auth))
                    }
                    WireApi::Responses => {
                        Arc::new(Responses::new(http, model.provider.clone(), auth))
                    }
                    WireApi::Chat => {
                        Arc::new(ChatCompletions::new(http, model.provider.clone(), auth))
                    }
                };
                Ok(client)
            }
            ProviderConfig::Anthropic {
                base_url,
                api_key_file,
            } => {
                let key = self.resolve_anthropic_key(&model.provider, api_key_file.as_deref())?;
                let http = Http::new()?;
                let auth: Arc<dyn RequestAuth> = Arc::new(ApiKeyAuth {
                    base_url: base_url.clone(),
                    key,
                });
                Ok(Arc::new(AnthropicMessages::new(
                    http,
                    model.provider.clone(),
                    auth,
                )))
            }
            ProviderConfig::ClaudeCode { .. } => Err(ModelError {
                kind: ModelErrorKind::Unsupported,
                status: None,
                message: "claude-code models do not use ModelClient".to_string(),
            }),
        }
    }

    fn refresh(&self) {
        if let Ok(creds) = CredentialsFile::load(&self.paths) {
            if let Some(token) = creds.github_token()
                && let Ok(mut guard) = self.copilot.try_lock()
            {
                match &*guard {
                    Some(session) => session.set_github_token(token),
                    None => {
                        *guard = Some(Arc::new(CopilotSession::new(self.endpoints.clone(), token)))
                    }
                }
            }
            let mut api_keys = BTreeMap::new();
            for provider in creds.providers.keys() {
                if let Some(key) = creds.api_key(provider) {
                    api_keys.insert(provider.clone(), key);
                }
            }
            if let Ok(mut guard) = self.api_keys.try_lock() {
                *guard = api_keys;
            }
        }
        if let Ok(mut guard) = self.copilot_models.try_lock() {
            *guard = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copilot_headers_match_eca_source() {
        let token = Secret::new("tok-xyz".to_string());

        let user_headers = copilot_headers(&token, Initiator::User, WireApi::Messages);
        let get = |headers: &[(String, Secret)], name: &str| {
            headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.expose().to_string())
        };
        assert_eq!(
            get(&user_headers, "authorization"),
            Some("Bearer tok-xyz".to_string())
        );
        assert_eq!(get(&user_headers, "x-initiator"), Some("user".to_string()));
        assert_eq!(
            get(&user_headers, "openai-intent"),
            Some("conversation-panel".to_string())
        );
        assert_eq!(get(&user_headers, "vscode-sessionid"), Some(String::new()));
        assert_eq!(get(&user_headers, "vscode-machineid"), Some(String::new()));
        assert_eq!(
            get(&user_headers, "copilot-vision-request"),
            Some("true".to_string()),
            "sent unconditionally, like ECA's source"
        );
        assert_eq!(
            get(&user_headers, "editor-version"),
            Some("vscode/1.107.0".to_string())
        );
        assert_eq!(
            get(&user_headers, "editor-plugin-version"),
            Some("copilot-chat/0.35.0".to_string())
        );
        assert_eq!(
            get(&user_headers, "copilot-integration-id"),
            Some("vscode-chat".to_string())
        );
        assert_eq!(
            get(&user_headers, "anthropic-beta"),
            Some("interleaved-thinking-2025-05-14".to_string())
        );
        let request_id = get(&user_headers, "x-request-id").expect("x-request-id is present");
        assert!(!request_id.is_empty());
        assert_eq!(request_id.matches('-').count(), 4, "uuid-shaped");

        let agent_headers = copilot_headers(&token, Initiator::Agent, WireApi::Chat);
        assert_eq!(
            get(&agent_headers, "x-initiator"),
            Some("agent".to_string())
        );
        assert_eq!(
            get(&agent_headers, "anthropic-beta"),
            None,
            "anthropic-beta only applies to the Messages wire api"
        );
    }

    #[tokio::test]
    async fn api_key_file_wins_trims_and_rereads_after_refresh() {
        let dir = std::env::temp_dir().join(format!(
            "gakode-accounts-registry-unit-{}-{}",
            std::process::id(),
            request_id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let paths = Paths {
            config_file: dir.join("config.json"),
            state_dir: dir.join("state"),
            runtime_dir: dir.join("runtime"),
        };
        let key_file = dir.join("key.txt");
        std::fs::write(&key_file, "sk-file-one\n").expect("write key file");

        // Seed a stored key too, to prove the file wins over it.
        crate::store::update(&paths, |creds| {
            creds.set_api_key("anthropic", &Secret::new("sk-stored".to_string()))
        })
        .await
        .expect("seed stored key");

        let settings = gakode_contracts::testing::test_settings(
            serde_json::json!({
                "providers": {
                    "anthropic": {
                        "kind": "anthropic",
                        "baseUrl": "https://example.invalid",
                        "apiKeyFile": key_file.to_string_lossy(),
                    }
                },
                "profiles": {
                    "default": {
                        "default": { "model": "anthropic/claude", "variant": null },
                        "agents": {},
                        "extraModels": [],
                    }
                },
            }),
            vec![],
        );
        let accounts = Accounts::new(settings, &paths).expect("accounts constructs");

        let resolved = accounts
            .resolve_anthropic_key("anthropic", Some(&key_file))
            .expect("resolves");
        assert_eq!(
            resolved.expose(),
            "sk-file-one",
            "the trailing newline is removed, and the file wins over the stored key"
        );

        std::fs::write(&key_file, "sk-file-two\n").expect("rewrite key file");
        use gakode_contracts::ModelRegistry as _;
        accounts.refresh();
        let resolved_again = accounts
            .resolve_anthropic_key("anthropic", Some(&key_file))
            .expect("resolves again");
        assert_eq!(
            resolved_again.expose(),
            "sk-file-two",
            "apiKeyFile is read again, not cached, across a refresh"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
