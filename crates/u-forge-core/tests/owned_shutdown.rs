//! Exercise public launch and shutdown offline, including in `make test-ci`.
#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    process::Command,
    time::Duration,
};
use u_forge_core::lemonade::EmbeddedLemonade;

#[test]
fn owned_shutdown() {
    // Run the owner with an isolated environment, even in the live suite.
    // Its disposable router is this same test executable in a separate group.
    match std::env::var("FIXTURE_ROLE").as_deref() {
        Ok("router") => return router(),
        Ok("owner") => return owner(),
        _ => {}
    }
    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("lemond");
    fs::write(
        &binary,
        "#!/bin/sh\nexport FIXTURE_ROLE=router FIXTURE_PORT=$3\nexec \"$FIXTURE_EXE\" --exact owned_shutdown\n",
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let exe = std::env::current_exe().unwrap();
    let status = Command::new(&exe)
        .args(["--exact", "owned_shutdown", "--nocapture"])
        .env_clear()
        .env("FIXTURE_EXE", &exe)
        .env("FIXTURE_ROLE", "owner")
        .env("HOME", root.path())
        .env("UFORGE_LEMOND_PATH", &binary)
        .current_dir(root.path())
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::main(flavor = "current_thread")]
async fn owner() {
    let launch = EmbeddedLemonade::launch().await.unwrap();
    tokio::join!(launch.shutdown(), launch.shutdown());
    launch.shutdown().await;
    assert_eq!(
        fs::read_to_string("events").unwrap(),
        "GET /live\nPOST /internal/shutdown\nexiting\n"
    );
}

fn router() {
    let port: u16 = std::env::var("FIXTURE_PORT").unwrap().parse().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let mut events = fs::File::create("events").unwrap();
    let key = std::env::var("LEMONADE_ADMIN_API_KEY").unwrap();
    for socket in listener.incoming() {
        let mut socket = BufReader::new(socket.unwrap());
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(socket.read_line(&mut headers).unwrap(), 0);
        }
        let line = headers
            .lines()
            .next()
            .unwrap()
            .strip_suffix(" HTTP/1.1")
            .unwrap();
        writeln!(events, "{line}").unwrap();
        let shutdown = line == "POST /internal/shutdown";
        for (name, value) in headers.lines().filter_map(|h| h.split_once(':')) {
            if name.eq_ignore_ascii_case("content-length") {
                let mut body = vec![0; value.trim().parse().unwrap()];
                socket.read_exact(&mut body).unwrap();
            }
        }
        if shutdown {
            assert!(
                headers
                    .lines()
                    .filter_map(|h| h.split_once(':'))
                    .any(|(name, value)| {
                        name.eq_ignore_ascii_case("authorization")
                            && value.trim() == format!("Bearer {key}")
                    })
            );
        }
        socket
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .unwrap();
        if shutdown {
            drop(socket);
            std::thread::sleep(Duration::from_millis(150));
            writeln!(events, "exiting").unwrap();
            return;
        }
    }
}
