use gakode_contracts::{CheckStatus, SettingsHandle};
use gakode_core::Paths;

pub async fn run(probe: bool) -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    paths.ensure()?;
    let config = paths.config_file.clone();
    let settings = SettingsHandle::new(Box::new(move || gakode_policy::load_settings(&config)))
        .map_err(anyhow::Error::msg)?;
    let accounts = gakode_accounts::Accounts::new(settings.clone(), &paths)?;

    let mut checks = accounts.check().await;
    let self_exe = std::env::current_exe()?;
    checks.extend(gakode_claude::check("claude", &paths, &self_exe, probe).await);
    checks.extend(gakode_projects::check(&settings.current(), None).await);

    let mut any_failed = false;
    for check in &checks {
        let marker = match check.status {
            CheckStatus::Ok => "ok",
            CheckStatus::Warn => "warn",
            CheckStatus::Fail => {
                any_failed = true;
                "fail"
            }
        };
        println!("[{marker}] {}: {}", check.name, check.detail);
    }
    if any_failed {
        anyhow::bail!("doctor found failing checks");
    }
    Ok(())
}
