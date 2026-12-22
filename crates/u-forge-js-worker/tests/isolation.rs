#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use futures_lite::future::{block_on, poll_once};
use serde_json::{Value, json};
use u_forge_js_worker::{Failure, Worker};

const HELPER: &str = env!("CARGO_BIN_EXE_u-forge-js-worker");
const MAX: Duration = Duration::from_secs(5);

fn recv(worker: &mut Worker) -> Result<Value, Failure> {
    block_on(worker.next()).map(|text| serde_json::from_str(&text).unwrap())
}

fn spawn(timeout: Duration) -> (Worker, String) {
    let mut worker = Worker::spawn(Path::new(HELPER), timeout).unwrap();
    assert_eq!(recv(&mut worker).unwrap(), json!({"type":"ready"}));
    // Only the child started by this test thread, even under parallel libtest.
    let children = fs::read_to_string("/proc/thread-self/children").unwrap();
    let pid: u32 = children.trim().parse().unwrap();
    (worker, format!("/proc/{pid}"))
}

fn exec(worker: &mut Worker, code: &str) {
    worker
        .post(json!({"type":"exec", "code":code, "tools":["lookup"]}).to_string())
        .unwrap();
}

fn clean_run() {
    let (mut worker, path) = spawn(MAX);
    exec(&mut worker, "return typeof globalThis.mark;");
    assert_eq!(recv(&mut worker).unwrap()["value"], "undefined");
    drop(worker);
    assert!(!Path::new(&path).exists());
}

#[test]
fn ready_means_kernel_limits_are_active() {
    let (mut worker, path) = spawn(MAX);
    let status = fs::read_to_string(format!("{path}/status")).unwrap();
    assert!(status.contains("NoNewPrivs:\t1"));
    assert!(status.contains("Seccomp:\t2"));
    let limits = fs::read_to_string(format!("{path}/limits")).unwrap();
    for (key, hard) in [
        ("Max cpu time", "2"),
        ("Max stack size", "2097152"),
        ("Max address space", "100663296"),
        ("Max core file size", "0"),
        ("Max open files", "2"),
    ] {
        let row = limits.lines().find_map(|s| s.strip_prefix(key)).unwrap();
        assert_eq!(row.split_whitespace().nth(1), Some(hard));
    }
    exec(
        &mut worker,
        r#"
        const globals = ["process","require","fetch","WebSocket","std","os","Deno","print","postMessage"];
        if (globals.some(key => key in globalThis)) return "ambient";
        try { await import("missing-module"); return "loaded"; } catch { return "isolated"; }
    "#,
    );
    assert_eq!(recv(&mut worker).unwrap()["value"], "isolated");
}

#[test]
fn deadline_kills_and_reaps_synchronous_js_without_polling() {
    let now = Instant::now();
    let (mut worker, path) = spawn(Duration::from_millis(500));
    exec(&mut worker, "console.log('entered'); for (;;) {}");
    assert_eq!(recv(&mut worker).unwrap()["text"], "entered");
    // No driver or receive future is alive to enforce this timeout.
    std::thread::sleep(Duration::from_millis(800));
    assert!(!Path::new(&path).exists());
    assert_eq!(recv(&mut worker), Err(Failure::Timeout));
    assert!(now.elapsed() < Duration::from_secs(2));
    clean_run();
}

#[test]
fn deadline_applies_while_host_is_busy() {
    let (mut worker, path) = spawn(Duration::from_millis(500));
    exec(&mut worker, "await tools.lookup({});");
    assert_eq!(recv(&mut worker).unwrap()["id"], 1);
    assert_eq!(recv(&mut worker), Err(Failure::Timeout));
    assert!(!Path::new(&path).exists());
}

