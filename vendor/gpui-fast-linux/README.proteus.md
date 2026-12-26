# GPUI Fast Linux

Sources and Apache-2.0 license from the `gpui-fast-linux` 0.1.22 crate.
The published crate has SHA-256 `bdf78290e51db6ea03940888af6cca2e1c0075a32637a369d9a43cfd2c486100`.
Upstream repository is [longbridge/gpui-fast](https://github.com/longbridge/gpui-fast).

When synchronous input makes an active, visible Wayland window dirty, wait
one refresh interval for the pending frame callback. If the callback is late,
give that same callback one extra opportunity to submit an updated frame.
Normal callbacks still pace animations and idle windows.

X11 and Wayland count repeated clicks using native button timestamps, not
wall time at dispatch after a slow frame. X11 also preserves consecutive key
releases before considering a release/press pair for repeat suppression.
