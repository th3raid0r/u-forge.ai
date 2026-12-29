//! Exercise the same stdin, JSON replies, renderer and EOF teardown as an external client.
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

enum Check {
    Success,
    Gone,
    Button(&'static str, Option<(&'static str, bool)>),
    Resize(u32, u32),
    Capture,
    NativeWindow,
    NativeCapture,
    DockWidth(u32),
    Viewpoint(Option<u8>, Option<u8>),
    CanvasFocus(bool),
}

pub(super) fn run(command: Command, artifacts: &Path) -> Result<()> {
    use Check::*;
    let saved = || Button("Saved", Some(("disabled", true)));
    let steps = [
        ("frame 2", Success),
        ("find id:world-empty", Button("Empty Universe", None)),
        (
            "find id:world-import",
            Button("Import Schema/Universe", None),
        ),
        ("find id:world-demo", Button("Demo Universe", None)),
        ("find id:close within=dialog-close", Button("Close", None)),
        ("screenshot setup.png", Capture),
        ("click id:close within=dialog-close", Success),
        ("frame 2", Success),
        ("find id:world-empty", Gone),
        (
            "find id:status-search",
            Button("Search", Some(("checked", false))),
        ),
        ("click id:status-search", Success),
        ("frame 2", Success),
        (
            "find id:status-search",
            Button("Search", Some(("checked", true))),
        ),
        ("key ctrl-,", Success),
        ("frame 3", Success),
        ("find id:settings-save", saved()),
        ("screenshot settings.png", Capture),
        ("resize 800 700", Resize(800, 700)),
        ("frame 3", Success),
        ("find id:settings-save", saved()),
        ("screenshot narrow.png", Capture),
    ];
    execute(command, artifacts, steps)?;
    println!("Passed: setup closed, Search toggled, Saved disabled at both sizes");
    Ok(())
}

pub(super) fn wayland(command: Command, artifacts: &Path) -> Result<()> {
    use Check::*;
    execute(
        command,
        artifacts,
        [
            ("wait 350", Success),
            ("windows", NativeWindow),
            ("find id:world-empty", Button("Empty Universe", None)),
            (
                "find id:world-import",
                Button("Import Schema/Universe", None),
            ),
            ("find id:world-demo", Button("Demo Universe", None)),
            ("screenshot setup.png", NativeCapture),
            ("click id:world-import", Success),
            ("wait 200", Success),
            ("find id:world-setup-primary", Button("Next", None)),
            ("click id:world-setup-back", Success),
            ("wait 200", Success),
            ("find id:world-empty", Button("Empty Universe", None)),
            ("click id:close within=dialog-close", Success),
            ("wait 250", Success),
            ("find role:dialog", Gone),
            ("screenshot workspace.png", NativeCapture),
        ],
    )?;
    ensure!(
        std::fs::read(artifacts.join("setup.png"))?
            != std::fs::read(artifacts.join("workspace.png"))?,
        "native capture did not change after closing setup"
    );
    println!("Passed: captured the native Wayland window before and after closing setup");
    Ok(())
}

pub(super) fn avatar(command: Command, artifacts: &Path) -> Result<()> {
    use Check::*;
    execute(
        command,
        artifacts,
        [
            ("frame 3", Success),
            ("click label:Mara", Success),
            ("frame 3", Success),
            ("find id:avatar-choose", Button("Choose avatar…", None)),
            ("screenshot avatar.png", Capture),
            ("resize 800 700", Resize(800, 700)),
            ("frame 3", Success),
            ("screenshot narrow.png", Capture),
            ("click id:avatar-reset", Success),
            ("frame 3", Success),
            ("screenshot reset.png", Capture),
            ("click id:graph-size-connections", Success),
            ("frame 3", Success),
            ("screenshot uniform.png", Capture),
        ],
    )?;
    // The narrow viewport is 1600 × 1400 physical pixels at 2×.
    let narrow = image::open(artifacts.join("narrow.png"))?.into_rgba8();
    for (x, y) in [(1086, 411), (642, 1170)] {
        let [r, g, b, _] = narrow.get_pixel(x, y).0;
        ensure!(
            r > 230 && g > 175 && b < 90,
            "missing gold avatar at {x},{y}"
        );
    }
    ensure!(
        (1090..1106).any(|x| (414..431).any(|y| actor_ink(&narrow, x, y))),
        "missing actor marker on Mara's portrait"
    );
    check_bust(&narrow, 1286, 311, "Ivo's node")?;
    let reset = image::open(artifacts.join("reset.png"))?.into_rgba8();
    // The selection ring must not recolor or invert the restored bust.
    check_bust(&reset, 1086, 411, "Mara's reset node")?;
    let uniform = image::open(artifacts.join("uniform.png"))?.into_rgba8();
    let ink = |image: &image::RgbaImage| {
        (1260..1312)
            .flat_map(|x| (285..337).map(move |y| (x, y)))
            .filter(|&(x, y)| actor_ink(image, x, y))
            .count()
    };
    ensure!(
        ink(&reset) > ink(&uniform),
        "Ivo has two links to Mara's one"
    );
    for y in 397..425 {
        for x in 1072..1100 {
            ensure!(
                actor_ink(&uniform, x, y) == actor_ink(&uniform, x + 200, y - 100),
                "different reset silhouette at {x},{y}"
            );
        }
    }
    Ok(())
}

