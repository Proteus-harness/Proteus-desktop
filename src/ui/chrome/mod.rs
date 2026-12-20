//! Window chrome around the tabs: the top bar with the logo menu and
//! extension icons, and the rail along the left edge.

mod logo;
mod memory;
mod projects;
mod rail;
mod title;
mod top;

/// Height of the top bar before zoom.
const BAR_HEIGHT: f32 = 34.;

pub(super) use projects::{Projects, WorkspaceRequest, folder_name, recent_labels};
pub(super) use rail::{RAIL_WIDTH, SessionPulse};
pub(super) use top::picker_top_bar;
