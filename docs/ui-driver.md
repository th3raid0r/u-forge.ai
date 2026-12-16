# Headless desktop checks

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
[`ui_driver/main.rs`](../crates/u-forge/src/ui_driver/main.rs); `workspace()`
prepares the isolated graph before constructing `AppView`. A future saved-chat
check could seed synthetic data there before opening the view.

This verifies rendered content and simulated input, not native behavior. Check
compositor scaling, window chrome, focus, real keyboard/pointer input and IME
composition separately on a desktop.
