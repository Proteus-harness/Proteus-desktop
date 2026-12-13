//! Persisted pane and split data, shared by layout operations.

use serde::{Deserialize, Serialize};

/// Stable id of a pane; survives moves and normalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PaneId(pub u32);

/// How a split places its children: side by side or stacked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    Row,
    Column,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Size {
    /// Share of the room left by fixed children: the weight over the sum of
    /// the weights.
    Weight(f32),
    /// Pixels along the split's axis.
    Fixed(f32),
}

// Адаптировано из Zed: crates/workspace/src/pane.rs (activation history)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pane {
    pub id: PaneId,
    pub tabs: Vec<String>,
    /// The first `pinned` tabs are pinned: they stay in front and are left
    /// out when closing the others.
    pub pinned: usize,
    pub active: Option<String>,
    /// The user locked the pane's size: it keeps its pixels and is not
    /// split further. See [`super::TabLayout::pane_locked`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// Visited tabs, oldest first. Closing walks back through this history.
    #[serde(skip)]
    pub(super) history: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    Pane(Pane),
    Split(Split),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Split {
    pub axis: Axis,
    pub children: Vec<Child>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Child {
    pub size: Size,
    pub node: Node,
}
