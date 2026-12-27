# Proteus downstream component patches

This directory contains `gpui-component` 1.1.0 from the crates.io registry,
with downstream appearance and correctness patches. See `PROTEUS-PATCHES.md`
for the current audit dispositions and verification limits. `Cargo.toml`
selects the current backend and assets, and `Cargo.toml.orig` records the
upstream workspace manifest. The original Apache-2.0 license is `LICENSE.upstream`.
`LICENSE-APACHE` links to the repository's Apache-2.0 license.

Registry source: `gpui-component` 1.1.0, crates.io archive
`gpui-component-1.1.0.crate`, SHA-256
`fc086c257e6fe82d2b71bcd895ed95fe45439878b3bc4978ed1f5498188c7920`.

The original appearance patch makes the menu's existing `popover_style` decoration optional;
it defaults to enabled, so existing menus and submenus retain their native
appearance. It does not change menu layout or interactions.
The later state-role patch uses `list.hover.background` for both the pointer
highlight and keyboard cursor, matching the client's picker rows. It preserves
the renderable token (including gradients) and keeps a committed option's
selection separate from that cursor.
The GPUI Fast backend is selected through the upstream `gpui-fast` feature.

The compatibility `TextView` keeps the optional component style in a `Box`.
A view using the theme no longer moves four unused `StyleRefinement`s through
its builders. Layout borrows the box and clones only the style value, not the
box. The size check in `text/compat.rs` covers the combined component and
Base view, not the public style type.
