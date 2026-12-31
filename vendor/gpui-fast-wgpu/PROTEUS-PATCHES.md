# Local WGPU audit corrections (2026-11-07)

Solid/wavy underline alpha applies coverage once, avoiding alpha-squared
transparency. Unit-test fonts are vendored under test-assets with per-file
licenses and source hashes (SOURCES.json); these are test inputs, not a new
application font preference. Rounded clipping fixtures are copied
from the exact Cargo dependency gpui-fast 0.1.22 src/fast/rounded_clip_fixtures.rs
(Apache-2.0). Include paths are local and gpui TestAppContext helpers are
consistently gated behind test-support. GPU visual/latency claims require an
actual executed GPU test, distinct from shader validation or compilation.

## Emoji presentation (2026-11-11)

The WGPU text system passes `fontdb::Source::Binary` fonts to GPUI's shared
font-data constructor so unused bitmap glyphs stay on disk. File-backed
system fonts keep the normal borrowed lookup. Rasterization and fallback
selection are unchanged.

A supported Noto Color Emoji bitmap face is now selected for complete Unicode
emoji-presentation graphemes, even when the primary UI font has monochrome
coverage. Default text symbols remain text unless VS16 requests emoji; VS15
retains text presentation, and ordinary digits are not keycaps. Joined emoji,
modifiers and flags remain within their grapheme shaping spans. Missing faces
or unsupported bases retain the ordinary fallback path. The face lookup is
cached and invalidated by font registration; no system font scan occurs per row.

The direct unicode-properties dependency reuses the existing locked 0.1.3
Unicode emoji tables. A synthetic cmap on the existing licensed outline fixture
regresses primary-font competition, selector semantics, and actual RGB bitmap
output without requiring host fonts or new binary fixtures. Public GPUI ABI,
text contents, rasterization, and atlas contracts are unchanged.

## Scroll tile reuse

Dirty tiles that leave the viewport return their textures to the existing
pool. An incoming tile can claim a matching texture before budget accounting.
The renderer repaints it before use. Clean tiles and visible dirty tiles keep
their original textures. The GPU regression scrolls three colored tiles in
both directions with space for two and checks the resulting pixels.

On Linux with Vulkan, shared device allocations start at 8 MiB and grow to
16 MiB, except on discrete NVIDIA adapters where they start at 2 MiB and
grow to 4 MiB. Large textures may receive dedicated allocations. The scroll
cache budget and maximum texture dimensions are unchanged.

On a GTX 1050 (580.196.07, Wayland, 1280×720, warm shader cache), the
A/B/B/A trial reported 46 → 34 MiB at rest and 62 → 50 MiB after scrolling
a synthetic 576-row chat in both directions (`nvidia-smi`, per process).
These are **VRAM**, not host RAM or a guarantee on other drivers.

## Owned raster uploads (DOT 1035)

The upload queue reuses tight owned buffers from GPUI's `insert_cow` and
swizzles RGBA targets in place. Borrowed buffers and vectors with spare
capacity are copied to exact-sized storage before being queued.

## Headless scrolling measurements

`WgpuHeadlessRenderer::context` exposes the adapter and device behind the
actual headless target. The Linux `chat_scrolling --fps` example identifies
the adapter and polls this device at packet boundaries. It does not change
the swapchain, pacing or presentation of native windows.

## Frame recording: dynamic clipping and text uniforms

`fast/frame.rs` binds the clip group on the first draw step of each pass
and whenever its dynamic offset changes. The group itself is fixed for the
pass. Offset zero is an explicit transition back to unmasked drawing, not
an instruction to keep the previous mask. `wgpu-core` 31.0.1 only skips
redundant bindings **without** dynamic offsets. Verify both storage and
texture transports with `rounded_overflow`, including nested clips and
`rounded_overflow_inside_scroll_tiles_matches_direct_pixels`.

`WgpuResources` remembers the exact gamma uniform bytes for its globals
buffer. The first frame, changes to the subpixel order, and recovery on a
new device still upload the values before drawing. Unchanged frames omit
that queue write. This reduces command recording, not the number of draws.

The fast recorder passes `FrameQueries` through to each render pass. With
`bench-support`, a frame includes the main pass and only the tiles rasterized
on that frame. A cached tile is not a second GPU draw. No new submit, wait
or mapping is needed in the recording path. These timestamps measure work
inside the passes, not compositor presentation or input latency. Check
`frame_queries_cover_each_rasterized_tile_and_the_main_pass` and, on hardware
supporting timestamps, `headless_renderer_measures_each_rendered_frame_on_the_gpu`.
