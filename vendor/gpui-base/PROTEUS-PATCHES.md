# Local gpui-base patch

An editor layout shares the shaped space and tab markers across its lines.
Each line keeps its own marker positions. With whitespace hidden each line
needs only an empty optional pointer for those glyphs.
Line shaping borrows contiguous rope slices and copies each visible fragment
directly into its shared display string.

Only enabled inline tokens with hover listeners track the pointer. A delayed
exit from a disabled token could otherwise cancel the hover of the newly
enabled token at the same position.

Literal HTML text can preserve whitespace through `white-space: pre-wrap`.
This lets the plain-message contributor add URL links without interpreting
the remaining user text as Markdown. Rich text inherits its surrounding body
font for prose marks; explicit code keeps the configured monospace family.
Focused regressions cover literal source fidelity, body-font changes and
recorded link-open actions without launching a browser.

Source: crates.io `gpui-base` 1.1.0, upstream https://github.com/longbridge/gpui-kit.
Archive SHA-256: `3de2f30a2c48143ede7656e7aab45684e39734f2f9eb087f4df2c71ac520c594`.
The upstream source and manifest are retained under Apache-2.0.

Image-only text paragraphs honor both authored width and height, matching
inline images and Zed's Markdown image layout.

Tooltip requests can align to the start of their anchor while retaining the
shared side flipping and viewport clamping. The default remains centered.

The shared input engine rebinds window focus, blur and activation listeners when
an existing Input/Textarea/Editor entity moves to another native window. Its
text, selections, undo manager and language state remain in the same entity.
Window deactivation stops cursor timers; activation resumes only a focused field.
The render path checks the window identity once, without subscriptions or
notifications while it is unchanged. `rehost` also permits explicit rebinding
before focusing the moved field.

Selectable HTML can register format-independent atomic inline nodes by an
attribute via `MarkdownExtensions::html_inline` and `inline_renderer`. The HTML
parser collects plain fallback only for a matching attribute and keeps custom
objects through inherited marks, lists and table cells. The existing inline
flow handles baseline, wrapping, accessibility and selection; it knows no
content languages or extension packages. Changing parser configuration also
invalidates HTML; renderer-only updates retain the parsed tree and selection.
Proteus uses this for retained content slots rendered by language providers.

Each deferred inline measurement captures its own immutable layout key. HTML
tables scope their surface, rows, cells and intrinsic probes separately, so
spanless cells cannot substitute another cell's items or one-shot element.
The existing bounded width cache remains shared only for compatible inputs;
repeated width probes of the same request reuse its key by Rc identity.

Chat content opts into selection across rich-text table cells. Embedded code
previews join adjacent prose in paint order and copy the selected source range
using their native text layout.

Spanless HTML paragraphs use their retained paragraph-state identity for native
element IDs. Separate paragraphs therefore retain separate text fragments,
including surrounding text before and after atomic content; Markdown source
span IDs remain unchanged.

Native inline objects compensate for nearest-device-pixel layout rounding:
a baseline that exceeds the measured height by at most half a device pixel
is clamped to that height. Larger overshoots, negative or non-finite baselines
still use the existing literal-text fallback.


## Audit corrections, 2026-11-07

Dock drag completion emits LayoutChanged. RopeLines exhausted length stays
zero. AutoGrow min/max remain valid across constructors and rows setters.
Native character lookup applies per-line scroll/gutter geometry. LSP positions
use UTF-16, edit batches resolve original coordinates and apply in reverse,
and inline completions honor replacement ranges. Fold candidate replacement
updates retained ranges and invalidates the projection. Resizable panels track
initial measurement separately from the valid 100px minimum; Both scrollbars
reserve a corner only when both axes actually overflow. Root keyboard Copy
preserves selected whitespace. Slider accessibility retains range variants and
emits semantic user changes; pointer snapping is relative to min and clamped.
Default-open popovers run focus/dismiss lifecycle. Initially absent Presence
stays absent; reduced keyframes preserve final playback direction. Area cache
includes missing endpoint inputs and plot text honors explicit font weight.
Application reachability differs per API; source-only findings are not claims
of reproduced Desktop failures. See focused audit regression tests in sources.


