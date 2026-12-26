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
    let (points, filled) = icon.map_or((marker.fallback, true), |icon| {
        (icon.points.as_slice(), icon.filled)
    });
    let mut path = if filled {
        PathBuilder::fill()
    } else {
        PathBuilder::stroke(px((side * 0.06).max(1.)))
    };
    for (i, &[x, y]) in points.iter().enumerate() {
        let scale = |v: u8| px((f32::from(v) / 255. - 0.5) * side);
        let p = center + point(scale(x), scale(y));
        if i == 0 {
            path.move_to(p);
        } else {
            path.line_to(p);
        }
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(marker.color));
    }
}
