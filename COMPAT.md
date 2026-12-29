# Platform and hardware

The v0.2.0 beta AppImage targets **x86_64 GNU/Linux**, built on Ubuntu 26.04.
Arch Linux and CachyOS are development platforms. Use a current graphics
stack. GNOME Wayland and a server-decorated Linux session have been tested;
GNOME X11 is outside the supported set. Other [source-build targets](BUILD.md)
aren't part of the packaged release promise.

Universe editing, navigation, import/export and keyword search need no inference
hardware or server. [Lemonade capabilities](docs/manual-routing-policy.md)
depend on the serving machine, installed engines and downloaded models.

- The v0.1.1 tuning baseline was a Ryzen 9 5950X, 32 GB RAM and a GeForce
  RTX 3080 Ti with 12 GB VRAM. This isn't a minimum. Size models to fit each
  pool separately.
- For an all-in-one system, a high-memory Ryzen AI Max (Strix Halo) is a
  good fit for several resident models. Its CPU, integrated GPU and NPU
  **share** memory; don't add their advertised capacities. This recommendation
  doesn't validate future systems such as Gorgon Halo.

If the system starts paging, reduce chat model or context size and disable
optional HQ embeddings. [Fit estimates](docs/logical-catalog.md#capacity)
aren't measurements of available memory or concurrent performance.
