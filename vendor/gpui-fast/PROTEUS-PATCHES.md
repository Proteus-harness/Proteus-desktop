# Text and scroll layer storage

`FontFaceInfo::from_shared_font_data` keeps a shared bitmap font and checks
only the glyphs the text system uses. Scanning every bitmap header would page
in almost all of Noto Color Emoji even for an empty chat. The per-face cache
stores one byte per glyph and shares positive and negative results between
clones. COLR coverage, fallback class and the borrowed-data API stay eager.
`shared_bitmaps_check_only_requested_glyphs_and_match_eager_coverage` compares
the two paths across every glyph in the bundled font.

`ShapedLine` stores one decoration run inline. Plain labels and code gutters
avoid a heap allocation. Highlighted lines grow on demand, preserving every
UTF-8 boundary and style.

Shaped lines reuse glyph tiles across frames. The window consumes the atlas
invalidation flag once before drawing and invalidates both the line and the
individual-glyph caches on tile removal, atlas reset or a scale change.
The line cache keeps raster bounds and sprite sizes for culling; it does not
own GPU textures. Keep `fast::tests::text_shaping` and the window scale-change
checks together when updating the atlas backend.

`GlyphBoundsCache` keeps the same 4096 hash buckets per window, but the
empty table costs 8 KiB of indices. A dense vector grows once per occupied
bucket. Collisions replace the corresponding record and clear its old tile.

The list reports both edges of a moving tile region. A tile outside the new
region has lost its content hash, so the renderer can recycle its texture.
Returning to that coordinate requires fresh pixels.

During scrolling the list replays retained rows when more than half of
the visible tiles need new pixels in this frame. A change outside the
viewport alone leaves the rendering path unchanged. Hover prediction walks
the translated hitboxes in reverse order without building a temporary list.

An opted-in list over a proven opaque backdrop composites only the union of
its retained rows’ clipped drawing bounds, rounded out to device pixels and
intersected with the viewport. This uses the same bounds as the tile hashes,
including transformed glyphs and shadow blur. The viewport for input, the
background proof, the tile budget and replay decisions are unchanged.

`HeadlessAppContext::submit_frame` submits the last GPUI scene to an attached
test renderer without a pixel readback. The chat scrolling example checks
motion, then waits for GPU completion separately from submission.

The layout tree keeps up to 1,536 unclaimed list nodes for a return scroll.
Nodes claimed by the current frame stay outside this limit. The limit counts
individual layout nodes, so it also covers rows with many child elements.

# Idle layout storage

Removing nodes does not release Taffy’s backing arrays. After a peak of at
least 2,048 nodes, a window using at most a quarter of that peak for three
seconds can start a fresh tree. Count transient nodes as well as retained
claims. Input cancels the wait. Rebuild only at the start of an existing
frame, after a gap of at least 150 ms. Skip view and layer replay for that
frame: node IDs from the old tree no longer identify the same layouts.
Element state and cumulative layout counters survive the rebuild.

The shared element arena keeps its first chunk. Additional chunks unused
for five seconds can be released after an outermost clear, never while a
nested draw still holds elements. Neither policy schedules redraws or timers.
Run the `idle_` tests and compare closing and reopening large chats, including
retained text, hitboxes and the draft in the remaining tab.

# Aligning a short suffix

`ListState::set_align_short_content_to_end` lets a top-aligned list place
fully measured short content at the bottom. The inset is computed during
prepaint and shared by paint and both item-bounds queries. It is not a row,
scroll offset or part of the document height. Desktop enables it for a
partial transcript while fetching adjacent history. The regression
`short_content_inset_moves_paint_and_bounds_but_not_scroll_state` covers
padding, toggling and growing past the viewport in a single splice.

# Anchoring upward scroll steps

`ListState::scroll_by_anchored` preserves the previous reading position
when a scroll crosses into rows that can change height offscreen. A
top-aligned list uses native backfill to measure the incoming rows from
the bottom up. Programmatic seeks replace the anchor, and splices keep it
on the same surviving row. The regular `scroll_by` API is unchanged.

