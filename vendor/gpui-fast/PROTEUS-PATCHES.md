# Local layout API

`GridTemplate::fractional(count, factor)` represents fractional flexible tracks
in the existing grid API. Ordinary grid helpers still use `1fr`; conversion to
Taffy and the fast-layout fingerprint include the fraction. A changed fraction
therefore invalidates layout rather than reusing a stale track size.

Desktop uses this for disclosure height: the child stays in the current layout
tree, so wrapping, nested disclosures and reversal share the same geometry.
Regressions live in Desktop's `ui::motion::reveal::layout_tests` and exercise
actual Taffy layout and hidden hitboxes. Standalone upstream tests still require
development fixtures absent from the published vendor package.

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