Rich-text corrections: decoded HTML attributes are serialized with correct
escaping; ordered HTML lists retain start. Source Markdown overlap is segmented
into disjoint combined mark runs. Inline backtick spans use inline source mapping.
Reference definitions are retained and trigger full reparsing only for documents
with that global dependency, including incremental forward/backward definitions.
Table width cache includes explicit inline-code style metrics. Virtual-list
geometry invalidates on axis/gap changes and horizontal inferred height uses the
height constraint. Keyboard tree movement skips disabled items and expansion
checks disability. HoverPopoverState exposes an epoch for same-range replacements.

Verification boundary: standalone vendor test compilation is possible through
an isolated manifest with upstream dev dependencies. The broad baseline suite
has existing failures; it is not reported as a green application release gate.
Focused regressions and default Desktop checking are reported separately.

Plain SelectableText retains a window refresh subscription for its selection
handle, including explicit shared handles. Drag updates invalidate cached text
before mouse release; replacing or removing the element drops its listener.
Its painted text hitbox declares the I-beam cursor, as the rich-text path does,
without making retained paragraphs depend on every pointer movement.


InlineFlow width queries retain the native first-qualifying-glyph semantics for
reordered and duplicate cluster indices. A whole-span width is cached once;
partial queries lazily build an index of prefix-maximum glyph byte indices,
so wrapping a long span no longer rescans all preceding glyphs for every row.
The index is temporary during hard-line wrapping, and single-line spans do
not allocate it. Differential coverage compares all short cluster orders with
`LineLayout::x_for_index`; native wrapping and layout-cache behavior remain
covered by the existing InlineFlow tests.

Editor visual-line, inline-token, and placeholder shaping now retain a cursor
into the current styled runs. Successive byte ranges advance through their
skipped prefix once instead of walking from run zero for every line; backward
queries restart safely. Visible-only byte offsets, newline/token gaps and
individual run styles are preserved. The cursor needs no auxiliary index or
per-frame allocation beyond the existing clipped run vectors.

Paragraph construction appends already disjoint child highlights without
sorting the full accumulated prefix again. Empty children leave it intact;
overlapping, nested or reordered marks use the original full sweep to preserve
style precedence even at equal endpoints. This covers both cached plain text
construction and inline-flow/table paths. A differential regression compares
the fast path and fallback against the original highlight sweep.

Full input replacements reset the syntax provider before applying their edit.
That edit already updates the fresh provider, whose result now survives the
next render; previously it was discarded and parsed again. Explicit language
and factory resets keep their behavior, as do selection, undo and LSP resets.

InlineFlow derives font-size segments once per layout from its captured
typography and combined highlights. Hard-line wrapping and final visual rows
reuse those segments, seeking to intersecting ranges instead of rebuilding
the same full-item list per row. The prepared vectors live only for the layout;
existing width-cache keys and font/code boundary behavior are unchanged.

Retained inline layouts sweep dead weak entries only when an InlineState drop
advances the observed generation. The previous 4096-entry trigger rescanned
every live layout at every hand-over once a document crossed that size; it
was not an eviction cap. The existing per-thread generations and background
drop notifications still release dead entries, including closed documents
that never draw again. A regression holds more than 4096 actual live states,
checks that steady-state sweeps inspect nothing, and checks cleanup after a drop.

## Optional audit experiment: forward wrap-fragment cursor

InlineFlow wrapping owns one forward cursor over the existing fragment vector
for each hard line. Advancing to the next soft line consumes the old prefix
once, trims the first borrowed text slice and returns the remaining slice.
This removes the former per-soft-line suffix vector allocation and descriptor
copy. The original text bytes were already borrowed; the change does not avoid
UTF-8 copies that the old helper never performed. Overflow retries keep the
same suffix, and zero-length fragments, whole inline elements, byte boundaries,
wrapping budgets and layout-cache inputs preserve the previous behavior.

The cursor itself only removes this suffix-vector work. The follow-up below
addresses the separate item, highlight/link and shaped-span scans. Ordinary
text can use a different layout path; compatible warmed flow layouts can
reuse their existing three-width cache. The rule that object flows cannot
reuse a newly captured layout key is unchanged.

