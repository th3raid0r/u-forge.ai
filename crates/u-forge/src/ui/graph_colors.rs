//! Stable object-type colors shared by the canvas, legend, tree and search.

/// Convert HSL (h in [0,360), s and l in [0,1]) to sRGB bytes.
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    (
        ((r1 + m) * 255.0).round() as u8,
        ((g1 + m) * 255.0).round() as u8,
        ((b1 + m) * 255.0).round() as u8,
    )
}

pub(crate) fn node_type_color(object_type: &str) -> u32 {
    // Preserve the existing name hash and golden-angle hue mapping.
    let hash = object_type.bytes().fold(2_166_136_261_u32, |acc, b| {
        acc.wrapping_mul(16_777_619).wrapping_add(b as u32)
    });
    // Golden-angle scatter: multiply by φ fractional part, wrap to [0, 1).
    let hue = ((hash as f64 * 0.618_033_988_749_895).fract() * 360.0) as f32;
    let (r, g, b) = hsl_to_rgb(hue, 0.75, 0.76);
    u32::from_be_bytes([0, r, g, b])
}
