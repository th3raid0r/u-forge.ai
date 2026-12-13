//! Opt-in pin review, never called from discovery or application startup.

use std::{fs, net::TcpListener, path::PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};

use super::LemonadeManagement;
use crate::{
    lemonade::{
        EmbeddedLemonade,
        process_artifact::{LEMOND_2026_50_10_SHA256, digest_file},
    },
    queue::CancellationToken,
};

// Candidate pins are independent of application trust and packaging. Change
// these only after checking the upstream archive, before advancing the app.
const INPUTS: [(&str, &str); 3] = [
    ("lemond", LEMOND_2026_50_10_SHA256),
    (
        "resources/defaults.json",
        "1236054202becfe5df61c7b6675a4e7138943a72c6370a20b1a50538a659b69a",
    ),
    (
        "resources/backend_versions.json",
        "c334ff5fe959f0715c3ac81ebb8b76400ab43152b6afea29e98274549c17dcf0",
    ),
];

async fn read_routes() -> Result<Vec<Value>> {
    let inputs = PathBuf::from(std::env::var_os("UFORGE_ROUTE_RUNTIME").context("missing inputs")?);
    let root = tempfile::tempdir()?;
    let data = root.path().canonicalize()?;
    fs::create_dir(data.join("resources"))?;
    fs::create_dir(data.join("models"))?;
    for (name, hash) in INPUTS {
        let copy = data.join(name);
        fs::copy(inputs.join(name), &copy)?;
        ensure!(digest_file(&copy)? == hash, "unexpected pin for {name}");
    }
    fs::write(data.join("resources/server_models.json"), "{}")?;
    let http = TcpListener::bind("127.0.0.1:0")?;
    let ws = TcpListener::bind("127.0.0.1:0")?;
    let port = http.local_addr()?.port();
    fs::write(
        data.join("config.json"),
        json!({
            "host": "127.0.0.1", "broadcast": false, "offline": true,
            "no_fetch_executables": true, "websocket_port": ws.local_addr()?.port(),
            "models_dir": data.join("models"), "telemetry": {"enabled": false},
        })
        .to_string(),
    )?;
    drop((http, ws));
    let runtime = EmbeddedLemonade::launch_isolated(
        data.join("lemond"),
        data,
        port,
        root,
        &CancellationToken::new(),
    )
    .await
    .map_err(|_| anyhow!("owned router launch failed"))?;
    let management = LemonadeManagement::new(runtime.connection());
    let routes = management.client.get_admin_json("/routes").await;
    runtime
        .retire_isolated()
        .await
        .map_err(|_| anyhow!("could not confirm owned router retirement"))?;
    // HTTP errors can include response bodies. Never report one here.
    routes.map_err(|_| anyhow!("GET /internal/routes failed"))
}

#[tokio::test]
#[ignore = "make check-lemonade-routes with verified cached inputs"]
async fn owned_pin() -> Result<()> {
    let routes = read_routes().await?;
    ensure!(
        routes.iter().any(|r| r["paths"]
            .as_array()
            .is_some_and(|p| p.contains(&json!("models")))),
        "missing models route"
    );
    Ok(())
}