Three differential tests compare the cursor with the exact previous helper,
including actual GPUI line wrapping, Unicode, empty fragments, whole fixed
elements and repeated starts. All 16 existing InlineFlow tests also pass.
A separate public TextView comparison with the actual Cosmic text system
preserves 15 corpus/width/font results and 45 native mouse-selection results.
That comparison checks source ranges, copied/rendered text, outer bounds and
warm shaping stability; it is not an oracle for every internal glyph position
or GPU pixel. This remains an optional experiment pending a native-window
check on target hardware. These checks establish no application FPS gain or
physical presentation latency.

## Follow-up: seek inline metadata and bound remaining-line fit checks

InlineFlow prepares item offsets and validates highlight/link ordering once
per measured layout. Hard-line wrapping, shaping and final placement seek
intersecting items; text segments slice only intersecting marks. Unordered,
overlapping or malformed mark ranges retain the original full scan, including
its precedence. Empty items and exact byte endpoints keep their behavior.

Shaped-span width queries also seek intersecting spans, while keeping the
original left-to-right f32 additions and native glyph positions. The check
whether the remaining hard line fits stops once its accumulated width exceeds
the budget, provided all subsequent whole-span contributions are known to be
finite and nonnegative. The first partial span is evaluated before that
decision. Negative/nonfinite widths, unordered ranges, partial final spans and
nonfinite/negative budgets retain the full check. No prefix-width subtraction
or reassociation changes wrap thresholds. Zero-width spans can still make a
remaining-line check long; this is not a viewport or cold-layout time bound.

The body strut's text runs and shaped space are computed once per flow layout
instead of once per visual line. Selection ownership, code padding, link
ranges, fragment identities and the existing three-width cache are unchanged.
The prepared metadata is temporary; it is not another retained document cache.

Regression tests compare clipping/order against the original range scan and
widths bit-for-bit against native `LineLayout::x_for_index` plus the original
sum. They cover unordered/overlapping and empty ranges, UTF-8 item offsets,
reordered/repeated glyph clusters, negative advances and f32 thresholds. A
fixed-width stress test bounds span visits for 8,192 one-span visual lines;
those are metadata operations, not application FPS or native font timings.
## Follow-up: selection and clipped row geometry

Partial inline selection and copy project UTF-8 characters through a native
position cursor. It advances hard lines and wrap rows in source-query order,
keeps native inclusive wrap endpoints and float operation order, and rewinds
for a backward query. Unwrapped fragments walk their existing glyphs directly;
wrapped paragraphs use the shared exact first-qualifying-glyph index, including
reordered and repeated clusters. This removes repeated full glyph/row scans
without changing the document's source selection or retained fragment identity.
The same index serves visible row bounds; clipped rows do not request widths,
and the output vector allocates for emitted rows instead of the whole paragraph.
Regression oracles retain the old native per-character/per-row calls and cover
UTF-8 projection, reverse endpoints, hard breaks, wrap edges, and fractional
origins. This is not viewport virtualization: cold shaping and full flow layout
are still synchronous, and a partial selection still visits its source chars.

Range-highlight and reveal geometry assign the end of a repeated native glyph
cluster in one backwards pass after the existing stable source-index sort.
Every glyph still ends at the next distinct source index, or the hard line's
end. Long combining clusters no longer search the same suffix per glyph;
glyph order, horizontal extents, visual row identity, and shaping are unchanged.

## Follow-up: carry unchanged flow measurements

On `gpui-fast`, flows without native objects use the existing carried measured
leaf contract. Adoption requires the same per-element frame-state owner and
complete geometry inputs: text, links/highlights, resolved image dimensions,
typography/rem size, scale factor, and font-database generation. The last
immutable layout is copied into the current element's sink; the retained
closure is redirected to that sink. Aliases keep independent outputs. A
width revisit answered from Taffy's cache restores paint data at the placed
width using the same measurement helper and bounded six-width cache.
Flows with images adopt the geometry but rebind the current callback, so a
same-size source replacement does not retain the old image or custom loader.

This prevents unchanged frames from replaying every historical width and
continually evicting each other from the smaller flow cache. Native inline
objects keep the ordinary callback path: their frame-local elements must be
created and consumed in the current frame. Intrinsic image sizes are measured
before adoption, so a newly loaded image invalidates the layout. The non-fast
GPUI configuration keeps the ordinary measurement API.

