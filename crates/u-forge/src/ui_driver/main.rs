//! Development host only. Keep Kit's hidden Session API at this boundary.
mod smoke;
mod streaming;
mod universe;
mod viewpoint;

use std::{
    env,
    io::{self, BufRead, Write},
    process::Command,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use gpui::{
    AnyWindowHandle, AppContext, Bounds, HeadlessAppContext, WindowBounds, WindowOptions,
    driver::Session, px, size,
};
use serde_json::{Value, json};
use u_forge::{
    AppView, Assets, GraphOnlyDriver, UiTheme, action_key_bindings,
    startup::{StartupTimeline, packaged_defaults_dir, prepare_app},
};
use u_forge_core::AppConfig;

fn is_wayland(mode: &str) -> bool {
    matches!(
        mode,
        "--wayland"
            | "--wayland-universe"
            | "--wayland-graph"
            | "--wayland-anchors"
            | "--wayland-words"
            | "--wayland-labels"
            | "--wayland-likely"
    )
}

fn main() -> Result<()> {
    if env::args().nth(1).as_deref() == Some("--isolated") {
        ensure!(
            env::var_os("UFORGE_DRIVER_HOME").is_some()
                && env::var_os("HOME") == env::var_os("UFORGE_DRIVER_HOME"),
            "missing isolated driver home"
        );
        let scenario = env::args().nth(2);
        if scenario.as_deref().is_some_and(is_wayland) {
            return wayland(scenario);
        }
        return drive(scenario.as_deref());
    }

    // Re-exec before GPUI or Tokio starts threads. Don't mutate process-wide
    // environment. Pass only the settings needed by the selected scenario.
    let home = tempfile::Builder::new()
        .prefix("u-forge-profile-")
        .tempdir_in("/tmp")?;
    let artifacts = tempfile::Builder::new()
        .prefix("u-forge-frames-")
        .tempdir_in("/tmp")?
        .keep();
    eprintln!("UI driver artifacts: {}", artifacts.display());
    let mut child = Command::new(env::current_exe()?);
    child
        .arg("--isolated")
        .env_clear()
        .env("HOME", home.path())
        .env("UFORGE_DRIVER_HOME", home.path())
        .env("XDG_RUNTIME_DIR", home.path())
        .env("TMPDIR", home.path())
        .current_dir(&artifacts);
    match env::args().nth(1).as_deref() {
        Some("--avatar") => {
            child.arg("--avatar");
            smoke::avatar(child, &artifacts)?;
        }
        Some("--viewpoint") => {
            child.arg("--viewpoint");
            smoke::viewpoint(child, &artifacts)?;
        }
        Some("--smoke") => smoke::run(child, &artifacts)?,
        #[cfg(not(target_os = "linux"))]
        Some(mode) if is_wayland(mode) => {
            anyhow::bail!("Wayland capture requires Linux")
        }
        #[cfg(target_os = "linux")]
        Some(mode) if is_wayland(mode) => {
            use std::os::unix::fs::FileTypeExt;
            ensure!(
                cfg!(debug_assertions),
                "Wayland capture requires a debug build"
            );
            // Pass the socket by absolute path so the child can keep its private XDG runtime.
            let display =
                env::var_os("WAYLAND_DISPLAY").context("set WAYLAND_DISPLAY for native capture")?;
            let mut socket = std::path::PathBuf::from(display);
            if !socket.is_absolute() {
                let runtime = env::var_os("XDG_RUNTIME_DIR").context("missing XDG_RUNTIME_DIR")?;
                socket = std::path::Path::new(&runtime).join(socket);
            }
            ensure!(
                socket.is_absolute() && socket.metadata()?.file_type().is_socket(),
                "invalid Wayland socket: {}",
                socket.display()
            );
            child
                .arg(mode)
                .env("WAYLAND_DISPLAY", socket)
                .env("GPUI_KIT_DRIVER", "stdin");
            if mode != "--wayland" {
                ensure!(child.status()?.success(), "native graph driver failed");
            } else {
                smoke::wayland(child, &artifacts)?;
            }
        }
        Some("--streaming-chat") => {
            child.arg("--streaming-chat");
            smoke::streaming_chat(child, &artifacts)?;
        }
        Some("--saved-chat") => {
            child.arg("--saved-chat");
            smoke::saved_chat(child, &artifacts)?;
        }
        scenario => {
            if scenario == Some("--live") {
                // Only the explicit live run uses the owned test runner's connection.
                child.arg("--live");
                for name in ["LEMONADE_URL", "LEMONADE_API_KEY", "LEMONADE_ADMIN_API_KEY"] {
                    child.env(name, env::var_os(name).context("use make ui-driver-live")?);
                }
            }
            let status = child.status()?;
            ensure!(status.success(), "UI driver exited with {status}");
        }
    }
    home.close()?;
    Ok(())
}

type Opening = gpui::Task<Result<(AnyWindowHandle, gpui::Entity<AppView>)>>;

fn open_workspace(
    cx: &mut gpui::App,
    options: WindowOptions,
    scenario: Option<&str>,
) -> Result<Opening> {
    let mut config = AppConfig::load_user(&packaged_defaults_dir()?)?;
    if scenario == Some("--wayland-graph") {
        config.ui.font_size = 22.;
    }
    let config = Arc::new(config);
    let mut prepared = prepare_app(&config, &StartupTimeline::default())?;
    if scenario == Some("--wayland-universe") && prepared.snapshot.nodes.is_empty() {
        universe::seed(&prepared.graph)?;
        prepared.snapshot = u_forge_graph_view::build_snapshot(&prepared.graph)?;
    } else if scenario == Some("--wayland-labels") && prepared.snapshot.nodes.is_empty() {
        ferry_crossing(&prepared.graph)?;
        prepared.snapshot = u_forge_graph_view::build_snapshot(&prepared.graph)?;
    } else if scenario == Some("--wayland-words") {
        for description in ["Iron gate", "Salt pier"] {
            u_forge_core::ObjectBuilder::location("Echo [North]".into())
                .with_description(description.into())
                .add_to_graph(&prepared.graph)?;
        }
        prepared
            .graph
            .refresh_search(&u_forge_core::queue::CancellationToken::new())?;
        prepared.snapshot = u_forge_graph_view::build_snapshot(&prepared.graph)?;
    } else if scenario == Some("--wayland-likely") {
        viewpoint::trade_routes(&prepared.graph)?;
        prepared
            .graph
            .refresh_search(&u_forge_core::queue::CancellationToken::new())?;
        prepared.snapshot = u_forge_graph_view::build_snapshot(&prepared.graph)?;
    } else if scenario == Some("--wayland-anchors") {
        viewpoint::anchored_only(&prepared.graph)?;
        prepared.snapshot = u_forge_graph_view::build_snapshot(&prepared.graph)?;
    } else if scenario == Some("--wayland-graph") {
        viewpoint::connections(&prepared.graph)?;
        prepared.snapshot = u_forge_graph_view::build_snapshot(&prepared.graph)?;
    }
    if matches!(scenario, Some("--viewpoint" | "--avatar")) {
        let [mara, ..] = viewpoint::seed(&prepared.graph)?;
        if scenario == Some("--avatar") {
            let directory = config.storage.db_path.join("workspace-avatars");
            std::fs::create_dir_all(&directory)?;
            image::RgbaImage::from_fn(128, 128, |x, y| {
                if x.abs_diff(64) + y.abs_diff(64) < 46 {
                    image::Rgba([255, 202, 60, 255])
                } else {
                    image::Rgba([15, 88, 143, 255])
                }
            })
            .save(directory.join(format!("{mara}.png")))?;
        }
        prepared.snapshot = u_forge_graph_view::build_snapshot(&prepared.graph)?;
    }
    if scenario == Some("--saved-chat") {
        GraphOnlyDriver::seed_encounter(&config.storage.db_path, prepared.graph.world_id()?)?;
    }
    let runtime = Arc::new(tokio::runtime::Runtime::new()?);
    if scenario != Some("--live") {
        cx.set_global(GraphOnlyDriver);
    }
    UiTheme::init(cx);
    cx.bind_keys(action_key_bindings(cx));
    Ok(gpui::open_window(options, cx, move |_, cx| {
        cx.new(|cx| {
            AppView::new(
                prepared.snapshot,
                prepared.graph,
                prepared.schema_manager,
                config.data.import_file.clone(),
                config.data.schema_dir.clone(),
                config,
                runtime,
                cx,
            )
        })
    }))
}

/// A quiet stretch for comparing adjacent arrows and a contested ferry landing.
fn ferry_crossing(graph: &u_forge_core::KnowledgeGraph) -> Result<()> {
    let mut positions = Vec::new();
    let mut add = |kind: &str, name: &str, x, y| -> Result<_> {
        let id =
            u_forge_core::ObjectBuilder::custom(kind.into(), name.into()).add_to_graph(graph)?;
        positions.push((id, x, y));
        Ok(id)
    };
    let mara = add("actor", "Mara", -175., -90.)?;
    let guild = add("faction", "Ferrymen", 135., -90.)?;
    let pier = add("place", "Salt Pier", -20., 75.)?;
    let baron = add("actor", "Baron Kel", 235., 105.)?;
    let bell = add("relic", "Drowned Bell", -175., 155.)?;
    let crew = add("faction", "Reef Knives", -275., 35.)?;
    let ivo = add("actor", "Ivo", -105., 50.)?;
    let shrine = add("place", "Flood Shrine", -70., 205.)?;
    let ferry = add("relic", "Night Ferry", 90., 145.)?;
    let customs = add("faction", "Harbor Watch", 270., 5.)?;
    add("event", "The Eclipse", 5., -180.)?;
    for (from, to, kind) in [
        (mara, guild, "leads"),
        (mara, guild, "owes"),
        (guild, mara, "protects"),
        (guild, pier, "leases"),
        (baron, guild, "taxes"),
        (baron, customs, "commands"),
        (customs, pier, "patrols"),
        (crew, ivo, "bribes"),
        (crew, bell, "seeks"),
        (ivo, pier, "guards"),
        (ivo, shrine, "tends"),
        (shrine, bell, "houses"),
        (bell, ferry, "summons"),
        (guild, ferry, "operates"),
        (ferry, pier, "docks_at"),
    ] {
        graph.connect_objects_str(from, to, kind)?;
    }
    graph.save_layout(&positions)?;
    graph.refresh_search(&u_forge_core::queue::CancellationToken::new())?;
    Ok(())
}

fn wayland(scenario: Option<String>) -> Result<()> {
    gpui::application().with_assets(Assets).run(move |cx| {
        let options = u_forge::window_chrome::main_window_options(cx);
        if scenario.as_deref() == Some("--wayland") {
            let config = Arc::new(AppConfig::load_user(&packaged_defaults_dir().unwrap()).unwrap());
            let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
            cx.set_global(GraphOnlyDriver);
            UiTheme::init(cx);
            cx.bind_keys(action_key_bindings(cx));
            let opening = gpui::open_window(options, cx, move |window, cx| {
                u_forge::app_view::Desktop::open(
                    config,
                    runtime,
                    StartupTimeline::default(),
                    window,
                    cx,
                )
                .unwrap()
            });
            cx.spawn(async move |_| {
                opening.await.expect("opening Wayland desktop");
            })
            .detach();
            return;
        }
        let opening =
            open_workspace(cx, options, scenario.as_deref()).expect("preparing Wayland workspace");
        cx.spawn(async move |_| {
            opening.await.expect("opening Wayland workspace");
        })
        .detach();
    });
    Ok(())
}

fn workspace(
    scenario: Option<&str>,
) -> Result<(HeadlessAppContext, AnyWindowHandle, gpui::Entity<AppView>)> {
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(Assets),
        || {
            gpui::platform::current_headless_renderer()
                .context("initializing the GPUI headless renderer")?
                .context("no GPUI headless renderer on this platform")
                .map(Some)
        },
    );
    if scenario == Some("--live") {
        // The live workspace awaits real I/O outside GPUI's test executor.
        cx.allow_parking();
    }
    let opening = cx.update(|cx| {
        open_workspace(
            cx,
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: size(px(1200.), px(800.)),
                })),
                focus: false,
                show: false,
                ..Default::default()
            },
            scenario,
        )
    })?;
    cx.run_until_parked();
    let (window, view) = cx
        .foreground_executor()
        .block_test(opening)
        .context("opening headless workspace")?;
    Ok((cx, window, view))
}

