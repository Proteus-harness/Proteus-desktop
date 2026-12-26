/// Reading space at the natural end of the conversation. Keeping it in the
/// tail row lets scrolled text and its fade reach the actual input edge.
// The timestamp / activity already owns one line, even while streaming.
pub(crate) const INPUT_GAP: f32 = 8.;
