# Desktop UI checks

From the checkout root with [build prerequisites](../BUILD.md#prerequisites),
fonts and a working WGPU adapter:

```sh
env -u DISPLAY -u WAYLAND_DISPLAY CARGO_BUILD_JOBS=4 make test-ui-driver
```

GPUI Kit drives the real `AppView` without a browser, account or model. The
[debug host](../crates/u-forge/src/ui_driver/main.rs) starts a child with a
cleared environment and temporary home, bypasses inference and deletes the
profile on exit. **Not a filesystem sandbox:** use synthetic data and trusted
commands only. Make skips runtime provisioning; set `CARGO_NET_OFFLINE=true`
with cached dependencies. `make lint-ui-driver` checks the optional feature.

Inspect the folder printed after `UI driver artifacts:`. Headless PNGs have
twice the logical dimensions. Check clipping, wrapping and contrast, not hashes:
fonts, drivers and generated paths vary. Keep raw runs temporary. For docs,
select only captures that explain a task, check their contents and link the
PNG from the relevant guide. Delete unused captures after review.

## What to inspect

[Scenarios and assertions](../crates/u-forge/src/ui_driver/smoke.rs) check
command replies and capture dimensions. A passing assertion about a visible
control doesn't prove its text fits.

- `make test-ui-driver`: compare `setup.png`, `settings.png` and `narrow.png`.
  Close dismissed setup, Search toggled on and Ctrl+, opened Settings. The
  disabled **Saved** button should fit at both 1200×800 and 800×700.
- `make test-ui-avatar`: check Mara's gold diamond on the canvas and in
  Details at both widths. The Ivos and legend keep their silhouettes. Reset
  should restore Mara's too. `avatar_picker` tests simulated dialog responses.
- `make test-ui-saved-chat`: Assistant reopens the synthetic **Moonrise**
  conversation. Compare `encounter-narrow.png` and `encounter-wide.png` at
  dock widths of about 360 and 760. The owl paragraph should reflow without
  clipping the Café heading, roll table, indented `λ = 42` or composer. The
  user message should retain its literal asterisks.
- `make test-ui-streaming-chat`: compare the `selection` and `reader` pairs.
  **Café at dusk** stays selected without later words. The numbered lines
  stay put as two paragraphs arrive offscreen. The [driver](../crates/u-forge/src/chat_panel/driver.rs)
  checks clipboard text, highlights, document growth and scroll offset. It then
  scrolls back to the end and checks that the next paragraph stays in view.
  Test real drag selection, pasting to another app and wheel or touchpad separately.

### Viewpoint

`make test-ui-viewpoint` uses the [shipped ontology](../defaults/example_data/eel-gate/ontology/)
with a [five-item fixture](../crates/u-forge/src/ui_driver/viewpoint.rs), not
Eel Gate's facts. In `choose.png` the two Ivos have distinct IDs. In `pinned.png`
check the actor silhouettes and place peaks. Caps mark Ivo, Mara and Mill but
not Yard. Selecting Mara adds a white ring without moving the pin.

Compare [the highlighted tip](sine-nomine.md#tell-one-person) in `why.png`
and `narrow.png` with `private.png` after scrolling. The other Ivo in
`stranger.png` has no tip. Turning Viewpoint off keeps selection and lines.
After the driver removes the disclosure, `unlinked.png` should still show
Mara's notes but not the tip.

## Drive it yourself

```sh
make ui-driver <<'EOF'
frame 2
click id:close within=dialog-close
frame 2
find id:status-search
click id:status-search
frame 2
find id:status-search
key ctrl-,
resize 800 700
frame 3
find id:settings-save
screenshot narrow.png
EOF
```

Send one [Kit command](https://gpui-kit.com/docs/driver/) per line. Blank
lines and comments get no reply. Expect one JSON object per command; Search's
`checked` should change from false to true. Zero matches isn't an error.
Discover controls with `find role:button`; disambiguate with `within=` or
`nth=`. Prefer `frame N`: synchronous `wait` settles a frame, not wall time.
`record` and `foreground` need the running driver. Use a bare `.png` name
(ASCII letters, digits, dots, underscores or hyphens). EOF or `quit` exits;
any `ok: false` makes the final status nonzero. No fallback renderer or
placeholder masks a graphics failure.

## Check Wayland window decorations

`make test-ui-wayland` **opens a visible window and may take focus**. Use a
private Wayland display when possible. The child receives the absolute socket
from `WAYLAND_DISPLAY` (relative to `XDG_RUNTIME_DIR` if needed). No X11 or
headless fallback. This target runs a fixed setup/close sequence, not the
interactive commands above.

Compare `setup.png` and `workspace.png`. The images must differ and match
the reported scale: 1200×800 at 150% gives 1800×1200. For client decorations,
check the centered title, controls, unobstructed menu and untiled margins.
For server decorations, look for an unwanted second title bar. The [GPUI
patch](../crates/gpui-patched/README.md) captures the client scene, not desktop
pixels or compositor decorations. Verify native focus, input and IME separately.
