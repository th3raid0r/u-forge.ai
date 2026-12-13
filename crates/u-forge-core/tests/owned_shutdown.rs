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
    run("accepted");
}

#[test]
fn crashed_router_does_not_authorize_a_replacement_listener() {
    run("crash");
}

fn run(scenario: &str) {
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
        .env("FIXTURE_SCENARIO", scenario)
        .env("HOME", root.path())
        .env("UFORGE_LEMOND_PATH", &binary)
        .current_dir(root.path())
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::main(flavor = "current_thread")]
async fn owner() {
    use tokio::time::{sleep, timeout};
    let launch = timeout(Duration::from_secs(10), EmbeddedLemonade::launch())
        .await
        .unwrap()
        .unwrap();
    if std::env::var("FIXTURE_SCENARIO").unwrap() == "crash" {
        use u_forge_core::lemonade::LemonadeHttpClient;
        let connection = launch.connection();
        LemonadeHttpClient::from_connection(connection.clone())
            .get_json::<serde_json::Value>("/health")
            .await
            .unwrap();
        timeout(Duration::from_secs(3), async {
            while !launch
                .diagnostics()
                .iter()
                .any(|line| line.contains("exited unexpectedly"))
            {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let replacement =
            tokio::net::TcpListener::bind(connection.origin().strip_prefix("http://").unwrap())
                .await
                .unwrap();
        tokio::select! {
            biased;
            _ = replacement.accept() => panic!("contacted a replacement listener"),
            _ = launch.shutdown() => {}
            _ = sleep(Duration::from_secs(3)) => panic!("cleanup of exited child hung"),
        }
        assert_eq!(
            fs::read_to_string("events").unwrap(),
            "GET /live\nGET /v1/health\n"
        );
        return;
    }
    // Quit can abort the Ctrl-C waiter while the admin request is in flight.
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            _ = launch.shutdown() => panic!("shutdown did not wait for the router"),
            _ = async {
                while !std::path::Path::new("requested").exists() {
                    sleep(Duration::from_millis(5)).await;
                }
            } => {}
        }
        fs::write("reply", "").unwrap();
        tokio::join!(launch.shutdown(), launch.shutdown());
        launch.shutdown().await;
    })
    .await
    .expect("shutdown did not finish");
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
            fs::write("requested", "").unwrap();
            while !std::path::Path::new("reply").exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        socket
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .unwrap();
        if line == "GET /v1/health" {
            return;
        }
        if shutdown {
            drop(socket);
            std::thread::sleep(Duration::from_millis(150));
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            writeln!(events, "exiting").unwrap();
            return;
        }
    }
}