# Reusing offscreen rows within a single prepaint

When extending a layer, the variable-height list charges missing and
invalidated rows to its existing overscan budget, not just rows outside
the old index range. Visible rows take priority. A burst of updates to a
shared model must neither repaint multiple screens in one frame nor leave
stale rows in the layer. `a_burst_of_row_model_changes_spends_the_visible_budget_first`
compares the first frame and subsequent scrolling with layers disabled.

The variable-height list can measure a new row just beyond the viewport
and then ask its layer to paint that same row. It now keeps up to 32 of
those elements until the layer finishes planning this frame. The layer
can use an element only while it is still offscreen and its ready height
agrees with the plan. Retrying layout discards the previous pass. Rows
entering the viewport still get their fresh native measurements.

`fast::tests::layers_lists::list::newly_measured_list_overdraw_rows_share_one_layout_per_frame`
counts row construction in both directions and compares the resulting
geometry with an ordinary list drawn without layers.

# Fractional list positioning

`ListState::scroll_to_fraction` resolves a pending proportional anchor on the
first ready layout of the target row, including retained rows. Desktop uses
this for scrollbar seeks into unmeasured messages. Its history scrollbar
still waits for complete measurements before recording a global height.
Desktop's scrollbar tests check the first frame of a long message after
eviction and the final settled position.

# Local layout API

`GridTemplate::fractional(count, factor)` represents fractional flexible tracks
in the existing grid API. Ordinary grid helpers still use `1fr`; conversion to
Taffy and the fast-layout fingerprint include the fraction. A changed fraction
therefore invalidates layout rather than reusing a stale track size.

Desktop uses this for disclosure height: the child stays in the current layout
tree, so wrapping, nested disclosures and reversal share the same geometry.
Regressions live in Desktop's `ui::motion::reveal::layout_tests` and exercise
actual Taffy layout and hidden hitboxes.

# Running GPUI tests

From the Desktop directory, run `python3 scripts/test_vendor.py gpui-fast --full`.
The measurement and font fixtures use the current element and glyph APIs.
The JPEG test builds a small orientation fixture in memory because the
published package omits the examples directory.

# Measurement history after invalidation

A failed replay now forgets the measured leaf's old `MeasureLog` when it marks
the Taffy node dirty. The new layout repopulates the log under current inputs.
Previously stale widths and typography sizes survived that invalidation and
were revisited over several frames. With four historical widths this could
also defeat InlineFlow's three-width cache on unchanged redraws. The capacities
and the successful replay/settlement paths are unchanged.

`fast::tests::measure_replay` exercises the actual measured-layout API with
four widths, typography/source changes, unchanged replay, exact fresh geometry,
and oversized history recovery. Native Cosmic A/B diagnostics are kept in the
performance audit; native shaping counts are not display FPS.

# Retained text after font installation

`TextSystem::font_database_generation()` exposes the successful-install revision
of one text system. Carried text inputs and the measured `TextLayout` now record
this revision. A retained node cannot adopt a previous font revision, and a
caller-retained `StyledText` cannot answer replay from its old cached size.
This leaves unchanged text's adoption and the existing line-cache policy intact.

`fast::tests::font_installation` changes glyph advances behind an unchanged family
name and compares carried/fresh elements, including an already measured
`StyledText`. The native audit additionally checks actual fallback-to-installed
font files against a fresh application. Installation does not itself request a
window redraw; the new geometry is resolved when the text next lays out.

# Opt-in carried measurements

`Window::request_carried_measured_layout` and `MeasuredLayoutAdoption` expose
the existing text-measurement contract to custom default-style leaves. A caller
must prove that all geometry inputs still match, copy the last measurement to
the current element, and redirect the retained closure's output if it keeps the
node. Width-specific paint data must be restored when a parent returns cached
geometry at another width without measuring the leaf. Ordinary measured
callbacks keep their existing replay policy. No cache capacity is increased.

Base's object-free InlineFlow is the first external caller. Its integration
tests exercise actual Taffy retention, width revisits, current paint ownership,
resource/typography changes, and native-object fallback. This API does not make
arbitrary measurement callbacks side-effect-free or safe to retain.

