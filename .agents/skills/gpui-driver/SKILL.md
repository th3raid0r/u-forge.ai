---
name: gpui-driver
description: Reproduce desktop UI bugs without opening a window. Check clicks, layout, and Assistant replies using screenshots.
---

# Check the desktop without opening a window

> /skill:gpui-driver Is the Saved button cut off at 800 × 700?

Run the closest check from the repository root. Make builds the
[UI driver](../../../docs/ui-driver.md) as needed. It runs the real app with
a temporary profile and can access local files, so use made-up data only.

| Question | Run | What you should see |
| --- | --- | --- |
| Does Saved fit? | `make test-ui-driver` | The disabled button is fully visible in both `settings.png` and `narrow.png`. |
| Does the canvas explain a shared clue? | `make test-ui-viewpoint` | Only the recipient gets the highlighted tip. See [Viewpoint](../../../docs/ui-driver.md#viewpoint). |
| Does a local portrait reset? | `make test-ui-avatar` | The gold diamond returns to a silhouette in Details and on the canvas. |
| Does a saved reply wrap when I resize Assistant? | `make test-ui-saved-chat` | In `encounter-narrow.png` the owl paragraph wraps. In `encounter-wide.png` it uses fewer lines. Neither view cuts off text. |
| Does new text move my selection or scroll position? | `make test-ui-streaming-chat` | Compare the `selection` and `reader` before/after pairs. The highlight and lines stay put. Use the driver assertions to confirm that new text arrived offscreen. |

Open the images in the folder printed after `UI driver artifacts:`.
Use what you see to decide whether the layout passes at each tested size.
The images are twice the window size, so 800 × 700 appears as 1600 × 1400.

## “Does clicking Search turn it on?”

For a [single interaction](../../../docs/ui-driver.md#drive-it-yourself), close
setup, find `id:status-search`, click it once, then find it again. Allow two
frames to redraw after each click. Expect `checked` to change from `false`
to `true`. If nothing matches, use `find role:button` to see what’s on screen.

For [window decorations](../../../docs/ui-driver.md#check-wayland-window-decorations),
use `make test-ui-wayland` only when a visible window is intended, preferably
on a private Wayland display. Inspect `workspace.png` for the title, controls
and menu. This check uses the display's scale, not the headless 2× scale.
Server decorations are outside the captured client area.

Report the verdict, tested size, steps and observed behavior. For example,
“At 800 × 700, Saved is fully visible and disabled.” For questions about
native keyboard focus or compositor scaling, check those on a real desktop.

Keep raw runs outside Git. Share paths for review and clean up unused frames.
For requested documentation, commit only selected synthetic screenshots that
illustrate a specific step. Check for personal data and link each image.