A list can retain the measurement callback for a paragraph that has left the
window's element-state table. The callback holds a weak link to the flow's
width cache. The element state and live layout requests own that cache, not
an old Taffy node. A late size probe still uses its captured text and style;
it cannot fill a replacement paragraph's cache. The last output slot remains
separate, so adopting a live measurement and painting aliases still work.

The `carried_tests` module compares actual flow fragments, UTF-8 ranges,
selection boxes and native-object painting against fresh windows. It exercises
four widths and resize-back, distinct documents and alias paths, font/source/
typography/scale changes, short/hard-break/nowrap/empty flows, and pending-to-
loaded image geometry. Its work counter counts full flow layouts, not FPS.
The separate native audit checks public TextView source, selection and copy
and actual Cosmic fallback-to-installed font metrics. Cold layout of a new
document or a changed width remains synchronous.

Button stores a semantic override only for each configured state. Repeated
calls refine the same layer; the instance → selected → disabled order stays
unchanged. Rows using only instance styles have no semantic allocation.

`TextViewStyle` shares its six block refinements across theme and inline
style clones. The first override on a shared bundle detaches it via
`Arc::make_mut`. Independently constructed bundles still compare by value.
`TextView` keeps explicit inline-code, marker and blockquote refinements
behind `Rc` on the UI thread so layout clones can reuse them. Unset overrides
require no allocation. Keep the clone-isolation and value-equality test in
`text/style.rs` when rebasing.

## Capped auto-grow textareas

Flex layout can probe a zero-width field before assigning its actual width.
Once hard lines alone fill the row cap, the height no longer depends on the
probe. With negative text space plain soft-wrapped text that already fills
the cap cannot get shorter either. These measurements leave the wrap map
alone. Prepaint checks the map against the actual width, even if the field
has not moved since the last frame. Test `capped_auto_grow_keeps_the_real_wrap_map_across_flex_probes`
together with first-frame height, resizing and scroll at fractional scale.

When wrapping plain text on Fast, the short-lived measuring text system
uses `layout_line_for_measurement`. Widths already have a bounded cache;
keeping each shaped prefix too made peak memory scale with all those glyphs.
Styled probes, inline objects and the non-Fast backend retain their normal
layout paths. Compare the **peak during** a large paste, not only idle RAM.

## Large undo payloads

`ChangeText` moves edits of at least 1 KiB into `Arc<String>` so replay
can borrow their bytes through a shared handle. Smaller edits keep their
owned strings. Typing can cross the threshold and later rewrite a suffix;
copy-on-write keeps existing snapshots intact. When an insertion is followed
immediately by a deletion of the same range and bytes, both changes share
one buffer. This does not merge the transactions or lower the undo limit.
Test the paste → clear → undo twice → redo twice sequence, as well as
mismatched ranges, differing text and intervening changes.

## Word widths during a single wrap pass

After four misses in the existing exact-width cache, `TextWrapper` can
ask GPUI Fast for a `line_width_probe` on plain, tab-free text. The backend
can decline any query. The WGPU probe keeps at most 1,024 words of up to
96 UTF-8 bytes each and drops them at the end of the pass. It never supplies
glyphs for display or changes the handling of styled runs and inlays.
See the `word_widths` tests in `gpui-fast-wgpu` and the large paste scenario
in `docs/cpu-profiling.md`.

## Appending to one long line

`TextWrapper` recomputes every break for the edited logical line. For a plain
soft-wrapped line of at least 4 KiB, the Fast backend can keep exact substring
widths across a single append. This applies to both `update` and a one-edit
`update_batch` (the normal keystroke path in the chat). Even a combining
mark at the end goes through the full break search; no old row ranges or
per-word shaping caches are carried forward.

The existing width cache keeps its FIFO limits of 32,768 entries and 4 MiB
of text. Deleting or replacing text, inserting a line break, changing the
font or tab size, and multi-edit batches discard the old measurements. The
font database revision is checked on each pass, including width changes.
Test `appending_preserves_measured_prefixes_but_replacing_releases_them`
against a fresh layout. For native timing use the single-line case in
`docs/cpu-profiling.md` and compare both copied bytes and selection bounds.

`SelectableText::new_prefix` lets a disclosure lay out the visible prefix of
an independent plain-text run. Hit testing and selection endpoints use the
painted UTF-8 range, but selecting across the entire participant must include
the rest of the page. Check `new_prefix_keeps_the_whole_row_between_drag_endpoints`.
