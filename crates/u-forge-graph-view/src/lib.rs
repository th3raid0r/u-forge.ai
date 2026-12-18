// u-forge-graph-view — framework-agnostic graph view model and layout engine.
//
// Converts raw KnowledgeGraph data into a structure optimized for frame-rate
// rendering.

mod layout;
mod snapshot;
mod spatial;
pub mod viewpoint;
mod viewport;
pub use viewport::{LodLevel, Viewport, ViewportError};

pub use layout::{
    LayoutIterationMetrics, LayoutMetrics, force_directed_layout, force_directed_layout_with_fixed,
};
pub use snapshot::{
    EdgeView, GraphSnapshot, NodeIcon, NodeView, build_snapshot, build_snapshot_incremental,
};
pub use spatial::NodeEntry;
