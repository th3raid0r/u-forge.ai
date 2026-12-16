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
| Does a saved reply wrap when I resize Assistant? | `make test-ui-saved-chat` | In `encounter-narrow.png` the owl paragraph wraps. In `encounter-wide.png` it uses fewer lines. Neither view cuts off text. |
| Does new text move my selection or scroll position? | `make test-ui-streaming-chat` | Compare the `selection` and `reader` before/after pairs. The highlight and lines stay put. Check the test result too: a screenshot alone can’t prove text arrived offscreen. |

Open the images in the folder printed after `UI driver artifacts:`.
The images are twice the window size, so 800 × 700 appears as 1600 × 1400.

## “Does clicking Search turn it on?”

For a [single interaction](../../../docs/ui-driver.md#drive-it-yourself), close
setup, find `id:status-search`, click it once, then find it again. Allow two
frames to redraw after each click. Expect `checked` to change from `false`
to `true`. If nothing matches, use `find role:button` to see what’s on screen.

Report the shortest steps, expected and actual behavior, and screenshot paths.
Keep screenshots out of Git and delete them after review. Flag checks that
need a real desktop, such as keyboard focus or display scaling.
