use std::io::Write;

use gakode_contracts::ClientRequest;
use gakode_core::{Paths, Secret};
use tokio_util::sync::CancellationToken;

use crate::LoginProvider;
use crate::attach::connect;

pub async fn run(provider: LoginProvider) -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    paths.ensure()?;
    match provider {
        LoginProvider::Copilot => {
            gakode_accounts::login_copilot(
                &paths,
                |code| {
                    println!(
                        "Open {} and enter code {}",
                        code.verification_uri, code.user_code
                    );
                },
                CancellationToken::new(),
            )
            .await?;
            println!("github-copilot: logged in");
        }
        LoginProvider::Anthropic => {
            let key = prompt_secret("Anthropic API key: ")?;
            gakode_accounts::login_key(
                &paths,
                "anthropic",
                "https://api.anthropic.com",
                Secret::new(key),
            )
            .await?;
            println!("anthropic: logged in");
        }
        LoginProvider::Claude => {
            let status = gakode_claude::login("claude").await?;
            if !status.success() {
                anyhow::bail!("claude auth login exited with {status}");
            }
        }
    }
    notify_running_daemon(&paths).await;
    Ok(())
}

async fn notify_running_daemon(paths: &Paths) {
    if let Ok(client) = connect(paths).await {
        let _ = client.request(ClientRequest::Reload).await;
    }
}

fn prompt_secret(prompt: &str) -> anyhow::Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}
