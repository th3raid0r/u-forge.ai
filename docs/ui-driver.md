# Desktop UI checks

## Headless desktop checks

From a checkout with the [Linux build prerequisites](../BUILD.md#prerequisites), run:

```sh
env -u DISPLAY -u WAYLAND_DISPLAY CARGO_BUILD_JOBS=4 make test-ui-driver
```

This builds a development-only binary and drives the real `AppView` through
GPUI Kit. No display, browser, agent, model or Lemonade installation is needed.
Cargo may fetch locked Rust dependencies on a first build. For a warm cache,
set `CARGO_NET_OFFLINE=true` to prevent Cargo downloads too.

Expect a fresh `UI driver artifacts: /tmp/u-forge-frames-…` directory on stderr
and a passing summary. The [smoke scenario](../crates/u-forge/src/ui_driver/smoke.rs)
checks one JSON response per command and a clean exit on EOF. It verifies:

- First-run **Next** and **Close** are visible. After clicking Close the setup
  control disappears, and clicking **Search** changes `checked` from false to true.
- Ctrl+, opens Settings. **Saved** is visible, disabled and inside the viewport
  at both 1200×800 and 800×700 logical pixels. Checking bounds catches a cropped
  frame even if a control still reports `visible: true`.
- `setup.png` and `settings.png` decode at 2400×1600; `narrow.png` decodes at
  1600×1400. All three are nonuniform images at Kit's 2× test scale.

Inspect the images for wrapping, clipping and contrast. Don't compare hashes:
fonts, graphics drivers and temporary paths can differ. The directory is kept
for inspection; delete it when finished. Don't commit generated PNGs.

## Check Wayland window decorations

Run `make test-ui-wayland` from a Linux Wayland session. **This opens a
visible window** on the selected display and may take focus. The debug host
passes only the resolved Wayland socket to its isolated profile and starts
Kit's native stdin driver with a fixed command sequence. A relative
`WAYLAND_DISPLAY` needs `XDG_RUNTIME_DIR`; an absolute socket path also works.
There is no fallback to X11 or the headless renderer.

Open `setup.png` and `workspace.png` in the printed artifacts directory.
The check verifies a visible window, the setup control disappearing after a
click, and distinct nonblank PNGs at the window's reported scale. At 125%,
a 1200×800 window should yield 1500×1000 images. Inspect the top edge:

- With client decorations, look for a centered title, window controls and
  an unobstructed menu underneath. Check the outer margins when untiled.
- With server decorations, the app must not draw a second title bar.

The [GPUI patch](../crates/gpui-patched/README.md) renders only the app's
scene, not desktop pixels or server decorations. Verify compositor effects,
native input, focus and IME separately. Keep using `make ui-driver` for
interactive display-free commands.

## Check a local avatar

Run `make test-ui-avatar`. The isolated workspace starts with a generated
gold diamond on blue for Mara. Compare `avatar.png` and `narrow.png`:
Mara's node and square Details preview should match, while both Ivos and the
legend keep the actor silhouette. At 800 × 700 the local-only note and format
limits should fit below the controls. In `reset.png` the silhouette returns
to both places. The native file dialog is exercised separately with simulated GPUI
responses in the `avatar_picker` test.

## Inspect the World Canvas from an actor’s viewpoint

Run `make test-ui-viewpoint` to seed the fresh Sine Nomine proposal in the
isolated profile from its standalone initial package. In `choose.png`, the
two Ivos have different IDs. In `pinned.png` the driver checks the filled
bust in the type color directly on the World group, and in dark ink on
Mara's node and the color legend. Look for peaks on the place group and
nodes. Caps mark Ivo, Mara and the Mill, but not the Yard one hop farther
away. A diamond identifies an item link; a cross marks a private
row. Selecting Mara adds a white ring without moving the pin.

Compare `why.png` at 1200×800 and `narrow.png` at 800×700. The attributed
floorboard tip is highlighted, not the source link. Scroll the explanation
(or use Page Up/Down with a control focused) to see the private notes in
`private.png`. In `stranger.png` the other Ivo has no highlighted tip.
`off.png` keeps the lines, Details and selection. After repinning the
recipient, the driver removes the exact disclosure via a graph edit.
`unlinked.png` should show public Mara and her private notes, but no tip.

## Reopen a saved Assistant reply

```sh
env -u DISPLAY -u WAYLAND_DISPLAY CARGO_BUILD_JOBS=4 make test-ui-saved-chat
```

The [fixture](../crates/u-forge/src/ui_driver/fixture.rs) saves one synthetic
**Moonrise** conversation through `ChatHistoryStore` before `AppView` opens.
The workspace resumes its latest session normally. The scenario closes setup,
opens Assistant and drags the right resize handle without changing the
1440×1100 viewport. It checks the seam position (about 360 then 760 logical
pixels from the right), the active history title and the second row's **Copy
message** button at both widths.

Inspect `encounter-narrow.png` and `encounter-wide.png` (2880×2200 each) in
the reported artifact directory. The owl paragraph should wrap at the narrow
width and reflow when widened. Check that the Café heading, both roll-table
rows and the indented `λ = 42` below `roll:` are readable without clipping.
The user row above should still show `**literal**`, including the asterisks,
and neither row should overlap its neighbor or the composer. These are visual
checks, not pixel comparisons. The [offline GPUI tests](../crates/u-forge/src/chat_panel/markdown_tests.rs)
cover source preservation, selection and clipboard behavior separately.

## Capture a streaming selection and reader position

```sh
env -u DISPLAY -u WAYLAND_DISPLAY CARGO_BUILD_JOBS=4 make test-ui-streaming-chat
```

The [scenario](../crates/u-forge/src/ui_driver/smoke.rs) opens Assistant in
a fresh 1200×800 workspace. It feeds synthetic `TextDelta` events through the
[panel reducer](../crates/u-forge/src/chat_panel/driver.rs), focuses the live
Markdown document and sends Ctrl+A once. Inspect the four 2400×1600 PNGs:

- `selection-before.png` and `selection-after.png`: **Café at dusk** stays
  highlighted. The new “beside the bell tower.” should be visible but unselected.
- `reader-before.png` and `reader-after.png`: after 32 numbered paragraphs,
  Kit scrolls up from the bottom and partway into the first row. The selection
  and numbered lines should stay in place as two more paragraphs arrive offscreen.

The driver drains GPUI tasks and advances frames, checks the completed parse
against the accumulated source, probes painted highlights and requires a fresh
Ctrl+C to copy exactly `Café at dusk` (no markup or newline). For each offscreen
append it also checks that document height grows while the list row, pixel
offset and document origin stay fixed. The reader images alone can't prove growth.

On a native Linux desktop, separately drag-select during streaming, paste into
another app, and scroll away and back with a wheel or touchpad. Check focus,
highlight placement and clipping at the compositor's actual scale.

## Drive it yourself

```sh
make ui-driver <<'EOF'
frame 2
find id:world-setup-primary
find id:close within=dialog-close
screenshot setup.png
click id:close within=dialog-close
frame 2
find id:world-setup-primary
find id:status-search
click id:status-search
frame 2
find id:status-search
key ctrl-,
frame 3
find id:settings-save
screenshot settings.png
resize 800 700
frame 3
find id:settings-save
screenshot narrow.png
EOF
```

Use [Kit driver syntax](https://gpui-kit.com/docs/driver/), one command per
line. Blank lines and `#` comments have no reply. Each command flushes one
JSON object to stdout. `find` returns `count` and `elements`; no matches is
not a protocol error. Use `find role:button` to discover current labels and
paths. The setup dialog's close button is `id:close within=dialog-close`.

- `windows`, `target`, `find`, `move`, `click`, `down`, `up`, `drag`, `scroll`,
  `key`, `type`, `frame`, `wait`, `resize`, `appearance`, `screenshot`, `quit`
  use Kit's synchronous session. Prefer `frame N`: `wait` settles a frame
  rather than sleeping, and paced input does not model real timing. `record`
  and `foreground` require Kit's running driver and are unsupported here.
- `screenshot` takes a bare `.png` filename (ASCII letters, digits, dots,
  underscores and hyphens). Paths outside the run directory aren't accepted.
- EOF or `quit` ends the session. A command error returns `ok: false` and
  causes a nonzero exit at the end, even if later commands succeed. Startup
  errors go to stderr and fail the run. Linux needs a usable WGPU headless
  adapter and system fonts. If renderer initialization or capture fails,
  check the graphics driver and adapter availability; no placeholder image
  or native window is substituted.

## Isolation and limits

Use the Make targets: they skip embedded runtime provisioning. The host runs
its UI child with a cleared environment, temporary home (including XDG
configuration, world and cache) and separate artifact directory. The parent
removes the profile after the child exits. The driver context bypasses runtime
discovery and reconnect even when a staged server exists. This is a trusted
local UI tool, not a filesystem sandbox: use only synthetic data and commands.

The `ui-driver` Cargo feature is off by default. `make lint-ui-driver` checks
its gated target. The Kit `Session` integration is confined to
[`ui_driver/main.rs`](../crates/u-forge/src/ui_driver/main.rs); `open_workspace()`
prepares the isolated graph before constructing `AppView`. Only the saved-chat
scenario seeds history.

The headless checks verify rendered content and simulated input. Check
compositor scaling, window chrome, focus, real keyboard/pointer input and IME
composition separately on a desktop.
