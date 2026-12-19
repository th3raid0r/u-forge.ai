# GPUI 0.3.0: Wayland screenshots

[Issue #374](https://github.com/th3raid0r/u-forge.ai/issues/374) tracks this
local patch. The upstream Wayland window inherits the default
`render_to_image` error. Headless tests use a different window implementation.

These are the crates.io archives from [GPUI 531fd5df](https://github.com/zed-industries/gpui/tree/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9),
minus nested lockfiles. Each retains its Apache license, VCS metadata and
original manifest. Cargo uses the normalized `Cargo.toml` files via the root
`[patch.crates-io]`. Compare with commit `5d6840a9` for the local changes:

- `gpui_platform` forwards `test-support` to the Linux backend.
- `gpui_platform_linux` implements the test-only Wayland window hook and
  enables the image type and renderer support for that feature.
- `gpui_renderer_wgpu` shares offscreen texture creation and padded readback
  with the headless renderer. Native capture uses the existing window's
  device, pipelines, atlas and physical size. It clears to transparent,
  converts BGRA if needed and returns straight-alpha RGBA for PNG.

## Updating or removing

Keep these crates in step with Kit's pinned GPUI. On upgrade, check whether
the upstream Wayland hook and feature forwarding now work without any patch.
If so, remove the three overrides, workspace exclusion and this directory.
Otherwise refresh from the verified crate archives and reapply only the
missing changes. Review the root lockfile and check for one renderer:

```sh
cargo tree --locked -p u-forge --features ui-driver -i gpui_renderer_wgpu
make build
make test-ui-driver
make test-ui-wayland
```

Run the [native check](../../docs/ui-driver.md#check-wayland-window-decorations)
on Wayland with client decorations and at fractional scale. Ordinary builds
must not enable Kit's driver. The native check is opt-in, not a CI requirement.
