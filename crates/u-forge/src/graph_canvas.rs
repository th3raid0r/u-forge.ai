mod arrows;
mod filters;
mod layout;
mod scene;
mod viewpoint;
#[cfg(test)]
#[path = "ui_driver/viewpoint.rs"]
mod viewpoint_fixture;
use u_forge_core::graph::viewpoint::Availability;

use std::{cell::Cell, rc::Rc, sync::Arc};

use glam::Vec2;
use gpui::{
    Bounds, Context, Entity, FocusHandle, Focusable, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, ScrollDelta, ScrollEvent,
    SharedString, Subscription, TextAlign, TextRun, Window, canvas, div, fill, font, point,
    prelude::*, px, rgb, rgba, size,
};
use parking_lot::RwLock;
use u_forge_core::{KnowledgeGraph, ObjectId};
use u_forge_graph_view::{GraphSnapshot, Viewport, ViewportError};

use crate::selection_model::SelectionModel;
use crate::ui::{graph_icon::paint_world_icon, theme::UiColors};
use scene::IconSizes;
#[cfg(test)]
use scene::prepare_scene;

// ── Graph canvas ─────────────────────────────────────────────────────────────

/// Edges per batched PathBuilder.
const EDGE_BATCH_SIZE: usize = 500;
const RING_SCALE: f32 = 1.45;
const ANCHOR_RADIUS: f32 = 4.;
const TICK_RADIUS: f32 = 5.;
const LEGEND_PAD: f32 = 8.;
const DEFAULT_MIN_ZOOM: f32 = 0.05;
// Portrait geometry, in multiples of the displayed icon radius.
const AVATAR_CORNER: f32 = 0.4;
const BADGE_OFFSET: f32 = 0.55;
const BADGE_PADDING: f32 = 0.1;

#[derive(Default)]
struct Force {
    motion: u_forge_graph_view::ForceMotion,
    pins: std::collections::HashMap<ObjectId, Vec2>,
    grab_offset: Vec2,
}

pub(crate) struct GraphCanvas {
    focus: FocusHandle,
    viewpoint_trigger: FocusHandle,
    lens: viewpoint::Lens,
    filters: filters::Filters,
    layout: layout::Layout,
    force: Option<Force>,
    layout_menu: Option<crate::ui::popup::Popup>,
    /// Filtered or temporarily arranged geometry, never shared with other panels.
    view: Option<Arc<RwLock<GraphSnapshot>>>,
    avatars: Entity<crate::avatar::Avatars>,
    pub(crate) snapshot: Arc<RwLock<GraphSnapshot>>,
    graph: Arc<KnowledgeGraph>,
    selection: Entity<SelectionModel>,
    /// Camera center in world space.
    camera: Vec2,
    zoom: f32,
    min_zoom: f32,
    by_connections: bool,
    show_edge_labels: bool,
    /// True when the user is panning the canvas (drag on empty space).
    panning: bool,
    /// Identity of the node being dragged, if any.
    dragging_node: Option<ObjectId>,
    /// GPUI counts clicks across the entire canvas, not per painted node.
    first_click: Option<(ObjectId, Bounds<Pixels>)>,
    moved_node: bool,
    last_mouse: Point<Pixels>,
    /// Canvas bounds in window coordinates, updated each paint frame.
    /// Used to convert window-space mouse positions to canvas-local coordinates.
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// When true, the next selection-model observe callback skips panning
    /// (because the selection originated from a canvas click, not the tree).
    suppress_pan: bool,
    /// Subscription to selection model changes (kept alive).
    _selection_sub: Subscription,
}

