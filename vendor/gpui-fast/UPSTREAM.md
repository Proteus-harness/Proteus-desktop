# Source and local changes

Vendored from the unchanged crates.io `gpui-fast` 0.1.24 package.
Package SHA256: `f7124dfc2d1ac20f672de5723b8bbe9d13e25e7c099854c80f9e8f9a86324c69`. The original Apache-2.0
license is retained in LICENSE. Cargo resolves this fork through the root
`[patch.crates-io]`; the Cargo registry copy is never modified.

Local changes add explicit opt-in window-owned typed globals. Existing
unregistered application globals keep their behavior. Values are selected
using GPUI's window execution stack, never keyboard focus and never by
swapping application-global theme values. Initial/direct draw, nested window
updates, motion preference and closed-window cleanup use the same ownership.

The framework's global dependency stamps still invalidate conservatively by
type; this change makes no claim to reduce redraw work. Retained subtrees
remain owned by their original Window. Windowless model/entity callbacks must
use their known WindowHandle to update a visual owner.

Modified original files:

- `src/app.rs`: global accessor/lease routing and native window lifetime.
- `src/window.rs`: initial and direct drawing uses its exact window context.
- `src/app/async_context.rs`: the generic asynchronous window read preserves
  its owner, just like the inherent window-specific methods.
- `src/app/test_app.rs`: immutable test-window reads use the real window path.
- `src/fast/dependencies.rs`: presence insertion checks the selected map.

The published archive omits several test-only inputs. The JPEG size-limit
case encodes its 16×32 fixture in memory. The executor trait assertions use
`static_assertions` as a dev-dependency. The font tests reuse the identical
COLRv0 fixture from `../gpui-fast-wgpu/test-assets` and include
`test_fonts/GpuiTestColorV1.ttf` (SHA-256
`a6b498c4e6a13b741c877769bbc07d5819174d11c97546c43c9191fb2948558b`).
This synthetic COLRv1 test font comes from the [0.1.24 source tree](https://github.com/longbridge/gpui-fast/tree/b1e7ad51e41173c6a7919c71bf0c7179395629e1/crates/gpui/test_fonts)
under the same Apache-2.0 license. It is not included in the application.
