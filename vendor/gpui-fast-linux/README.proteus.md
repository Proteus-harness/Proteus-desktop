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

## Closing a Wayland window with a visible popup

`WaylandWindow::drop` tears down its popup host before the parent `xdg_surface`
and before `drop_window` borrows the client. Each popup has to unregister its
own pointer route, which also takes a mutable client borrow. Do not move this
cleanup into `forget_input_surfaces` or skip deregistration on borrow failure.

Native regression check: open a synthetic chat on Wayland, hover the settings
icon until its tooltip appears, then close the window with Alt+F4 without moving
the pointer. Expect exit code 0. With `WAYLAND_DEBUG=client` in the test session,
check that `xdg_popup.destroy` and the popup's `xdg_surface.destroy` precede
`destroy` on the parent `xdg_surface` named in `get_popup`.