impl GraphCanvas {
    pub(crate) fn new(
        snapshot: Arc<RwLock<GraphSnapshot>>,
        graph: Arc<KnowledgeGraph>,
        selection: Entity<SelectionModel>,
        avatars: Entity<crate::avatar::Avatars>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&avatars, |_, _, cx| cx.notify()).detach();
        // When the selection model changes, repaint and pan to the new selection
        // (unless the change originated from a canvas click — suppress_pan flag).
        let sel_sub = cx.observe(&selection, |this: &mut GraphCanvas, sel, cx| {
            this.lens.reasons = Default::default();
            if this.suppress_pan {
                this.suppress_pan = false;
            } else if let Some(id) = sel.read(cx).selected_node_id
                && let Some(position) = this.displayed_position(id)
            {
                this.camera = position;
            }
            cx.notify();
        });
        Self {
            focus: cx.focus_handle(),
            viewpoint_trigger: cx.focus_handle(),
            lens: Default::default(),
            filters: Default::default(),
            layout: layout::CUSTOM,
            force: None,
            layout_menu: None,
            view: None,
            avatars,
            snapshot,
            graph,
            selection,
            camera: Vec2::ZERO,
            zoom: 1.0,
            min_zoom: DEFAULT_MIN_ZOOM,
            by_connections: true,
            show_edge_labels: true,
            panning: false,
            dragging_node: None,
            first_click: None,
            moved_node: false,
            last_mouse: point(px(0.0), px(0.0)),
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            suppress_pan: false,
            _selection_sub: sel_sub,
        }
    }

    fn displayed_position(&self, id: ObjectId) -> Option<Vec2> {
        let snap = self.displayed().read();
        Some(snap.nodes[*snap.id_to_idx.get(&id)?].position)
    }

    fn viewport(&self, canvas_size: Vec2) -> Result<Viewport, ViewportError> {
        Viewport::new(self.camera, canvas_size, self.zoom)
    }

    /// Returns (canvas_size, canvas_origin) from the last paint frame.
    fn canvas_metrics(&self) -> (Vec2, Vec2) {
        let b = self.canvas_bounds.get();
        (
            Vec2::new(f32::from(b.size.width), f32::from(b.size.height)),
            Vec2::new(f32::from(b.origin.x), f32::from(b.origin.y)),
        )
    }

    fn advance_force(&mut self) -> bool {
        let (Some(force), Some(view)) = (&mut self.force, &self.view) else {
            return false;
        };
        // Hold still between press and drag so the pick cannot slip away.
        (self.dragging_node.is_none() || self.moved_node)
            && force
                .motion
                .advance(&mut view.write(), |id| force.pins.contains_key(&id))
    }

    fn pointer_world(&self, position: Point<Pixels>) -> Option<Vec2> {
        let (size, origin) = self.canvas_metrics();
        let local = Vec2::new(position.x.into(), position.y.into()) - origin;
        Some(self.viewport(size).ok()?.screen_to_world(local))
    }

    // Selection can open Details between presses. Resolve both hits against
    // the original canvas, without moving the camera or trusting selection.
    fn hit_node(&self, event: &MouseDownEvent) -> Option<usize> {
        let bounds = match (event.button, event.click_count, self.first_click) {
            (MouseButton::Left, 2, Some((_, bounds))) => bounds,
            _ => self.canvas_bounds.get(),
        };
        let size = Vec2::new(bounds.size.width.into(), bounds.size.height.into());
        let local = event.position - bounds.origin;
        let displayed = self.displayed().read();
        let hit = IconSizes {
            snapshot: &displayed,
            viewport: &self.viewport(size).ok()?,
            lens: self.lens.view.as_deref(),
            by_connections: self.by_connections,
        }
        .hit(Vec2::new(local.x.into(), local.y.into()))?;
        // SelectionModel indexes the full world, not the compact view.
        let id = displayed.nodes[hit].id;
        drop(displayed);
        self.snapshot.read().id_to_idx.get(&id).copied()
    }

    fn covered_click(&self, position: Point<Pixels>) -> bool {
        self.first_click.is_some_and(|(_, before)| {
            let now = self.canvas_bounds.get();
            before.contains(&position) && position.y >= now.bottom()
        })
    }

    // The workspace still spans both the graph and the newly opened dock.
    // Capture only a GPUI continuation over the same, now covered actor.
    pub(crate) fn continue_covered_click(
        &mut self,
        event: &MouseDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.covered_click(event.position) {
            return;
        }
        if event.button == MouseButton::Left
            && event.click_count == 2
            && self.focus.is_focused(window)
            && let Some((id, _)) = self.first_click
            && let Some(idx) = self.hit_node(event)
            && {
                let snap = self.snapshot.read();
                snap.nodes[idx].id == id && viewpoint::actor(&snap.nodes[idx])
            }
        {
            self.last_mouse = event.position;
            self.dragging_node = Some(id);
            self.moved_node = false;
            cx.stop_propagation();
        } else {
            self.first_click = None;
        }
    }

    pub(crate) fn cancel_covered_drag(&mut self, position: Point<Pixels>) {
        if self.dragging_node.is_some()
            && position != self.last_mouse
            && self.covered_click(self.last_mouse)
        {
            self.first_click = None;
        }
    }

    fn finish_gesture(&mut self, release: Option<&MouseUpEvent>, cx: &mut Context<Self>) {
        self.panning = false;
        let Some(node_id) = self.dragging_node.take() else {
            self.first_click = None;
            return;
        };
        if !self.moved_node {
            if self.force.is_some() {
                cx.notify();
            }
            match release.map(|event| event.click_count) {
                Some(1) => {}
                Some(2) if self.first_click.take().is_some_and(|(id, _)| id == node_id) => {
                    self.pin_actor(node_id, cx);
                }
                _ => self.first_click = None,
            }
            return;
        }
        self.first_click = None;
        if let Some(position) = self.displayed_position(node_id) {
            self.persist_positions(&[(node_id, position.x, position.y)]);
        }
        cx.notify();
    }

    fn persist_positions(&self, positions: &[(ObjectId, f32, f32)]) {
        // Both drag release and Save All arrive here. Only Custom owns world coordinates.
        if !self.layout.is_custom() || positions.is_empty() {
            return;
        }
        if let Err(error) = self.graph.save_layout(positions) {
            tracing::warn!(%error, "Graph positions were not saved");
        } else {
            self.snapshot.write().record_saved_positions(positions);
        }
    }

    /// Save displayed Custom positions without touching hidden nodes.
    pub(crate) fn save_layout(&self) {
        let snap = self.displayed().read();
        let positions: Vec<(ObjectId, f32, f32)> = snap
            .nodes
            .iter()
            .map(|n| (n.id, n.position.x, n.position.y))
            .collect();
        drop(snap);
        self.persist_positions(&positions);
    }

    /// Fit the displayed graph into the current canvas.
    pub(crate) fn fit_graph(&mut self, cx: &mut Context<Self>) {
        self.fit_camera();
        cx.notify();
    }

    fn fit_camera(&mut self) {
        let (canvas_size, _) = self.canvas_metrics();
        let positions = self
            .displayed()
            .read()
            .nodes
            .iter()
            .map(|node| node.position)
            .collect::<Vec<_>>();
        let padding = self.layout.fit_padding(canvas_size);
        match Viewport::fit_points(&positions, canvas_size, padding) {
            Ok(viewport) => {
                self.camera = viewport.center();
                // A large ring can fit below the usual wheel limit. Leave room
                // to zoom out from Fit and back in without a jump.
                self.min_zoom = if self.layout.is_custom() {
                    DEFAULT_MIN_ZOOM
                } else {
                    DEFAULT_MIN_ZOOM.min(viewport.zoom() * 0.5)
                };
                self.zoom = viewport.zoom().max(self.min_zoom);
            }
            Err(error) => tracing::warn!(%error, "Unable to fit invalid graph viewport"),
        }
    }
}

