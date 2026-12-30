use gakode_contracts::{ClientRequest, ClientResponse, ServiceError};
use gakode_core::Paths;
use gakode_tui::ClientError;

use crate::attach::connect;

pub async fn status() -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    match connect(&paths).await {
        Ok(client) => match client.request(ClientRequest::Status).await? {
            ClientResponse::Status {
                build,
                running_turns,
                terminals,
                clients,
            } => {
                println!(
                    "gakode {build} running: {running_turns} turns, {terminals} terminals, {clients} clients"
                );
            }
            other => anyhow::bail!("unexpected response to Status: {other:?}"),
        },
        Err(ClientError::NotRunning) => println!("gakode is not running"),
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

pub async fn stop(force: bool) -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    match connect(&paths).await {
        Ok(client) => match client.request(ClientRequest::Shutdown { force }).await {
            Ok(_) => println!("gakode stopped"),
            Err(ServiceError::Busy) => {
                anyhow::bail!("gakode is busy; retry with --force to stop anyway")
            }
            Err(err) => return Err(err.into()),
        },
        Err(ClientError::NotRunning) => println!("gakode is not running"),
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

pub async fn reload() -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    match connect(&paths).await {
        Ok(client) => {
            client.request(ClientRequest::Reload).await?;
            println!("gakode reloaded");
        }
        Err(ClientError::NotRunning) => println!("gakode is not running"),
        Err(err) => return Err(err.into()),
    }
    Ok(())
}
