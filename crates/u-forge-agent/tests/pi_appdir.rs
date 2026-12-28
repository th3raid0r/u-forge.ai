#![cfg(target_os = "linux")]

use std::sync::Arc;

use rpi_extensions::{NullDiagnostics, load_session_mixed};

#[path = "../src/pi/asset.rs"]
mod asset;

#[test]
#[ignore = "make test-appdir runs this binary as the relocated desktop"]
fn installed_code_mode_registers() -> anyhow::Result<()> {
    let plugin = asset::path()?;
    let session = load_session_mixed(
        &[],
        std::slice::from_ref(&plugin),
        Arc::new(NullDiagnostics),
        None,
    );
    assert!(
        session.tools().iter().any(|t| t.tool.name == "codemode"),
        "no Code Mode tool registered from {}",
        plugin.display()
    );
    Ok(())
}