impl Focusable for GraphCanvas {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

fn reconcile_dragged_node(
    dragging: Option<ObjectId>,
    current: &GraphSnapshot,
    refreshed: &mut GraphSnapshot,
) -> Option<ObjectId> {
    let id = dragging?;
    let transient_position = current
        .id_to_idx
        .get(&id)
        .map(|index| current.nodes[*index].position)?;
    let refreshed_index = refreshed.id_to_idx.get(&id).copied()?;
    refreshed.move_node(refreshed_index, transient_position);
    Some(id)
}

// Room for the Viewpoint key and type legend on either side of the selection.
fn panels_fit(size: gpui::Size<Pixels>, window: &Window) -> bool {
    let rem = window.rem_size();
    size.width >= rem * 25. && size.height >= rem * 14.
}

fn edge_style(emphasis: Availability, colors: &UiColors) -> (f32, gpui::Rgba) {
    match emphasis {
        Availability::Background => (1.5, colors.text_muted),
        Availability::Connected => (3., colors.warning),
        Availability::Unavailable => (1., colors.text_disabled),
    }
}

// The Viewpoint key uses the same strokes and markers as the graph.
fn paint_edges(
    window: &mut Window,
    origin: Point<Pixels>,
    edges: &[arrows::Arrow],
    colors: &UiColors,
) {
    for batch in edges.chunk_by(|a, b| a.emphasis == b.emphasis) {
        let (width, color) = edge_style(batch[0].emphasis, colors);
        for lines in batch.chunks(EDGE_BATCH_SIZE) {
            let mut builder = PathBuilder::stroke(px(width));
            let at = |v: Vec2| origin + point(px(v.x), px(v.y));
            for edge in lines {
                builder.move_to(at(edge.from));
                if let Some([a, b]) = edge.controls {
                    builder.cubic_bezier_to(at(edge.to), at(a), at(b));
                } else {
                    builder.line_to(at(edge.to));
                }
                let [a, b] = edge.head();
                builder.move_to(at(a));
                builder.line_to(at(edge.to));
                builder.line_to(at(b));
                if edge.emphasis == Availability::Unavailable {
                    let (mid, tangent) = edge.sample(0.5);
                    let tick = tangent.normalize_or_zero().perp() * TICK_RADIUS;
                    builder.move_to(at(mid - tick));
                    builder.line_to(at(mid + tick));
                }
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        }
    }
}

// Paint above the selection ring so it can't obscure the source circle.
fn paint_anchors(
    window: &mut Window,
    origin: Point<Pixels>,
    edges: &[arrows::Arrow],
    colors: &UiColors,
) {
    for edge in edges.iter().filter(|e| e.item) {
        let radius = px(edge.marker_radius());
        let diameter = radius * 2.;
        let center = origin + point(px(edge.from.x), px(edge.from.y));
        let marker = Bounds::centered_at(center, size(diameter, diameter));
        let (_, color) = edge_style(edge.emphasis, colors);
        window.paint_quad(fill(marker, color).corner_radii(radius));
        let rim = px(1.5).min(radius * 0.5);
        window.paint_quad(fill(marker.dilate(-rim), colors.app_surface).corner_radii(radius - rim));
    }
}

fn shape_label(
    window: &Window,
    text: String,
    font_size: Pixels,
    color: gpui::Rgba,
) -> gpui::ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: font(".SystemUIFont"),
        color: Hsla::from(color),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(SharedString::from(text), font_size, &[run], None)
}

impl Render for GraphCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.advance_force() {
            window.request_animation_frame();
        }
        let zoom = self.zoom;
        let by_connections = self.by_connections;
        let layout = self.layout;
        let show_edge_labels = self.show_edge_labels;
        let camera = self.camera;
        let snapshot = self.displayed().clone();
        let show_legend = !self.filters.open;
        let avatars = self.avatars.clone();
        let selected_node_id = self.selection.read(cx).selected_node_id;
        let canvas_bounds_arc = self.canvas_bounds.clone();
        let focused = self.focus.contains_focused(window, cx);