pub(super) fn viewpoint(command: Command, artifacts: &Path) -> Result<()> {
    use Check::*;
    let ivo = "click id:viewpoint-00000002-0000-4000-8000-000000000000";
    let stranger = "click id:viewpoint-00000003-0000-4000-8000-000000000000";
    execute(
        command,
        artifacts,
        [
            ("frame 2", Success),
            // Painted nodes have no element IDs. At 1200×800 the origin is
            // Mara; Ivo and Mill use their saved offsets from the fixture.
            ("viewpoint-state", Viewpoint(None, None)),
            ("click 633 493", Success),
            ("frame 2", Success),
            ("viewpoint-state", Viewpoint(Some(3), None)),
            ("canvas-focused", CanvasFocus(true)),
            ("click 633 493", Success),
            ("frame 3", Success),
            ("screenshot lower-second.png", Capture),
            ("viewpoint-state", Viewpoint(Some(3), Some(3))),
            ("canvas-focused", CanvasFocus(true)),
            // A subsequent press here belongs to Details, not the canvas.
            ("click 633 493", Success),
            ("frame 2", Success),
            ("canvas-focused", CanvasFocus(false)),
            ("click id:viewpoint-off", Success),
            ("frame 2", Success),
            ("click 743 380", Success),
            ("frame 2", Success),
            ("click id:status-details", Success),
            ("frame 2", Success),
            ("viewpoint-state", Viewpoint(None, None)),
            // A drag over the new dock is not a click, even back at its origin.
            ("down 633 493", Success),
            ("frame 2", Success),
            ("up 633 493", Success),
            ("down 633 493", Success),
            ("frame 2", Success),
            ("canvas-focused", CanvasFocus(true)),
            ("move 663 493", Success),
            ("move 633 493", Success),
            ("up 633 493", Success),
            ("frame 3", Success),
            ("viewpoint-state", Viewpoint(Some(3), None)),
            ("click 743 380", Success),
            ("frame 2", Success),
            ("click id:status-details", Success),
            ("frame 2", Success),
            ("viewpoint-state", Viewpoint(None, None)),
            // Let Details open and resize the canvas between the two presses.
            ("click 743 418", Success),
            ("frame 2", Success),
            ("click 743 418", Success),
            ("frame 3", Success),
            ("screenshot mara.png", Capture),
            ("viewpoint-state", Viewpoint(Some(1), Some(1))),
            ("click 843 205", Success),
            ("frame 3", Success),
            ("viewpoint-state", Viewpoint(Some(2), Some(1))),
            ("click id:viewpoint-why", Success),
            ("frame 2", Success),
            ("screenshot inspect.png", Capture),
            ("click id:viewpoint-why", Success),
            ("frame 2", Success),
            ("click 843 205 count=2", Success),
            ("frame 3", Success),
            ("viewpoint-state", Viewpoint(Some(2), Some(2))),
            ("click 918 285 count=2", Success),
            ("frame 3", Success),
            ("viewpoint-state", Viewpoint(Some(4), Some(2))),
            ("click id:viewpoint-off", Success),
            ("frame 2", Success),
            ("viewpoint-state", Viewpoint(Some(4), None)),
            ("find id:viewpoint-toggle", Button("Viewpoint", None)),
            ("click 743 380", Success),
            ("click id:viewpoint-toggle", Success),
            ("frame 2", Success),
            ("screenshot choose.png", Capture),
            (ivo, Success),
            ("frame 3", Success),
            ("screenshot pinned.png", Capture),
            ("click label:Mara", Success),
            ("frame 3", Success),
            ("click id:viewpoint-why", Success),
            ("frame 3", Success),
            ("screenshot why.png", Capture),
            ("resize 800 700", Resize(800, 700)),
            ("frame 3", Success),
            ("find id:viewpoint-why", Button("Hide", None)),
            ("screenshot narrow.png", Capture),
            ("scroll 370 260 0 -400", Success),
            ("frame 3", Success),
            ("screenshot private.png", Capture),
            ("click id:viewpoint-change", Success),
            ("frame 2", Success),
            (stranger, Success),
            ("frame 3", Success),
            ("screenshot stranger.png", Capture),
            ("click id:viewpoint-off", Success),
            ("frame 2", Success),
            ("find id:viewpoint-toggle", Button("Viewpoint", None)),
            ("screenshot off.png", Capture),
            ("click id:viewpoint-toggle", Success),
            ("frame 2", Success),
            (ivo, Success),
            ("frame 3", Success),
            ("click id:viewpoint-why", Success),
            ("frame 2", Success),
            ("unlink-tip", Success),
            ("frame 3", Success),
            ("screenshot unlinked.png", Capture),
        ],
    )?;
    println!("Captured pinned, mixed, stranger, off and unlinked views");
    Ok(())
}

