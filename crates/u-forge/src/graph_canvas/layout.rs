//! Layout choices affect this canvas only. The shared world snapshot is Custom.
use super::*;
use crate::ui::popup::Popup;
use gpui::component::{Sizable, button::Button, menu::PopupMenuItem};

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub(super) name: &'static str,
    /// Automatic layouts arrange a private copy of the visible graph.
    pub(super) arrange: Option<fn(&mut GraphSnapshot)>,
    pub(super) draggable: bool,
}

pub(super) const CUSTOM: Layout = Layout {
    name: "Custom",
    arrange: None,
    draggable: true,
};
const FORCE: Layout = Layout {
    name: "Force",
    arrange: Some(GraphSnapshot::arrange_grid),
    draggable: true,
};
pub(super) const CIRCLE: Layout = Layout {
    name: "Circle",
    arrange: Some(GraphSnapshot::arrange_circle),
    draggable: false,
};
const GRID: Layout = Layout {
    name: "Grid",
    arrange: Some(GraphSnapshot::arrange_grid),
    draggable: false,
};
const CONCENTRIC: Layout = Layout {
    name: "Concentric",
    arrange: Some(GraphSnapshot::arrange_concentric),
    draggable: false,
};
pub(super) const HIERARCHY: Layout = Layout {
    name: "Hierarchy",
    arrange: Some(GraphSnapshot::arrange_hierarchy),
    draggable: false,
};
const LAYOUTS: &[Layout] = &[CUSTOM, FORCE, CIRCLE, GRID, CONCENTRIC, HIERARCHY];

impl Layout {
    pub(super) fn fit_padding(self, size: Vec2) -> f32 {
        if self.is_force() {
            // Leave room for the initial grid to expand as nodes repel.
            (size.min_element() * 0.18).clamp(48., 110.)
        } else if self.name == GRID.name || self.name == HIERARCHY.name {
            // Rows can fill the corners under Viewpoint and the legend. Leave
            // room for them, but keep half the span usable in smaller panes.
            (size.min_element() * 0.25).clamp(48., 144.)
        } else {
            48.
        }
    }

    pub(super) fn is_force(self) -> bool {
        self.name == FORCE.name
    }

    pub(super) fn is_custom(self) -> bool {
        self.arrange.is_none()
    }
}

impl GraphCanvas {
    pub(super) fn select_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        if self.layout.name == layout.name {
            return;
        }
        // Never carry a drag across layouts, even when the node stays visible.
        self.finish_gesture(None, cx);
        self.force = None;
        self.layout = layout;
        self.refresh_filters();
        self.fit_graph(cx);
        cx.notify();
    }

    pub(super) fn layout_control(&self, cx: &mut Context<Self>) -> Button {
        Button::new("graph-layout")
            .small()
            .label(format!("Layout: {} ▾", self.layout.name))
            .accessibility_label(format!("Layout: {}", self.layout.name))
            .aria_expanded(self.layout_menu.is_some())
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                let items = LAYOUTS
                    .iter()
                    .map(|&layout| {
                        PopupMenuItem::new(layout.name)
                            .checked(layout.name == this.layout.name)
                            .on_click(cx.listener(move |canvas, _, _, cx| {
                                canvas.select_layout(layout, cx);
                            }))
                    })
                    .collect::<Vec<_>>();
                let target = window.focused(cx).unwrap_or_else(|| this.focus.clone());
                this.layout_menu = Some(Popup::open(
                    event.position(),
                    target,
                    window,
                    cx,
                    |canvas| &mut canvas.layout_menu,
                    |menu| {
                        items
                            .into_iter()
                            .fold(menu.accessibility_label("Layout"), |menu, item| {
                                menu.item(item)
                            })
                    },
                ));
            }))
    }
}
