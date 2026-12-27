# GPUI Fast Linux

Sources and Apache-2.0 license from the `gpui-fast-linux` 0.1.24 crate.
The published crate has SHA-256 `6cc51a31e5e6ced7a24010af692016d99c3748c5aaa00873e6f9179dd94e24ec`.
Upstream repository is [longbridge/gpui-fast](https://github.com/longbridge/gpui-fast).

When synchronous input makes an active, visible Wayland window dirty, wait
one refresh interval for the pending frame callback. If the callback is late,
give that same callback one extra opportunity to submit an updated frame.
Normal callbacks still pace animations and idle windows.

X11 and Wayland count repeated clicks using native button timestamps, not
wall time at dispatch after a slow frame. X11 also preserves consecutive key
releases before considering a release/press pair for repeat suppression.
