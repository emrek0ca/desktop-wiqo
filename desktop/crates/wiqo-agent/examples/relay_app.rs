//! For the end-to-end check (rova-backend `npm run e2e:desktop`): the desktop as the app runs it — signed in, on the relay, serving phones — without
//! the window. Needs a data folder of its own, so it never touches this computer's real Wiqo.

use anyhow::{bail, Result};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    if std::env::var_os("WIQO_DATA_DIR").is_none() {
        bail!("set WIQO_DATA_DIR to a scratch folder");
    }
    let desktop = wiqo_agent::Desktop::open(std::env::var("WIQO_SERVER").ok())?;
    desktop.adopt_session(&std::env::var("WIQO_SESSION")?).await?;
    desktop.connect();
    let phones = desktop.clone();
    tokio::spawn(async move { phones.serve_relay().await });
    tokio::signal::ctrl_c().await?;
    Ok(())
}