#[test]
fn cancel_and_drop_each_reap_a_pending_call() {
    for terminate in [true, false] {
        let (mut worker, path) = spawn(MAX);
        exec(&mut worker, "globalThis.mark = 1; await tools.lookup({});");
        assert_eq!(recv(&mut worker).unwrap()["name"], "lookup");
        assert!(block_on(poll_once(worker.next())).is_none());
        if terminate {
            worker.terminate();
            worker.terminate();
            assert_eq!(recv(&mut worker), Err(Failure::Gone));
            assert!(!Path::new(&path).exists());
        }
        drop(worker);
        assert!(!Path::new(&path).exists());
        clean_run();
    }
}

#[test]
fn engine_failure_is_bounded_and_visible() {
    for code in [
        "return new ArrayBuffer(32 * 1024 * 1024);",
        "function recurse() { return recurse() + 1; } return recurse();",
        "throw new Error('private payload');",
        "return (",
        "return String.fromCharCode(1).repeat(1500000);",
    ] {
        let (mut worker, _) = spawn(MAX);
        exec(&mut worker, code);
        let done = recv(&mut worker).unwrap();
        assert_eq!(done["ok"], false);
        assert!(matches!(
            done["error"].as_str(),
            Some("JavaScript execution failed" | "output limit exceeded")
        ));
    }
    clean_run();
}

#[test]
fn transport_and_diagnostics_fail_closed() {
    assert!(matches!(
        Worker::spawn(Path::new("node"), MAX),
        Err(Failure::Unavailable)
    ));
    let (mut worker, _) = spawn(MAX);
    assert_eq!(
        worker.post("x".repeat(u_forge_js_worker::FRAME + 1)),
        Err(Failure::FrameLimit)
    );
    let (mut worker, _) = spawn(MAX);
    exec(&mut worker, &" ".repeat(65537));
    assert_eq!(recv(&mut worker), Err(Failure::Limit));
    let (mut worker, _) = spawn(MAX);
    exec(&mut worker, "console.log('x'.repeat(4097));");
    assert_eq!(recv(&mut worker), Err(Failure::ConsoleLimit));
    let (mut worker, _) = spawn(MAX);
    exec(&mut worker, "for(let i=0;i<17;i++) console.log('');");
    for _ in 0..16 {
        assert_eq!(recv(&mut worker).unwrap()["type"], "log");
    }
    assert_eq!(recv(&mut worker), Err(Failure::ConsoleLimit));
}

#[test]
fn serialize_fanout_and_bound_total_calls() {
    let (mut worker, _) = spawn(MAX);
    exec(
        &mut worker,
        "await Promise.all(Array.from({length:1001}, () => tools.lookup({})));",
    );
    for id in 1..=1000 {
        assert_eq!(recv(&mut worker).unwrap()["id"], id);
        assert!(block_on(poll_once(worker.next())).is_none());
        worker
            .post(
                json!({"type":"tool_reply","id":id,"result":{"status":"ok","text":"ok"}})
                    .to_string(),
            )
            .unwrap();
    }
    assert_eq!(recv(&mut worker), Err(Failure::CallLimit));
}

#[test]
fn oversized_reply_never_resumes_js() {
    let (mut worker, _) = spawn(MAX);
    exec(&mut worker, "return await tools.lookup({});");
    assert_eq!(recv(&mut worker).unwrap()["id"], 1);
    let reply = json!({"type":"tool_reply","id":1,"result":{"status":"ok","text":"x".repeat(u_forge_js_worker::FRAME)}});
    assert_eq!(worker.post(reply.to_string()), Err(Failure::FrameLimit));
    assert_eq!(recv(&mut worker), Err(Failure::FrameLimit));
}

#[test]
fn wrong_reply_never_resumes_js() {
    let (mut worker, _) = spawn(MAX);
    exec(&mut worker, "await tools.lookup({}); return 'unexpected';");
    assert_eq!(recv(&mut worker).unwrap()["id"], 1);
    worker
        .post(json!({"type":"tool_reply","id":2,"result":{"status":"ok","text":"ok"}}).to_string())
        .unwrap();
    assert_eq!(recv(&mut worker), Err(Failure::Protocol));
}
