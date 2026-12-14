//! Real SIGINT in a disposable desktop process. The normal GPUI exit path
//! must exclude input for the entire time the router holds its reply.
use super::*;
use gpui::AppContext;
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    process::Command,
    time::Instant,
};

const TEST: &str = "startup_tests::ctrl_c::interrupt_during_desktop_chat";

#[test]
fn interrupt_during_desktop_chat() {
    if let Ok(port) = std::env::var("FIXTURE_PORT") {
        return router(port.parse().unwrap());
    }
    if let Ok(mode) = std::env::var("FIXTURE_EXIT") {
        return desktop(&mode);
    }

    // Isolate signal registration, process exit, cache, config and credentials.
    for (mode, expected) in [("interrupt", 130), ("quit-first", 0)] {
        let root = TempDir::new().unwrap();
        let file = |name| root.path().join(name);
        let binary = file("lemond");
        fs::write(
            &binary,
            "#!/bin/sh\nexport FIXTURE_PORT=$3\nexec \"$FIXTURE_EXE\" --exact \"$FIXTURE_TEST\"\n",
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let exe = std::env::current_exe().unwrap();
        let result = Command::new(&exe)
            .args(["--exact", TEST, "--nocapture"])
            .env_clear()
            .env("HOME", root.path())
            .env("FIXTURE_EXIT", mode)
            .env("FIXTURE_EXE", &exe)
            .env("FIXTURE_TEST", TEST)
            .env("UFORGE_LEMOND_PATH", binary)
            .current_dir(root.path())
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(expected),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        if mode == "interrupt" {
            assert!(file("queued").exists());
            assert!(
                !file("accepted").exists(),
                "accepted a turn during shutdown"
            );
        }
        assert!(file("app-quit").exists(), "{mode}: bypassed GPUI quit");
        assert!(file("exited").exists(), "{mode}: router did not finish");
    }
}

fn desktop(mode: &str) {
    let mut cx = TestAppContext::build(gpui::TestDispatcher::new(0), None);
    cx.update(UiTheme::init);
    let timeline = StartupTimeline::new(StartupScenario::Configured);
    let config = load_test_config(&std::env::current_dir().unwrap(), true, &timeline);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let prepared = prepare_app(&config, &timeline).unwrap();
    let view = cx.new(|cx| {
        AppView::new_profiled(
            prepared.snapshot,
            prepared.graph,
            prepared.schema_manager,
            config.data.import_file.clone(),
            config.data.schema_dir.clone(),
            config,
            runtime.clone(),
            timeline.clone(),
            None,
            cx,
        )
    });
    cx.run_until_parked();
    assert!(timeline.contains(StartupMilestone::StartupReady));
    cx.update(|app| {
        app.on_app_quit(|_| {
            fs::write("app-quit", "").unwrap();
            async {}
        })
        .detach();
    });

    if mode == "interrupt" {
        let panel = view.read_with(&cx, |view, _| view.chat_panel.clone());
        // The helper drives the ordinary input field and do_send. Complete a
        // direct turn so the second submission cannot be rejected as busy.
        // Evict the active registration. The turn is now asynchronous even
        // before dispatch. Join the actual producer on its first notification
        // before GPUI polls its observer on the deterministic dispatcher.
        fs::write("evicted", "").unwrap();
        let (done, completed) = std::sync::mpsc::channel();
        let observer = view.update(&mut cx, |_, cx| {
            cx.observe(&panel, move |_, panel, cx| {
                if let Some(run) = panel.read(cx).test_completion() {
                    runtime.block_on(async {
                        tokio::time::timeout(Duration::from_secs(5), run)
                            .await
                            .unwrap()
                            .unwrap();
                    });
                    done.send(()).unwrap();
                }
            })
        });
        panel.update(&mut cx, |panel, cx| panel.queue_startup_turn(cx));
        cx.run_until_parked();
        completed.try_recv().expect("managed turn did not complete");
        drop(observer);
        assert!(Path::new("pulled").exists());
        assert!(Path::new("sent").exists());
        assert!(!panel.read_with(&cx, |panel, _| panel.has_active_run()));

        let (submit, input) = tokio::sync::oneshot::channel();
        cx.spawn(move |mut cx| async move {
            input.await.unwrap();
            panel.update(&mut cx, |panel, cx| {
                panel.queue_startup_turn(cx);
                fs::write("accepted", "").unwrap();
            });
        })
        .detach();
        cx.run_until_parked();
        thread::spawn(move || {
            wait_for("requested");
            submit.send(()).unwrap();
            fs::write("queued", "").unwrap();
        });
    }
    assert!(
        Command::new("kill")
            .args(["-INT", &std::process::id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    if mode == "quit-first" {
        // Normal quit wins the foreground before the signal can be delivered.
        cx.quit();
        cx.run_until_parked();
        return;
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        cx.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
    panic!("SIGINT did not exit the desktop");
}

fn wait_for(marker: &str) {
    let start = Instant::now();
    while !Path::new(marker).exists() {
        assert!(start.elapsed() < Duration::from_secs(3), "missing {marker}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn router(port: u16) {
    const MODEL: &str = "Gemma-4-E4B-it-GGUF";
    let with_chat = std::env::var("FIXTURE_EXIT").unwrap() == "interrupt";
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let mut loaded = None;
    for stream in listener.incoming() {
        let mut socket = BufReader::new(stream.unwrap());
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(socket.read_line(&mut headers).unwrap(), 0);
        }
        let length = headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find_map(|(key, value)| key.eq_ignore_ascii_case("content-length").then_some(value))
            .map_or(0, |value| value.trim().parse().unwrap());
        let mut body = vec![0; length];
        socket.read_exact(&mut body).unwrap();
        let mut fields = headers.split_whitespace();
        let method = fields.next().unwrap();
        let path = fields.next().unwrap();
        let shutdown = path == "/internal/shutdown";
        if shutdown {
            assert_eq!(method, "POST");
            fs::write("requested", "").unwrap();
            if with_chat {
                wait_for("queued");
                // Allow a still-running foreground to dispatch the input.
                thread::sleep(Duration::from_millis(150));
            }
        }
        let chat = path == "/v1/chat/completions";
        let body = if chat {
            assert_eq!(method, "POST");
            assert!(Path::new("pulled").exists());
            fs::File::create_new("sent").unwrap();
            let chunk = |content: &str, finish: Option<&str>| {
                serde_json::json!({
                    "id": "chatcmpl-before", "object": "chat.completion.chunk", "model": MODEL,
                    "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": finish}]
                })
            };
            format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                chunk("ready", None),
                chunk("", Some("stop"))
            )
        } else if path == "/v1/health"
            && let Some(row) = &loaded
        {
            serde_json::json!({"status":"ok", "all_models_loaded":[row]}).to_string()
        } else if with_chat && path == "/v1/load" {
            assert_eq!(method, "POST");
            let mut options: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(options["model_name"].take(), MODEL);
            loaded = Some(serde_json::json!({
                "model_name": MODEL, "recipe": "llamacpp", "type": "llm",
                "checkpoint": MODEL, "device": "cpu", "recipe_options": options
            }));
            serde_json::json!({
                "status": "success", "model_name": MODEL, "recipe": "llamacpp", "checkpoint": MODEL
            })
            .to_string()
        } else if with_chat && let Some(name) = path.strip_prefix("/v1/models/") {
            assert_eq!(name.strip_prefix("user.").unwrap_or(name), MODEL);
            model(MODEL, "llamacpp", &["chat"], MODEL).to_string()
        } else if with_chat && path.starts_with("/v1/models") {
            // Ordinary direct chat, without Rig tool calling.
            let mut row = model(MODEL, "llamacpp", &["chat"], MODEL);
            row["downloaded"] = (!Path::new("evicted").exists()).into();
            serde_json::json!({"data": [row]}).to_string()
        } else if with_chat && path == "/v1/pull" {
            let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
            if request["model_name"] == MODEL {
                fs::remove_file("evicted").unwrap();
                fs::File::create_new("pulled").unwrap();
                "event: complete\ndata: {}\n\n".into()
            } else {
                "event: error\ndata: {}\n\n".into()
            }
        } else {
            response_body(with_chat, method, path)
        };
        let content_type = if chat || path == "/v1/pull" {
            "text/event-stream"
        } else {
            "application/json"
        };
        write!(
            socket.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ).unwrap();
        if shutdown {
            drop(socket);
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            fs::write("exited", "").unwrap();
            return;
        }
    }
}
