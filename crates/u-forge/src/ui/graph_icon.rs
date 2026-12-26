//! Shared artwork for the canvas, its legend, Details and the World tree.
use gpui::{Bounds, PathBuilder, Pixels, Window, point, px, rgb};
use u_forge_graph_view::{NodeIcon, TypeMarker};

pub(crate) fn paint_world_icon(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    marker: TypeMarker,
    icon: Option<&NodeIcon>,
) {
    let side = f32::from(bounds.size.width);
    let center = bounds.center();
    let filled = icon.is_none_or(|icon| icon.filled);
    let mut path = if filled {
        PathBuilder::fill()
    } else {
        PathBuilder::stroke(px((side * 0.06).max(1.)))
    };
    let mut polygon = |points: &[[u8; 2]], offset: f32, size: f32| {
        for (i, &[x, y]) in points.iter().enumerate() {
            let scale = |v: u8| px((f32::from(v) / 255. - 0.5) * size);
            let p = center + point(px(offset) + scale(x), scale(y));
            if i == 0 {
                path.move_to(p);
            } else {
                path.line_to(p);
            }
        }
        path.close();
    };
    if let Some(icon) = icon {
        polygon(&icon.points, 0., side);
    } else {
        let mut shapes = marker.fallback().peekable();
        let mut left = -side * 0.5;
        let mut remaining = side;
        while let Some(shape) = shapes.next() {
            let width = if shapes.peek().is_some() {
                remaining * 0.55
            } else {
                remaining
            };
            polygon(shape, left + width * 0.5, width);
            left += width;
            remaining -= width;
        }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(marker.color));
    }
}