        let panel_bounds = Rc::new(Cell::new(None));
        let controls = self.viewpoint_controls(panel_bounds.clone(), cx);
        let filter_bounds = Rc::new(Cell::new(None));
        let capture = filter_bounds.clone();
        let filters = div()
            .absolute()
            .inset_0()
            .on_children_prepainted(move |bounds, _, _| capture.set(bounds.first().copied()))
            .child(self.filter_controls(cx));
        let lens = self.lens.view.clone();
        let graph = div()
            .relative()
            // Record both overlays before placing badges, but paint them on top.
            // Keep the graph hitbox first so the panels still occlude gestures.
            .with_dynamic_prepaint_order(|_, _| [1, 2, 0].into_iter().collect())
            .id("graph-root")
            .key_context("WorldCanvas")
            .track_focus(&self.focus)
            .size_full()
            .overflow_hidden()
            .bg(rgb(0x1e1e2e))
            .when(focused, |canvas| {
                canvas.border_1().border_color(rgba(0xb4befeff))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if this.force.is_some()
                        && let Some(idx) = this.hit_node(event)
                        && let Some(force) = &mut this.force
                        && force
                            .pins
                            .remove(&this.snapshot.read().nodes[idx].id)
                            .is_some()
                    {
                        force.motion.wake();
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.last_mouse = event.position;

                    if let Some(idx) = this.hit_node(event) {
                        let node_id = this.snapshot.read().nodes[idx].id;
                        // Selection may resize the canvas by opening Details.
                        // Keep the original grab point under the pointer.
                        if let Some(pointer) = this.pointer_world(event.position)
                            && let Some(position) = this.displayed_position(node_id)
                            && let Some(force) = &mut this.force
                        {
                            force.grab_offset = position - pointer;
                        }
                        // Selection originated from the canvas — don't pan.
                        this.suppress_pan = true;
                        this.selection.update(cx, |sel, cx| {
                            sel.select_by_idx(Some(idx), cx);
                        });
                        this.dragging_node = Some(node_id);
                        this.moved_node = false;
                        if event.click_count == 1 {
                            this.first_click = Some((node_id, this.canvas_bounds.get()));
                        }
                    } else {
                        this.suppress_pan = true;
                        this.selection.update(cx, |sel, cx| sel.clear(cx));
                        this.panning = true;
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event, _, cx| this.finish_gesture(Some(event), cx)),
            )
            // The viewpoint panel can occlude the graph partway through a drag.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    // The dock may even have opened before the first release.
                    if this.dragging_node.is_some()
                        && this.covered_click(event.position)
                        && event.position == this.last_mouse
                        && !this.moved_node
                    {
                        this.finish_gesture(Some(event), cx);
                        cx.stop_propagation();
                    } else {
                        this.finish_gesture(None, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                let delta = event.position - this.last_mouse;
                this.last_mouse = event.position;
                if delta == Point::default() {
                    return;
                }

                if let Some(drag_id) = this.dragging_node {
                    if !this.layout.draggable {
                        // Keep click and double-click handling, but never displace a fixed node.
                        this.first_click = None;
                        return;
                    }
                    let world_delta = Vec2::new(
                        f32::from(delta.x) / this.zoom,
                        f32::from(delta.y) / this.zoom,
                    );
                    if !world_delta.is_finite() {
                        return;
                    }
                    let displayed = this.displayed().clone();
                    let mut snap = displayed.write();
                    if let Some(&index) = snap.id_to_idx.get(&drag_id) {
                        let position = if let Some(force) = &this.force {
                            let Some(pointer) = this.pointer_world(event.position) else {
                                return;
                            };
                            pointer + force.grab_offset
                        } else {
                            snap.nodes[index].position + world_delta
                        };
                        this.moved_node = true;
                        snap.move_node(index, position);
                        if let Some(force) = &mut this.force {
                            force.pins.insert(drag_id, snap.nodes[index].position);
                            force.motion.wake();
                        }
                    } else {
                        // Node was removed from snapshot mid-drag; end drag silently.
                        drop(snap);
                        this.dragging_node = None;
                    }
                    cx.notify();
                } else if this.panning {
                    let next_camera = this.camera
                        - Vec2::new(
                            f32::from(delta.x) / this.zoom,
                            f32::from(delta.y) / this.zoom,
                        );
                    if Viewport::new(next_camera, Vec2::ONE, this.zoom).is_err() {
                        return;
                    }
                    this.camera = next_camera;
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                let factor = match event.delta {
                    ScrollDelta::Pixels(delta) => 1.0 + f32::from(delta.y) * 0.002,
                    ScrollDelta::Lines(delta) => 1.0 + delta.y * 0.1,
                };
                let (canvas_size, origin) = this.canvas_metrics();
                // Convert window-space position to canvas-local.
                let mouse_screen = Vec2::new(
                    f32::from(event.position.x) - origin.x,
                    f32::from(event.position.y) - origin.y,
                );
                let Ok(vp) = this.viewport(canvas_size) else {
                    return;
                };
                let world_under_mouse = vp.screen_to_world(mouse_screen);

                let next_zoom = (this.zoom * factor).clamp(this.min_zoom, 20.0);
                let Ok(new_vp) = Viewport::new(this.camera, canvas_size, next_zoom) else {
                    return;
                };

                let new_screen = new_vp.world_to_screen(world_under_mouse);
                let screen_delta = mouse_screen - new_screen;
                let next_camera = this.camera - screen_delta / next_zoom;
                if Viewport::new(next_camera, canvas_size, next_zoom).is_err() {
                    return;
                }
                this.camera = next_camera;
                this.zoom = next_zoom;

                cx.notify();
            }))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        canvas_bounds_arc.set(bounds);
                        let canvas_size =
                            Vec2::new(f32::from(bounds.size.width), f32::from(bounds.size.height));
                        let viewport = Viewport::new(camera, canvas_size, zoom).ok()?;
                        let font_scale = f32::from(window.rem_size()) / 16.0;
                        let snap = snapshot.read();
                        let selected_idx =
                            selected_node_id.and_then(|id| snap.id_to_idx.get(&id).copied());
                        let commands = scene::prepare_layout_scene(
                            IconSizes {
                                snapshot: &snap,
                                viewport: &viewport,
                                lens: lens.as_deref(),
                                by_connections,
                            },
                            layout,
                            selected_idx,
                            font_scale,
                            &avatars.read(cx).images,
                        );
                        let mut placed = commands.label_obstacles();
                        // Shape once: badges, captions and paint share the exact legend box.
                        let legend = (show_legend
                            && !snap.legend_types.is_empty()
                            && panels_fit(bounds.size, window))
                        .then(|| {
                            let theme = crate::UiTheme::get(cx);
                            let label_size = theme.typography.label.to_pixels(window.rem_size());
                            let mut entry_h = 20_f32;
                            let lines = snap
                                .legend_types
                                .iter()
                                .map(|name| {
                                    let line = shape_label(
                                        window,
                                        name.clone(),
                                        label_size,
                                        theme.colors.text,
                                    );
                                    entry_h = entry_h.max(f32::from(line.ascent + line.descent));
                                    (
                                        line,
                                        snap.type_marker(name),
                                        snap.legend_icons.get(name).cloned(),
                                    )
                                })
                                .collect::<Vec<_>>();
                            let half =
                                Vec2::new(80., lines.len() as f32 * entry_h * 0.5 + LEGEND_PAD);
                            let rect = scene::LabelBox {
                                center: canvas_size - half - Vec2::splat(LEGEND_PAD),
                                half,
                            };
                            (lines, entry_h, rect)
                        });
                        let panel_rect = |panel: Bounds<Pixels>| {
                            let center = panel.center() - bounds.origin;
                            let half =
                                Vec2::new(panel.size.width.into(), panel.size.height.into()) * 0.5;
                            scene::LabelBox {
                                center: Vec2::new(center.x.into(), center.y.into()),
                                half,
                            }
                        };
                        let overlays = [
                            panel_bounds.get().map(panel_rect),
                            filter_bounds.get().map(panel_rect),
                            legend.as_ref().map(|(_, _, rect)| *rect),
                        ];
                        let edge_labels = show_edge_labels
                            && viewport.lod_level() == u_forge_graph_view::LodLevel::Full;
                        let mut badges = Vec::new();
                        for node in commands.nodes.iter().filter(|n| n.hidden_connections > 0) {
                            let name = &snap.nodes[snap.id_to_idx[&node.id]].name;
                            let mut badge = filters::connection_badge(node, name, cx);
                            let extent =
                                badge.layout_as_root(gpui::AvailableSpace::min_size(), window, cx);
                            let size = Vec2::new(extent.width.into(), extent.height.into());
                            let rect =
                                commands.place_badge(node, size, canvas_size, &placed, &overlays);
                            placed.insert(rect);
                            let offset = rect.center - rect.half;
                            badge.prepaint_at(
                                bounds.origin + point(px(offset.x), px(offset.y)),
                                window,
                                cx,
                            );
                            badges.push(badge);
                        }
                        for rect in overlays.into_iter().flatten() {
                            placed.insert(rect);
                        }
                        Some((commands, legend, edge_labels, badges, placed))
                    },
                    move |bounds, scene, window, cx| {
                        let colors = crate::UiTheme::get(cx).colors;
                        window.paint_quad(fill(bounds, colors.app_surface));
                        let Some((commands, legend, edge_labels, badges, mut placed)) = scene
                        else {
                            return;
                        };
                        let ox = f32::from(bounds.origin.x);
                        let oy = f32::from(bounds.origin.y);

                        // A compact arrow can cross the ring when icons are close.
                        if let Some(node) = commands.nodes.iter().find(|n| n.selected) {
                            let c = point(px(node.center.x + ox), px(node.center.y + oy));
                            let hr = px(node.radius * RING_SCALE);
                            let ring = Bounds::centered_at(c, size(hr * 2., hr * 2.));
                            window.paint_quad(
                                gpui::outline(ring, rgb(0xffffff), gpui::BorderStyle::Solid)
                                    .border_widths(px(if commands.use_dots { 1. } else { 2. }))
                                    .corner_radii(hr),
                            );
                        }
                        paint_edges(window, bounds.origin, &commands.edges, &colors);

                        for mut badge in badges {
                            badge.paint(window, cx);
                        }
                        for node in &commands.nodes {
                            let r = px(node.radius);
                            let c = point(px(node.center.x + ox), px(node.center.y + oy));
                            let node_bounds = Bounds::centered_at(c, size(r * 2., r * 2.));
                            let mut marker = node.marker;
                            if node.emphasis == Availability::Unavailable {
                                marker.color = 0x9395a4;
                            }
                            if commands.use_dots {
                                window.paint_quad(fill(node_bounds, rgb(marker.color)));
                            } else {
                                let mut icon_bounds = node_bounds;
                                if let Some(image) = &node.avatar {
                                    let _ = window.paint_image(
                                        node_bounds,
                                        node_bounds,
                                        (r * AVATAR_CORNER).into(),
                                        image.clone(),
                                        0,
                                        node.emphasis == Availability::Unavailable,
                                    );
                                    // Keep the type visible without tinting the portrait.
                                    let badge = c + point(r * BADGE_OFFSET, r * BADGE_OFFSET);
                                    icon_bounds = Bounds::centered_at(badge, size(r, r));
                                    window.paint_quad(
                                        fill(
                                            icon_bounds.dilate(r * BADGE_PADDING),
                                            colors.app_surface,
                                        )
                                        .corner_radii(r),
                                    );
                                }
                                paint_world_icon(window, icon_bounds, marker, node.icon.as_deref());
                            }
                            // A cap above the node stays separate from the white selection ring.
                            if node.emphasis == Availability::Connected || node.likely {
                                let y = c.y - r * RING_SCALE - px(5.);
                                let (half, color) = if node.likely {
                                    (r * 0.6, colors.accent)
                                } else {
                                    (r, colors.warning)
                                };
                                window.paint_quad(fill(
                                    Bounds::new(point(c.x - half, y), size(half * 2., px(3.))),
                                    color,
                                ));
                            }
                        }

                        paint_anchors(window, bounds.origin, &commands.edges, &colors);

                        // ── Graph labels ─────────────────────────────────────────────
                        let canvas_size =
                            Vec2::new(bounds.size.width.into(), bounds.size.height.into());
                        // Place node names first so switching captions never displaces them.
                        let caption_size = crate::UiTheme::get(cx)
                            .typography
                            .caption
                            .to_pixels(window.rem_size());
                        let names = commands
                            .labels
                            .iter()
                            .map(|label| (&label.content, px(label.size), colors.text, None));
                        let labelled = if edge_labels {
                            commands.edges.as_slice()
                        } else {
                            &[]
                        };
                        let captions = labelled.iter().map(|edge| {
                            let color = if edge.emphasis == Availability::Connected {
                                colors.warning
                            } else {
                                colors.text_muted
                            };
                            (&edge.edge_type, caption_size, color, Some(edge))
                        });
                        for (index, (text, size_px, color, edge)) in
                            names.chain(captions).enumerate()
                        {
                            if text.is_empty() {
                                continue;
                            }
                            let shaped = shape_label(window, text.clone(), size_px, color);
                            let line_height = shaped.ascent + shaped.descent;
                            let text_size = Vec2::new(shaped.width.into(), line_height.into());
                            let rect = match edge {
                                Some(edge) => {
                                    commands.place_edge_label(edge, text_size, canvas_size, &placed)
                                }
                                None => {
                                    commands.place_label(index, text_size, canvas_size, &placed)
                                }
                            };
                            let Some(rect) = rect else {
                                continue;
                            };
                            placed.insert(rect);
                            let center = rect.center;
                            // Mute any unavoidable crossing behind the text.
                            window.paint_quad(fill(
                                Bounds::centered_at(
                                    point(px(center.x + ox), px(center.y + oy)),
                                    size(px(rect.half.x * 2.), px(rect.half.y * 2.)),
                                ),
                                rgba(0x1e1e2ed8),
                            ));
                            let tx = center.x + ox - text_size.x / 2.;
                            let ty = center.y + oy - text_size.y / 2.;
                            let _ = shaped.paint(
                                point(px(tx), px(ty)),
                                line_height,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        }

                        // ── Color legend (bottom-right of canvas pane) ───────────────
                        if let Some((lines, entry_h, rect)) = legend {
                            let pad = LEGEND_PAD;
                            let swatch = 18.;
                            let origin = rect.center - rect.half + Vec2::new(ox, oy);
                            let (lx, ly) = (origin.x, origin.y);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(px(lx), px(ly)),
                                    size(px(rect.half.x * 2.), px(rect.half.y * 2.)),
                                ),
                                rgba(0x1e1e2ed8),
                            ));

                            let line_h = px(entry_h);

                            for (i, (shaped, marker, icon)) in lines.iter().enumerate() {
                                let row_y = ly + pad + i as f32 * entry_h;
                                let center_y = row_y + entry_h / 2.0;

                                paint_world_icon(
                                    window,
                                    Bounds::new(
                                        point(px(lx + pad), px(center_y - swatch / 2.0)),
                                        size(px(swatch), px(swatch)),
                                    ),
                                    *marker,
                                    icon.as_deref(),
                                );

                                let text_x = lx + pad + swatch + 6.0;
                                let text_y = center_y - f32::from(line_h) / 2.0;
                                let _ = shaped.paint(
                                    point(px(text_x), px(text_y)),
                                    line_h,
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        }
                    },
                )
                .size_full(),
            )
            .child(controls)
            .child(filters);
        div()
            .relative()
            .size_full()
            .child(graph)
            .children(self.layout_menu.as_ref().map(|menu| menu.layer(window)))
    }
}