fn actor_ink(image: &image::RgbaImage, x: u32, y: u32) -> bool {
    let [r, g, b, _] = image.get_pixel(x, y).0;
    r < 120 && g > 200 && b > 190
}

// Check the filled head and shoulders, with the panel showing through
// beside the head. Allow a few pixels of layout variation.
fn check_bust(image: &image::RgbaImage, x: u32, y: u32, label: &str) -> Result<()> {
    let ink = |x, y| actor_ink(image, x, y);
    let background = |x, y| image.get_pixel(x, y).0[1] < 50;
    let found = (x - 6..=x + 6).any(|x| {
        (y - 6..=y + 6).any(|y| {
            background(x - 10, y - 5)
                && background(x + 10, y - 5)
                && (y - 7..=y + 8).all(|row| ink(x, row))
                && (x - 8..=x + 8).all(|col| ink(col, y + 8))
        })
    });
    ensure!(found, "missing filled actor icon in {label}");
    Ok(())
}

pub(super) fn saved_chat(command: Command, artifacts: &Path) -> Result<()> {
    use Check::*;
    let history = || Button("Conversation history: Moonrise", None);
    let steps = [
        ("frame 2", Success),
        ("click id:close within=dialog-close", Success),
        ("resize 1440 1100", Resize(1440, 1100)),
        ("frame 2", Success),
        ("click id:status-assistant", Success),
        ("frame 3", Success),
        ("find id:world-empty", Gone),
        ("find id:right-panel-resize-handle", DockWidth(360)),
        ("find id:history-selector-btn", history()),
        ("find id:copy-1", Button("Copy message", None)),
        ("screenshot encounter-narrow.png", Capture),
        (
            "drag id:right-panel-resize-handle 680 500 steps=10",
            Success,
        ),
        ("frame 3", Success),
        ("find id:right-panel-resize-handle", DockWidth(760)),
        ("find id:history-selector-btn", history()),
        ("find id:copy-1", Button("Copy message", None)),
        ("screenshot encounter-wide.png", Capture),
    ];
    execute(command, artifacts, steps)?;
    println!("Passed: reopened Moonrise at both Assistant dock widths");
    Ok(())
}

pub(super) fn streaming_chat(command: Command, artifacts: &Path) -> Result<()> {
    use Check::*;
    let steps = [
        ("frame 2", Success),
        ("click id:close within=dialog-close", Success),
        ("frame 2", Success),
        ("click id:status-assistant", Success),
        ("frame 3", Success),
        ("stream-start", Success),
        ("frame 3", Success),
        ("stream-focus", Success),
        ("key ctrl-a", Success),
        ("frame 2", Success),
        ("key ctrl-c", Success),
        ("stream-check", Success),
        ("screenshot selection-before.png", Capture),
        ("stream-append", Success),
        ("frame 3", Success),
        ("key ctrl-c", Success),
        ("stream-check", Success),
        ("screenshot selection-after.png", Capture),
        ("stream-grow", Success),
        ("frame 3", Success),
        ("stream-bottom", Success),
        // Scroll to the start, then partway into the user row. Keep the
        // original selection in view while the tail grows below the fold.
        ("scroll 1000 400 0 4000", Success),
        ("frame 2", Success),
        ("scroll 1000 400 0 -20", Success),
        ("frame 2", Success),
        ("key ctrl-c", Success),
        ("stream-reader-before", Success),
        ("screenshot reader-before.png", Capture),
        ("stream-bells", Success),
        ("frame 3", Success),
        ("key ctrl-c", Success),
        ("stream-reader-middle", Success),
        ("stream-owl", Success),
        ("frame 3", Success),
        ("key ctrl-c", Success),
        ("stream-reader-after", Success),
        ("screenshot reader-after.png", Capture),
        // Scrolling back to the end must resume following subsequent text.
        ("scroll 1000 400 0 -4000", Success),
        ("frame 3", Success),
        ("stream-bottom", Success),
        ("stream-bells", Success),
        ("frame 3", Success),
        ("stream-bottom", Success),
    ];
    execute(command, artifacts, steps)?;
    println!(
        "Passed: original selection painted and copied, reader held through two deltas and resumed following"
    );
    Ok(())
}

