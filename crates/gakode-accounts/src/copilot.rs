use std::time::Duration;

use gakode_contracts::WireApi;
use gakode_core::{Paths, Secret};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::AccountError;

const DEFAULT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const TOKEN_RENEW_MAX_ATTEMPTS: u32 = 2;
const TOKEN_RENEW_RETRY_DELAY: Duration = Duration::from_millis(250);
const DEVICE_POLL_MAX_ATTEMPTS: u32 = 180;

fn ide_headers() -> [(&'static str, &'static str); 3] {
    [
        ("editor-version", "vscode/1.107.0"),
        ("editor-plugin-version", "copilot-chat/0.35.0"),
        ("copilot-integration-id", "vscode-chat"),
    ]
}

/// api.github.com answers 403 to any request without a `User-Agent`, and
/// reqwest sends none by default.
fn http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .user_agent(concat!("gakode/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// Injectable base URLs for GitHub's OAuth device flow and the Copilot token
/// endpoint. Production code uses `Default`; tests point both at a local
/// fake server so no real GitHub endpoint is ever contacted.
#[derive(Debug, Clone)]
pub struct CopilotEndpoints {
    pub oauth_base: String,
    pub token_base: String,
}

impl Default for CopilotEndpoints {
    fn default() -> Self {
        Self {
            oauth_base: "https://github.com".to_string(),
            token_base: "https://api.github.com".to_string(),
        }
    }
}

/// The device code shown to the user mid-login (IF-04).
#[derive(Debug, Clone)]
pub struct DeviceCode {
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in_s: u64,
}

struct DeviceAuth {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in_s: u64,
    interval_s: u64,
}

#[derive(Debug, Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
}

fn default_interval() -> u64 {
    5
}

async fn start_device_flow(
    endpoints: &CopilotEndpoints,
    http: &reqwest::Client,
) -> Result<DeviceAuth, AccountError> {
    let resp = http
        .post(format!("{}/login/device/code", endpoints.oauth_base))
        .header("accept", "application/json")
        .json(&serde_json::json!({ "client_id": DEFAULT_CLIENT_ID, "scope": "read:user" }))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(AccountError::Other(format!(
            "github device code request failed: {status}"
        )));
    }
    let body: DeviceCodeResponse = resp.json().await?;
    Ok(DeviceAuth {
        device_code: body.device_code,
        user_code: body.user_code,
        verification_uri: body.verification_uri,
        expires_in_s: body.expires_in,
        interval_s: body.interval.max(1),
    })
}

enum PollOutcome {
    Pending,
    SlowDown,
    Denied,
    Expired,
    Success(Secret),
}

#[derive(Debug, Deserialize, Default)]
struct AccessTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
}

