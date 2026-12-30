//! GPUI-local identities and descriptors for workspace panels.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelId {
    World,
    Search,
    DocumentSearch,
    Assistant,
    Details,
}

impl PanelId {
    pub const fn position(self) -> DockPosition {
        match self {
            Self::World | Self::Search | Self::DocumentSearch => DockPosition::Left,
            Self::Assistant => DockPosition::Right,
            Self::Details => DockPosition::Bottom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockPosition {
    Left,
    Right,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelDescriptor {
    pub id: PanelId,
    pub default_size: f32,
    pub min_size: f32,
}

impl PanelDescriptor {
    pub const fn for_panel(id: PanelId) -> Self {
        match id.position() {
            DockPosition::Left => Self {
                id,
                default_size: 280.0,
                min_size: 220.0,
            },
            DockPosition::Right => Self {
                id,
                default_size: 360.0,
                min_size: 300.0,
            },
            DockPosition::Bottom => Self {
                id,
                default_size: 320.0,
                min_size: 200.0,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorldCanvasViewId {
    Connections,
    Settings,
    BackendSettings,
    DocumentLibrary,
    DocumentReader(gpui::EntityId),
}

impl WorldCanvasViewId {
    pub const fn title(self) -> &'static str {
        match self {
            Self::Connections => "Connections",
            Self::Settings => "Settings",
            Self::BackendSettings => "Backend Settings",
            Self::DocumentLibrary => "Document Library",
            Self::DocumentReader(_) => "Document Reader",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_workspace_panel_ids_remain_readable() {
        let panels: Vec<PanelId> =
            serde_json::from_str(r#"["world","search","assistant","details"]"#).unwrap();
        assert_eq!(
            panels,
            [
                PanelId::World,
                PanelId::Search,
                PanelId::Assistant,
                PanelId::Details
            ]
        );
    }
}