fn execute<const N: usize>(
    mut command: Command,
    artifacts: &Path,
    steps: [(&str, Check); N],
) -> Result<()> {
    use Check::*;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut input = child.stdin.take().context("missing driver stdin")?;
    let sent = steps
        .iter()
        .try_for_each(|(line, _)| writeln!(input, "{line}"));
    drop(input);
    let output = child.wait_with_output()?;
    sent?;
    let stdout = String::from_utf8(output.stdout)?;
    let mut replies = stdout.lines();
    let mut viewport = (1200, 800);
    for (line, check) in steps {
        let reply: Value = serde_json::from_str(
            replies
                .next()
                .with_context(|| format!("no reply for {line} ({})", output.status))?,
        )?;
        ensure!(reply["ok"] == true, "{line}: {reply}");
        match check {
            Success => (),
            CanvasFocus(expected) => ensure!(reply["focused"] == expected, "{line}: {reply}"),
            Viewpoint(selected, pinned) => {
                let id = |index: u8| format!("{index:08}-0000-4000-8000-000000000000");
                ensure!(
                    reply["selected"] == serde_json::json!(selected.map(id))
                        && reply["viewpoint"] == serde_json::json!(pinned.map(id)),
                    "expected selection {selected:?}, viewpoint {pinned:?}: {reply}"
                );
            }
            DockWidth(expected) => {
                let seam = &reply["elements"][0];
                ensure!(
                    reply["count"] == 1 && seam["visible"] == true,
                    "{line}: {reply}"
                );
                // The resize hit band straddles the seam. Allow its thickness,
                // not a change in viewport size, to account for the offset.
                let x = seam["bounds"]["x"].as_f64().context("missing dock seam")?;
                let width = f64::from(viewport.0) - x;
                ensure!(
                    (width - f64::from(expected)).abs() <= 10.,
                    "expected ~{expected}px Assistant dock: {reply}"
                );
                println!("Assistant dock: ~{expected}px (resize band starts at x={x})");
            }
            Resize(width, height) => viewport = (width, height),
            Gone => ensure!(reply["count"] == 0, "setup still open: {reply}"),
            NativeWindow => {
                let window = &reply["windows"][0];
                ensure!(
                    window["visible"] == true,
                    "no visible Wayland window: {reply}"
                );
                let dimension = |key: &str| -> Result<u32> {
                    Ok(window[key].as_f64().context("missing window size")?.round() as u32)
                };
                viewport = (dimension("width")?, dimension("height")?);
            }
            Capture | NativeCapture => {
                let file = line.trim_start_matches("screenshot ");
                let bytes = std::fs::read(artifacts.join(file))?;
                let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?
                    .into_rgba8();
                let scale = reply["scale"]
                    .as_f64()
                    .context("missing screenshot scale")?;
                let physical = |size| (f64::from(size) * scale).round() as u32;
                ensure!(
                    reply["path"] == file
                        && (matches!(check, NativeCapture) || scale == 2.0)
                        && reply["width"] == image.width()
                        && reply["height"] == image.height()
                        && image.dimensions() == (physical(viewport.0), physical(viewport.1)),
                    "wrong capture size: {reply}"
                );
                ensure!(
                    image.pixels().any(|p| p != image.get_pixel(0, 0)),
                    "blank frame: {file}"
                );
                if file == "pinned.png" {
                    check_bust(&image, 74, 174, "the Universe group")?;
                    check_bust(&image, 1486, 511, "Mara's node")?;
                    check_bust(&image, 2094, 778, "the legend")?;
                }
                println!("{file}: {}×{}", image.width(), image.height());
            }
            Button(label, state) => {
                let button = &reply["elements"][0];
                ensure!(
                    reply["count"] == 1 && button["role"] == "button" && button["visible"] == true,
                    "{line}: {reply}"
                );
                ensure!(button["label"] == label, "expected {label}: {reply}");
                if let Some((property, value)) = state {
                    ensure!(
                        button[property] == value,
                        "expected {property}={value}: {reply}"
                    );
                }
                let bounds = &button["bounds"];
                for (axis, span, limit) in [("x", "width", viewport.0), ("y", "height", viewport.1)]
                {
                    let start = bounds[axis].as_f64().context("missing position")?;
                    let size = bounds[span].as_f64().context("missing size")?;
                    ensure!(
                        start >= 0. && size > 0. && start + size <= f64::from(limit),
                        "outside {viewport:?}: {button}"
                    );
                }
            }
        }
    }
    ensure!(replies.next().is_none(), "unexpected extra stdout");
    ensure!(
        output.status.success(),
        "UI driver exited with {}",
        output.status
    );
    Ok(())
}