async fn poll_access_token(
    endpoints: &CopilotEndpoints,
    http: &reqwest::Client,
    device_code: &str,
) -> Result<PollOutcome, AccountError> {
    let resp = http
        .post(format!("{}/login/oauth/access_token", endpoints.oauth_base))
        .header("accept", "application/json")
        .json(&serde_json::json!({
            "client_id": DEFAULT_CLIENT_ID,
            "device_code": device_code,
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
        }))
        .send()
        .await?;
    let status = resp.status();
    let body: AccessTokenResponse = resp.json().await.unwrap_or_default();
    if let Some(token) = body.access_token {
        return Ok(PollOutcome::Success(Secret::new(token)));
    }
    match body.error.as_deref() {
        Some("authorization_pending") => Ok(PollOutcome::Pending),
        Some("slow_down") => Ok(PollOutcome::SlowDown),
        Some("access_denied") => Ok(PollOutcome::Denied),
        Some("expired_token") => Ok(PollOutcome::Expired),
        Some(other) => Err(AccountError::Other(format!(
            "github device login error: {other}"
        ))),
        None if status.is_success() => Ok(PollOutcome::Pending),
        None => Err(AccountError::Other(format!(
            "github device login request failed: {status}"
        ))),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CopilotToken {
    pub token: Secret,
    pub expires_at: u64,
    pub api_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenEndpoints {
    api: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct TokenResponse {
    token: Option<String>,
    expires_at: Option<u64>,
    endpoints: Option<TokenEndpoints>,
}

pub(crate) async fn renew_copilot_token(
    endpoints: &CopilotEndpoints,
    http: &reqwest::Client,
    github_token: &Secret,
) -> Result<CopilotToken, AccountError> {
    tracing::trace!(target: "gakode_accounts::copilot", token = ?github_token, "renewing copilot token");
    let url = format!("{}/copilot_internal/v2/token", endpoints.token_base);
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let mut req = http
            .get(&url)
            .header("authorization", format!("token {}", github_token.expose()))
            .header("accept", "application/json");
        for (k, v) in ide_headers() {
            req = req.header(k, v);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body: TokenResponse = resp.json().await.unwrap_or_default();
        if let (Some(token), Some(expires_at)) = (body.token, body.expires_at) {
            return Ok(CopilotToken {
                token: Secret::new(token),
                expires_at,
                api_url: body.endpoints.and_then(|e| e.api),
            });
        }
        let retryable = matches!(status.as_u16(), 500 | 502 | 503 | 504);
        if retryable && attempt < TOKEN_RENEW_MAX_ATTEMPTS {
            tokio::time::sleep(TOKEN_RENEW_RETRY_DELAY).await;
            continue;
        }
        // Any other failure (401/403 included: a revoked GitHub token looks
        // exactly like this) means the login no longer works; the caller
        // needs to run `gakode login copilot` again, never a stale token.
        return Err(AccountError::CopilotRenewalFailed {
            status: Some(status.as_u16()),
        });
    }
}

/// A model from Copilot's `/models` catalog: the wire API it speaks (IF-04:
/// Messages, then Responses, then Chat) and any context/output limits the
/// catalog itself reports (the "provider's list" fallback between
/// `config.json` and gakode's own defaults).
#[derive(Debug, Clone)]
pub struct CopilotModelEntry {
    pub wire_api: Option<WireApi>,
    pub context_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<ModelEntryRaw>,
}

#[derive(Debug, Deserialize)]
struct ModelEntryRaw {
    id: String,
    #[serde(default)]
    supported_endpoints: Vec<String>,
    #[serde(default)]
    capabilities: Option<ModelCapabilitiesRaw>,
}

#[derive(Debug, Deserialize)]
struct ModelCapabilitiesRaw {
    #[serde(default)]
    limits: Option<ModelLimitsRaw>,
}

#[derive(Debug, Deserialize)]
struct ModelLimitsRaw {
    #[serde(default)]
    max_context_window_tokens: Option<u32>,
    #[serde(default)]
    max_output_tokens: Option<u32>,
}

fn wire_api_from_endpoints(endpoints: &[String]) -> Option<WireApi> {
    if endpoints.iter().any(|e| e == "/v1/messages") {
        Some(WireApi::Messages)
    } else if endpoints.iter().any(|e| e == "/responses") {
        Some(WireApi::Responses)
    } else if endpoints.iter().any(|e| e == "/chat/completions") {
        Some(WireApi::Chat)
    } else {
        None
    }
}

pub(crate) async fn fetch_models(
    api_url: &str,
    api_key: &Secret,
    http: &reqwest::Client,
) -> Result<Vec<(String, CopilotModelEntry)>, AccountError> {
    let mut req = http
        .get(format!("{api_url}/models"))
        .header("authorization", format!("Bearer {}", api_key.expose()))
        .header("content-type", "application/json");
    for (k, v) in ide_headers() {
        req = req.header(k, v);
    }
    let resp = req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(AccountError::Other(format!(
            "copilot /models failed: {status}"
        )));
    }
    let body: ModelsResponse = resp.json().await?;
    Ok(body
        .data
        .into_iter()
        .map(|m| {
            let limits = m.capabilities.and_then(|c| c.limits);
            let entry = CopilotModelEntry {
                wire_api: wire_api_from_endpoints(&m.supported_endpoints),
                context_tokens: limits.as_ref().and_then(|l| l.max_context_window_tokens),
                max_output_tokens: limits.as_ref().and_then(|l| l.max_output_tokens),
            };
            (m.id, entry)
        })
        .collect())
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Renew ahead of the server-reported expiry so a request never races a
/// token that is about to lapse.
const TOKEN_RENEW_MARGIN_S: u64 = 60;

struct SessionState {
    github_token: Secret,
    access_token: Option<Secret>,
    expires_at: u64,
    api_url: Option<String>,
}

/// Caches a short-lived Copilot token derived from a long-lived GitHub
/// token, renewing it shortly before expiry and on demand after a 401 via
/// [`CopilotSession::invalidate`]. Standalone from [`crate::Accounts`] so it
/// can be driven directly, with injectable [`CopilotEndpoints`], in tests.
pub struct CopilotSession {
    endpoints: CopilotEndpoints,
    http: reqwest::Client,
    state: tokio::sync::Mutex<SessionState>,
}

impl CopilotSession {
    pub fn new(endpoints: CopilotEndpoints, github_token: Secret) -> Self {
        Self {
            endpoints,
            http: http_client().expect("static http client configuration is valid"),
            state: tokio::sync::Mutex::new(SessionState {
                github_token,
                access_token: None,
                expires_at: 0,
                api_url: None,
            }),
        }
    }

    /// Replaces the long-lived GitHub token (after a fresh login) and drops
    /// any cached short-lived token so the next call renews.
    pub fn set_github_token(&self, token: Secret) {
        if let Ok(mut state) = self.state.try_lock() {
            state.github_token = token;
            state.access_token = None;
            state.expires_at = 0;
        }
    }

    /// A valid `(bearer token, api base url)` pair, renewing first if the
    /// cached token is missing, invalidated, or close to expiry.
    pub async fn access_token(&self) -> Result<(Secret, String), AccountError> {
        let mut state = self.state.lock().await;
        let fresh = match &state.access_token {
            Some(_) => state.expires_at > now_unix() + TOKEN_RENEW_MARGIN_S,
            None => false,
        };
        if !fresh {
            let renewed =
                renew_copilot_token(&self.endpoints, &self.http, &state.github_token).await?;
            state.access_token = Some(renewed.token);
            state.expires_at = renewed.expires_at;
            if renewed.api_url.is_some() {
                state.api_url = renewed.api_url;
            }
        }
        let token = state
            .access_token
            .clone()
            .expect("access_token set by the renewal above");
        let api_url = state
            .api_url
            .clone()
            .unwrap_or_else(|| "https://api.githubcopilot.com".to_string());
        Ok((token, api_url))
    }

    /// Forces the next [`CopilotSession::access_token`] call to renew
    /// (IF-03: `RequestAuth::invalidate` is called once after a 401, then
    /// one retry).
    pub async fn invalidate(&self) {
        let mut state = self.state.lock().await;
        state.access_token = None;
        state.expires_at = 0;
    }

    /// The account's Copilot model catalog (IF-04).
    pub async fn models(&self) -> Result<Vec<(String, CopilotModelEntry)>, AccountError> {
        let (token, api_url) = self.access_token().await?;
        fetch_models(&api_url, &token, &self.http).await
    }
}

/// Starts GitHub's device flow, shows the code once through `show`, then
/// polls until the user confirms, denies, the code expires, or `cancel`
/// fires. On success the long-lived GitHub token is written to
/// `credentials.json`; the short-lived Copilot token stays in memory only.
pub async fn login_copilot(
    paths: &Paths,
    show: impl Fn(&DeviceCode) + Send + Sync,
    cancel: CancellationToken,
) -> Result<(), AccountError> {
    login_copilot_with_endpoints(paths, CopilotEndpoints::default(), show, cancel).await
}

/// Same as [`login_copilot`], with injectable endpoints for tests.
pub async fn login_copilot_with_endpoints(
    paths: &Paths,
    endpoints: CopilotEndpoints,
    show: impl Fn(&DeviceCode) + Send + Sync,
    cancel: CancellationToken,
) -> Result<(), AccountError> {
    let http = http_client()?;
    let device = start_device_flow(&endpoints, &http).await?;
    show(&DeviceCode {
        user_code: device.user_code.clone(),
        verification_uri: device.verification_uri.clone(),
        expires_in_s: device.expires_in_s,
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(device.expires_in_s.max(1));
    let mut interval = Duration::from_secs(device.interval_s.max(1));
    let mut attempts = 0u32;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline || attempts >= DEVICE_POLL_MAX_ATTEMPTS {
            return Err(AccountError::Expired);
        }
        // Never sleep past expires_in: a poll interval longer than the
        // remaining time must still end the flow right at the deadline,
        // not after one more full interval.
        let wait = interval.min(deadline - now);
        tokio::select! {
            _ = cancel.cancelled() => return Err(AccountError::Cancelled),
            _ = tokio::time::sleep(wait) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(AccountError::Expired);
        }
        attempts += 1;
        match poll_access_token(&endpoints, &http, &device.device_code).await? {
            PollOutcome::Pending => continue,
            PollOutcome::SlowDown => {
                interval += Duration::from_secs(5);
                continue;
            }
            PollOutcome::Denied => return Err(AccountError::Denied),
            PollOutcome::Expired => return Err(AccountError::Expired),
            PollOutcome::Success(access_token) => {
                renew_copilot_token(&endpoints, &http, &access_token).await?;
                tracing::trace!(target: "gakode_accounts::copilot", token = ?access_token, "device login succeeded");
                crate::store::update(paths, |creds| creds.set_github_token(&access_token)).await?;
                return Ok(());
            }
        }
    }
}