#[cfg(test)]
mod tests {
    use super::reconcile_dragged_node;
    use glam::Vec2;
    use tempfile::TempDir;
    use u_forge_core::{KnowledgeGraph, ObjectBuilder};
    use u_forge_graph_view::{build_snapshot, build_snapshot_incremental};

    impl super::GraphCanvas {
        pub(crate) fn start_test_drag(&mut self, id: super::ObjectId, position: Vec2) {
            self.dragging_node = Some(id);
            self.camera = Vec2::new(33., 44.);
            self.zoom = 1.5;
            let mut snap = self.snapshot.write();
            let index = snap.id_to_idx[&id];
            snap.move_node(index, position);
        }

        pub(crate) fn assert_test_drag(&self, expected: Option<super::ObjectId>) {
            assert_eq!(self.dragging_node, expected);
            assert_eq!(self.camera, Vec2::new(33., 44.));
            assert_eq!(self.zoom, 1.5);
        }
    }

    #[test]
    fn snapshot_refresh_preserves_drag_position_and_cancels_deleted_drag() {
        let temp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let dragged = ObjectBuilder::character("Dragged".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph.save_layout(&[(dragged, 10.0, 20.0)]).unwrap();
        let mut current = build_snapshot(&graph).unwrap();
        let transient = Vec2::new(345.0, -210.0);
        current.move_node(current.id_to_idx[&dragged], transient);
        assert_eq!(current.spatial_index.size(), 1);
        assert_eq!(current.node_at_position(Vec2::new(10.0, 20.0), 1.0), None);
        assert_eq!(current.node_at_position(transient, 1.0), Some(0));

        let mut refreshed = build_snapshot_incremental(&graph, &current).unwrap();
        assert_eq!(
            reconcile_dragged_node(Some(dragged), &current, &mut refreshed),
            Some(dragged)
        );
        assert_eq!(
            refreshed.nodes[refreshed.id_to_idx[&dragged]].position,
            transient
        );
        assert_eq!(
            refreshed.node_at_position(transient, 1.0),
            Some(refreshed.id_to_idx[&dragged])
        );

        graph.delete_object(dragged).unwrap();
        let mut deleted = build_snapshot_incremental(&graph, &refreshed).unwrap();
        assert_eq!(
            reconcile_dragged_node(Some(dragged), &refreshed, &mut deleted),
            None
        );
        assert_eq!(reconcile_dragged_node(None, &refreshed, &mut deleted), None);
    }
}
