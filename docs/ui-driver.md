# Desktop UI checks

From the checkout root with [build prerequisites](../BUILD.md#prerequisites),
fonts and a working WGPU adapter, prefer [Wayland](#check-wayland-window-decorations)
on Linux. Add a headless scenario for repeatable interaction and size checks.

```sh
make test-ui-wayland  # Visible native window; may take focus
make test-ui-driver   # Headless setup, Search and Settings
```

GPUI Kit drives the real `AppView`. The [debug host](../crates/u-forge/src/ui_driver/main.rs)
starts a child with a cleared environment and temporary home, then deletes
the profile on exit. **Not a filesystem sandbox:** use synthetic data and
trusted commands only. Except for [live mode](#use-live-assistant-and-search),
the driver skips runtime provisioning and inference. With cached dependencies
set `CARGO_NET_OFFLINE=true`. `make lint-ui-driver` checks the optional feature.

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

### Connections on Wayland

After `make test-ui-wayland`, run the same isolated driver with a fixed
[five-link universe](../crates/u-forge/src/ui_driver/viewpoint.rs) and 22 px text:

```sh
target/debug/ui-driver --wayland-graph <<'EOF'
wait 550
screenshot scaled.png
click id:graph-size-connections
wait 250
screenshot uniform.png
click id:graph-size-connections
wait 250
click label:Mara
wait 300
click label:Relationships
wait 250
screenshot details.png
resize 800 700
wait 300
screenshot narrow.png
EOF
```

At the same zoom Mara (5) should be larger than the right Ivo (3), the
left Ivo (1) and Alba (0). **Size by links** switches between those sizes
and uniform icons without moving them. Two arrows leave the same circle
toward the right Ivo; one returns on the opposite side. Look for one loop
and one straight arrow toward the left Ivo. In **Relationships** scroll to
see both disclosures and three stances. Unlink the incoming stance and save:
both linked icons should shrink, with two separate outgoing arrows remaining.

For a universe with only an `anchoredEdges` declaration (no narrative rule),
use `target/debug/ui-driver --wayland-anchors` instead. Mara's secret
supports Ivo's rumor. Look for one straight arrow in GM mode and the same
item link with an unavailable tick when Ivo is pinned. Check both selectors
under **Mara → Relationships**.

### Universe panel on Wayland

After `make test-ui-wayland`, run `target/debug/ui-driver --wayland-universe`.
In this [ferry crossing](../crates/u-forge/src/ui_driver/universe.rs), fold
**Reed County** and check that **Port Rill** stays on the graph. Reopen the
branch and change the city's **within** relationship to **Salt County** in
Details. Confirm the replacement and save. The city should appear once under
Salt County. Both listings of **Mara** should open the same pilot. See
[the panel controls](u-forge-default.md#browse-the-universe-panel).

### Edge labels on Wayland

After `make test-ui-wayland`, run `target/debug/ui-driver --wayland-labels`.
Dismiss setup with `click id:close within=dialog-close`. At the ferry landing,
Mara **leads** and **owes** the Ferrymen, who **protect** her in return. Check
all three captions on their own arcs, then drag Mara and zoom. Use
`click id:graph-edge-labels` to hide the captions without moving names or
arrows. Open `id:graph-filters`, uncheck `id:graph-Links-owes`, close the
filters and restore labels. Only **leads** and **protects** should return
between that pair. Try the toggle again at `resize 800 700`.

### Viewpoint

`make test-ui-viewpoint` uses the [shipped ontology](../defaults/schemas/u-forge-default/v2/)
with a [five-item fixture](../crates/u-forge/src/ui_driver/viewpoint.rs), not
the demo universe's facts. In `choose.png` the two Ivos have distinct IDs. In `pinned.png`
check the actor silhouettes and place peaks. Gold caps mark Ivo, Mara and Mill.
Yard, two links from Ivo, gets a short blue cap. Selecting Mara adds a white
ring without moving the pin.

Compare [the highlighted tip](u-forge-default.md#tell-one-person) in `why.png`
and `narrow.png` with `private.png` after scrolling. The other Ivo in
`stranger.png` has no tip. Turning Viewpoint off keeps selection and lines.
After the driver removes the disclosure, `unlinked.png` should still show
Mara's notes but not the tip.

For a larger universe run `target/debug/ui-driver --wayland-likely` after
`make test-ui-wayland`. Pin **Salvor Hardin** and hover over **Likely**. Of ten
public subjects, the five highlights start with **Kingdom of Smyrno** (five
public routes) and **Ferry Landing** (two links via Tidegate). Click **Ash
Hamlet** on the canvas and open **Why?**. Its one public road doesn't make
the shortlist, despite Orrin's private objective. Pin **Talla Reed** instead:
the hamlet is now two links away via Wool Pass. Hiding `connects_to` in
**Filters** changes the drawing, not this evidence.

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
`nth=`. `frame N` also advances the headless clock by 16 ms per frame for
UI timers. Synchronous `wait` settles a frame, not wall time.
`record` and `foreground` need the running driver. Use a bare `.png` name
(ASCII letters, digits, dots, underscores or hyphens). EOF or `quit` exits;
any `ok: false` makes the final status nonzero. No fallback renderer or
placeholder masks a graphics failure.

## Use live Assistant and search

Run `make ui-driver-live` interactively for real inference. It uses the
[owned test runtime](../crates/u-forge-core/examples/with_embedded_lemonade.rs)
and the normal Lemonade cache (typically `~/.cache/u-forge`), not a running
server. The universe and app settings are still temporary. The runtime can load
models and use your accelerators. Use cached chat and Standard embedding
models and allow time for startup. The driver connects to the runner's
server, so Backend Settings calls it **External**. Turn on **Execution
details** there for the actual session route.

Import the Asterion Station handoff for this prompt. Substitute the absolute
path to `defaults/example_data/asterion/manifest.json` below. Continue with
**Open universe** once it appears. Check that the dialog closes before opening
Search with Ctrl+Shift+F:

```text
frame 3
click id:world-import
frame 3
click id:world-import-handoff
frame 3
type /path/to/defaults/example_data/asterion/manifest.json
click id:world-handoff-confirm
frame 3
find id:world-start
click id:world-start
frame 4
find role:dialog
key ctrl-shift-f
frame 3
find label:Meaning
```

Once indexing finishes and **Meaning** is enabled, try:

```text
click label:Meaning
click role:textinput within=search-panel
type air recycler
key enter
frame 4
find label:The Recycler Core within=search-panel
screenshot meaning.png
click id:status-assistant
frame 3
find id:model-selector-btn
find id:send-btn
```

Check that **The Recycler Core** appears. If search is limited during generation, retry
when the turn finishes. When the button reads **Send**, submit a question:

```text
click role:multilinetextinput within=chat-panel
type What does the universe record say about the air recycler on Asterion Station?
key enter
frame 3
find id:send-btn
```

Repeat `frame 3` and `find id:send-btn` while **Stop** is visible. Allow
real time for model loading and replies. When **Send** returns, capture
`screenshot answer.png` and check for a reply, not just a button change.
Use `quit` or EOF to let the runner shut down.

## Check Wayland window decorations

`make test-ui-wayland` **opens a visible window and may take focus**. Use a
private Wayland display when possible. The child receives the absolute socket
from `WAYLAND_DISPLAY` (relative to `XDG_RUNTIME_DIR` if needed). No X11 or
headless fallback. This target checks all three starting choices, opens
Import, goes Back and closes setup. It does not run the interactive commands above.

Compare `setup.png` and `workspace.png`. The images must differ and match
the reported scale: 1200×800 at 150% gives 1800×1200. For client decorations,
check the centered title, controls, unobstructed menu and untiled margins.
For server decorations, look for an unwanted second title bar. The [GPUI
patch](../crates/gpui-patched/README.md) captures the client scene, not desktop
pixels or compositor decorations. Verify native focus, input and IME separately.
