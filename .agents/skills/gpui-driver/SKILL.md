---
name: gpui-driver
description: Reproduce GPUI layout or interaction bugs headlessly, run focused Assistant scenarios, and inspect PNG captures and simulated input.
---

# Reproduce a UI bug

With the [Linux prerequisites](../../../BUILD.md#prerequisites), Make builds
the driver on demand. No driver installation or MCP setup needed. Note the
expected control, action and viewport, then run the closest check from the repo root:

```sh
env -u DISPLAY -u WAYLAND_DISPLAY CARGO_BUILD_JOBS=4 make test-ui-driver
```

- The default check closes setup, toggles Search and opens Settings. Expect
  a pass and a `UI driver artifacts:` directory on stderr. Compare `settings.png`
  and `narrow.png`: Saved should be disabled but fully in view at both widths.
- Substitute `test-ui-saved-chat` for wrapping after dragging the Assistant
  divider. Compare the narrow and wide encounter images for clipped rows.
- Substitute `test-ui-streaming-chat` for selection or scroll drift on append.
  Compare each before/after pair and check the assertions: unchanged reader
  images alone don't prove offscreen growth.

Use these Make targets with synthetic input only. The real AppView runs with
a temporary profile and no inference, **not** in a filesystem sandbox.

## Reduce to one interaction

Adapt this stdin session when a preset misses the bug:

```sh
env -u DISPLAY -u WAYLAND_DISPLAY make ui-driver <<'EOF'
frame 2
click id:close within=dialog-close
frame 2
find id:status-search
click id:status-search
frame 2
find id:status-search
screenshot search.png
EOF
```

Expect one JSON reply per command and Search's `checked` to flip false → true.
If `count` is zero, advance frames and use `find role:button` to check selectors
and overlays. A miss isn't a protocol error. Locate the first `ok: false`
even if later steps succeed: the run fails at EOF. Use bare PNG filenames.
For startup or capture failures check stderr, system fonts and the headless
WGPU adapter before diagnosing UI code.

Open the PNGs at the reported path. Compare element bounds to the logical
viewport (captures are 2×); inspect clipping and contrast, not image hashes.
Report the smallest input, expected vs observed state and capture paths.
Keep images out of Git and remove generated artifacts after review.

This tests simulated input, not native timing, focus, compositor scaling,
clipboard or IME. Flag those for separate human checks; don't launch a desktop.
See [headless checks](../../../docs/ui-driver.md) for fixtures and protocol limits.
