use gakode_core::{Paths, Secret};

use crate::error::AccountError;

const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Verifies `key` with one request against `base_url`, then stores it under
/// `provider` in `credentials.json` (IF-04: "login_key checks the key with
/// one request before storing it").
pub async fn login_key(
    paths: &Paths,
    provider: &str,
    base_url: &str,
    key: Secret,
) -> Result<(), AccountError> {
    check_key(base_url, &key).await?;
    crate::store::update(paths, |creds| creds.set_api_key(provider, &key)).await
}

async fn check_key(base_url: &str, key: &Secret) -> Result<(), AccountError> {
    // Never follow a redirect: `base_url` is the one place the caller (or a
    // provider config) controls the host this key is sent to, and a 3xx
    // response must not be able to exfiltrate it to a different host.
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let resp = http
        .get(format!("{base_url}/v1/models"))
        .header("x-api-key", key.expose())
        .header("anthropic-version", ANTHROPIC_VERSION)
        .send()
        .await?;
    let status = resp.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(AccountError::InvalidKey(format!("{base_url} ({status})")))
    }
}
