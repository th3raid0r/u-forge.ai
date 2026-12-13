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
use tokio::time::{sleep, timeout};
use u_forge_core::lemonade::{EmbeddedLemonade, LemonadeHttpClient, resolve_runtime_connection};

#[test]
fn owned_shutdown() {
    run("accepted");
}

#[test]
fn crashed_router_does_not_authorize_a_replacement_listener() {
    run("crash");
}

#[test]
fn lost_shutdown_reply_still_waits_for_exit() {
    run("lost");
}

#[test]
fn stalled_shutdown_is_bounded_and_escalates() {
    run("stall");
}

#[test]
fn external_selection_sends_no_lifecycle_requests() {
    run("external");
}

fn run(scenario: &str) {
    // Run the owner with an isolated environment, even in the live suite.
    // Its disposable router is this same test executable in a separate group.
    match std::env::var("FIXTURE_ROLE").as_deref() {
        Ok("router") => return router(),
        Ok("owner") => return owner(),
        _ => {}
    }
    // The public launcher uses a fixed port range, including when cargo
    // runs these tests in parallel outside the serial Make targets.
    static LAUNCH: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _launch = LAUNCH.lock().unwrap_or_else(|error| error.into_inner());
    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("lemond");
    fs::write(
        &binary,
        r#"#!/bin/sh
export FIXTURE_ROLE=router FIXTURE_PORT=$3
if [ "$FIXTURE_SCENARIO" = crash ]; then
    (trap '' TERM; exec /bin/sleep 15) &
    echo $! > backend.pid
fi
exec "$FIXTURE_EXE" --exact owned_shutdown
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut command = Command::new(&exe);
    command
        .args(["--exact", "owned_shutdown", "--nocapture"])
        .env_clear()
        .env("FIXTURE_EXE", &exe)
        .env("FIXTURE_ROLE", "owner")
        .env("FIXTURE_SCENARIO", scenario)
        .env("HOME", root.path())
        .env("UFORGE_LEMOND_PATH", &binary)
        .current_dir(root.path());
    let operator = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    if scenario == "external" {
        command.env(
            "LEMONADE_URL",
            format!("http://{}/v1", operator.local_addr().unwrap()),
        );
    }
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{scenario}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_no_connection(&operator);
}

#[tokio::main(flavor = "current_thread")]
async fn owner() {
    let scenario = std::env::var("FIXTURE_SCENARIO").unwrap();
    if scenario == "external" {
        let (_, launch) = resolve_runtime_connection().await.unwrap();
        assert!(launch.is_none());
        return;
    }
    let launch = timeout(Duration::from_secs(10), EmbeddedLemonade::launch())
        .await
        .unwrap()
        .unwrap();
    if scenario == "crash" {
        return check_crash(&launch).await;
    }
    check_shutdown(&launch, &scenario).await;
}

async fn check_crash(launch: &EmbeddedLemonade) {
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
    let backend = fs::read_to_string("backend.pid").unwrap();
    let running = || {
        fs::read_to_string(format!("/proc/{}/stat", backend.trim()))
            .is_ok_and(|stat| !stat.contains(") Z "))
    };
    assert!(running(), "backend should outlive the router");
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
    timeout(Duration::from_secs(2), async {
        while running() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("TERM-resistant descendant survived group cleanup");
    assert_eq!(
        fs::read_to_string("events").unwrap(),
        "GET /live\nGET /v1/health\n"
    );
}

async fn check_shutdown(launch: &EmbeddedLemonade, scenario: &str) {
    // Quit can abort the Ctrl-C waiter while the admin request is in flight.
    tokio::select! {
        _ = launch.shutdown() => panic!("shutdown did not wait for the router"),
        _ = wait_for_marker("requested") => {}
    }
    fs::write("reply", "").unwrap();
    if scenario == "stall" {
        // Advance the real owner's admin and exit deadlines separately.
        // Keep the external fixture and reaping checks on wall time.
        advance_clock(6).await;
        wait_for_marker("disconnected").await;
        advance_clock(11).await;
    }
    timeout(Duration::from_secs(3), async {
        tokio::join!(launch.shutdown(), launch.shutdown());
        launch.shutdown().await;
    })
    .await
    .expect("shutdown did not finish");
    let last = if scenario == "stall" {
        "disconnected"
    } else {
        "exiting"
    };
    assert_eq!(
        fs::read_to_string("events").unwrap(),
        format!("GET /live\nPOST /internal/shutdown\n{last}\n")
    );
    assert!(
        !std::path::Path::new(&format!("/proc/{}", launch.owned_router_pid().unwrap())).exists()
    );
}

async fn advance_clock(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

async fn wait_for_marker(marker: &str) {
    timeout(Duration::from_secs(3), async {
        while !std::path::Path::new(marker).exists() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing fixture event: {marker}"));
}

fn assert_no_connection(listener: &TcpListener) {
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn router() {
    let scenario = std::env::var("FIXTURE_SCENARIO").unwrap();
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
        if shutdown {
            let mut fields = headers.lines().filter_map(|h| h.split_once(':'));
            assert!(fields.any(|(name, value)| {
                name.eq_ignore_ascii_case("authorization")
                    && value.trim() == format!("Bearer {key}")
            }));
            fs::write("requested", "").unwrap();
            while !std::path::Path::new("reply").exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if shutdown && scenario == "stall" {
            // Never answer or exit voluntarily, even when the owner gives
            // up on HTTP. Record EOF before it escalates to group signals.
            let mut byte = [0];
            assert_eq!(socket.read(&mut byte).unwrap(), 0);
            writeln!(events, "disconnected").unwrap();
            fs::write("disconnected", "").unwrap();
            loop {
                std::thread::park();
            }
        }
        if !shutdown || scenario != "lost" {
            socket
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        }
        if line == "GET /v1/health" {
            return;
        }
        if shutdown {
            drop(socket);
            std::thread::sleep(Duration::from_millis(150));
            assert_no_connection(&listener);
            writeln!(events, "exiting").unwrap();
            return;
        }
    }
}
