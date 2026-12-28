#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command, time::Duration};

use futures_lite::future::block_on;
use serde_json::{Value, json};
use u_forge_js_worker::Worker;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn appdir_requires_and_runs_the_sibling_worker() {
    let tmp = Command::new("mktemp").arg("-d").output().unwrap();
    assert!(tmp.status.success());
    let root = Scratch(
        PathBuf::from(String::from_utf8(tmp.stdout).unwrap().trim_end())
            .canonicalize()
            .unwrap(),
    );
    let profile = root.0.join("Cargo profile");
    let appdir = root.0.join("u-forge.AppDir");
    // Only the helper is under test. Never launch the desktop or Lemonade.
    fs::create_dir_all(profile.join("lemonade")).unwrap();
    fs::create_dir_all(profile.join("defaults/config")).unwrap();
    fs::write(profile.join("defaults/config/u-forge.toml"), "").unwrap();
    fs::write(profile.join("librpi_codemode.so"), "").unwrap();
    for program in ["u-forge", "lemonade/lemond"] {
        fs::copy("/bin/true", profile.join(program)).unwrap();
    }
    let stage = || {
        Command::new("bash")
            .arg("../../scripts/stage-appdir.sh")
            .arg(&profile)
            .arg(&appdir)
            .output()
            .unwrap()
    };
    let missing = stage();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("u-forge-js-worker"));
    assert!(!appdir.exists());

    let helper = "u-forge-js-worker";
    fs::copy(
        env!("CARGO_BIN_EXE_u-forge-js-worker"),
        profile.join(helper),
    )
    .unwrap();
    let staged = stage();
    assert!(
        staged.status.success(),
        "{}",
        String::from_utf8_lossy(&staged.stderr)
    );
    let desktop = appdir.join("usr/bin/u-forge");
    assert!(desktop.is_file());
    let installed = desktop.with_file_name(helper);
    assert_eq!(
        fs::symlink_metadata(&installed)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    fs::remove_dir_all(profile).unwrap();
    let mut worker = Worker::spawn(&installed, Duration::from_secs(4)).unwrap();
    let next = |worker: &mut Worker| {
        serde_json::from_str::<Value>(&block_on(worker.next()).unwrap()).unwrap()
    };
    assert_eq!(next(&mut worker), json!({"type":"ready"}));
    worker
        .post(json!({"type":"exec","code":"return 6 * 7;","tools":[]}).to_string())
        .unwrap();
    assert_eq!(
        next(&mut worker),
        json!({"type":"done","ok":true,"value":"42","error":null})
    );
}
