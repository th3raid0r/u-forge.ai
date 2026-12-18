//! Shared artwork for the canvas, its legend and the World tree.
use gpui::{Bounds, PathBuilder, Pixels, Point, Window, fill, point, px, rgb};
use u_forge_graph_view::NodeIcon;

pub(crate) fn paint_swatch(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    color: u32,
    icon: Option<&NodeIcon>,
) {
    window.paint_quad(fill(bounds, rgb(color)).corner_radii(px(3.)));
    if let Some(icon) = icon {
        paint_icon(
            window,
            bounds.center(),
            f32::from(bounds.size.width) * 0.9,
            icon,
        );
    }
}

pub(crate) fn paint_icon(window: &mut Window, center: Point<Pixels>, side: f32, icon: &NodeIcon) {
    let mut path = if icon.filled {
        PathBuilder::fill()
    } else {
        PathBuilder::stroke(px((side * 0.06).max(1.)))
    };
    for (i, &[x, y]) in icon.points.iter().enumerate() {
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
        window.paint_path(path, rgb(0x100e20));
    }
}