# Retained dependencies while scrolling

An unnested recording shares the same sorted reads for the whole subtree
and the view itself. Replayed reads still belong to the nested subtree.
Replay copies the existing slice into the log without a temporary vector.
When a splice adds dependencies, pruning checks all entity IDs under one
read lock; a leased entity still counts as live.

Nested recordings share one stack of log ranges. Closing a child replaces
its ranges with its own span, so the parent still distinguishes its own
reads from those of children and replayed views. Original log positions
must remain valid for lists and retries.

For long entity logs a strictly sorted suffix can supply the complete set
if every earlier ID, including its generation, is present. Otherwise use
sort and dedup. The global-read scratch buffer filters repeated `TypeId`s
by exact equality before sorting; collisions in the 64 hints are harmless.
Tests in `fast::tests::dependencies` cover both paths and nested invalidation.

`merge_sorted` checks only the possible superset. It compares equal-length
sets directly, scans dense subsets in order and keeps binary search for
sparse reads. `fast::tests::dependencies` checks the union and allocation
identity, invalidation through replay and pruning across a lease.

# Fast 0.1.24 input and text paths

A plain click no longer requests a redraw for a hover listener alone. The
release handler resynchronizes hover. A tooltip or active style can still
invalidate the affected view and its retained ancestors. Glyphs outside a
text fade use Fast's layer path; a fade still clips its own atlas sprites.

Page wheel events retain their units through Desktop's speed adjustment.
The receiving widget resolves the distance against its own viewport.

# Element state across frames

Layout, prepaint and paint record `Rc` handles to the same `(GlobalElementId,
TypeId)` key on the UI thread. This costs one allocation for a new key, but
replaying a retained subtree no longer copies both fields or increments the
atomic path count for each access. If the path was rebuilt, keep its new
allocation after matching by value so later comparisons can use pointer equality.

One table moves to the next frame. Direct writes mark their entries immediately;
replayed reads count only if they remain in the access log at frame end. This
preserves `Window::transact` retries: rolling back prepaint truncates the log
without reverting a state written by the element itself. The final sweep drops
unused states and resets the marks. The log keeps duplicates and their order
because retained layout and paint ranges refer to its original indices.

# Style resolution and press state

`Interactivity` applies the usual refinements in place. No style is cached
between layout, prepaint and paint: a new hitbox can change the hover result.
Reading a style no longer creates a shared press flag. Event handlers allocate
it when needed; until then a stateful element reports `Some(false)` after
prepaint. `Canvas` lends its style to layout and keeps the original for paint.

# Layout recording

Finishing a nested recording lends the claimed key slice to the caller before
clearing the outermost log. Only a failed splice needs a rollback copy. A
retained prepaint keeps its keys in a single shared slice, which a later
splice can reuse only if the key sequence, including duplicates, still matches.

# One-off line measurements

`WindowTextSystem::layout_line_for_measurement` shapes an unforced line using
the same font runs and platform shaper as `layout_line`, including the usual
shaping counters. It returns an owned layout without inserting it into the
frame, replay or recent-shapes caches. Use it when a caller already caches
scalar results for many different substrings, not for drawing or repeated
queries for the same layout.

`WindowTextSystem::line_width_probe` lets a backend reuse work within a batch
of plain single-font measurements. Resolve the face lazily and fall back to
normal measurement if the font database generation changes or the backend
declines a query. The default platform implementation always declines. Only
the backend knows which text boundaries are safe to measure independently.

## Owned raster uploads (DOT 1035)

`AtlasState` forwards raster ownership via `AtlasBackend::insert_cow`. The
provided implementation delegates to `insert`, so existing backends still
accept borrowed slices. Keep this hook paired with the WGPU override.

The foreground painter can skip a vertically clipped line if every run misses
using the same `GlyphReach` as its individual glyphs. Keep the conservative
path for transforms, displaced glyphs and decorations, including underline
callbacks. See `clipped_line_keeps_offset_glyphs_emoji_and_underline_callbacks`.