fn drive(scenario: Option<&str>) -> Result<()> {
    let (mut cx, window, view) = workspace(scenario)?;
    let mut stream = streaming::Stream::default();
    let mut session = Session::new();
    session.add_window(window);
    let mut failed = false;
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let mut words = line.split_whitespace();
        let command = words.next();
        // Kit accepts absolute paths. Confine captures to the fresh working directory.
        let reply = if command == Some("screenshot")
            && !words.next().is_some_and(|file| {
                file.ends_with(".png")
                    && file
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
                    && words.next().is_none()
            }) {
            json!({"ok":false,"error":"screenshot needs a simple .png filename"})
        } else if scenario == Some("--viewpoint") && line == "canvas-focused" {
            let focused = cx.update_window(window, |_, window, cx| {
                GraphOnlyDriver::canvas_focused(view.read(cx), window, cx)
            })?;
            json!({"ok":true,"focused":focused})
        } else if scenario == Some("--viewpoint") && line == "viewpoint-state" {
            let (selected, viewpoint) =
                cx.update(|cx| GraphOnlyDriver::viewpoint_state(view.read(cx), cx));
            json!({"ok":true,"selected":selected,"viewpoint":viewpoint})
        } else if scenario == Some("--viewpoint") && line == "unlink-tip" {
            cx.update(|cx| GraphOnlyDriver::unlink_tip(view.read(cx)))?;
            cx.run_until_parked();
            cx.advance_clock(std::time::Duration::from_millis(32));
            cx.run_until_parked();
            json!({"ok":true})
        } else if scenario == Some("--streaming-chat") && line.starts_with("stream-") {
            cx.update_window(window, |_, window, cx| {
                stream.step(&line, &view, window, cx)
            })??;
            cx.run_until_parked();
            json!({"ok":true})
        } else {
            let Some(reply) = cx.update(|cx| session.execute(&line, cx)) else {
                continue;
            };
            let reply: Value = serde_json::from_str(&reply)?;
            if command == Some("resize") && reply["ok"] == true {
                // TestWindow changes the render target but does not fire the
                // platform resize callback. Refresh layout, not just the crop.
                cx.update_window(window, |_, window, cx| window.bounds_changed(cx))?;
            }
            cx.run_until_parked();
            if command == Some("frame") && reply["ok"] == true {
                // Kit pumps the renderer but not the headless clock. Let debounced
                // graph changes reach the workspace after creation and edits.
                let count = words
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(1);
                cx.advance_clock(std::time::Duration::from_millis(16 * count));
                cx.run_until_parked();
            }
            reply
        };
        writeln!(out, "{reply}")?;
        out.flush()?;
        failed |= reply["ok"] != true;
        if line.trim() == "quit" {
            break;
        }
    }
    ensure!(!failed, "one or more UI driver commands failed");
    Ok(())
}
