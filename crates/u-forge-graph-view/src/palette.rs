//! Assign markers once per world snapshot, never per viewport or search result.
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeMarker {
    /// Base sRGB, independent of selection or viewpoint emphasis.
    pub color: u32,
    /// Used only when there is no unambiguous package artwork to display.
    pub fallback: &'static [[u8; 2]],
}

// Keep the starter colors stable as the world grows. Other types can use
// any vacant slots, in the snapshot's deterministic legend order.
const STARTER: [&str; 8] = [
    "actor", "asset", "faction", "place", "event", "homebrew", "rule", "temporal",
];
const COLORS: [u32; 12] = [
    0x54e4dc, 0xff8959, 0xb58aff, 0xa2e565, 0xffdc49, 0xff80bd, 0x64a6ff, 0xfff2cf, 0xfc4e73,
    0x36c17c, 0xd4a37c, 0x91d1ff,
];
const SHAPES: [&[[u8; 2]]; COLORS.len()] = [
    u_forge_core::schema::package::ResolvedIcon::FALLBACK.points,
    &[[128, 10], [250, 236], [6, 236]],
    &[[16, 16], [240, 16], [240, 240], [16, 240]],
    &[
        [16, 12],
        [128, 92],
        [240, 12],
        [240, 164],
        [128, 244],
        [16, 164],
    ],
    &[
        [128, 0],
        [166, 90],
        [255, 128],
        [166, 166],
        [128, 255],
        [90, 166],
        [0, 128],
        [90, 90],
    ],
    &[
        [84, 8],
        [172, 8],
        [172, 84],
        [248, 84],
        [248, 172],
        [172, 172],
        [172, 248],
        [84, 248],
        [84, 172],
        [8, 172],
        [8, 84],
        [84, 84],
    ],
    &[[10, 36], [246, 36], [246, 220], [128, 154], [10, 220]],
    &[
        [10, 12],
        [246, 12],
        [156, 128],
        [246, 244],
        [10, 244],
        [100, 128],
    ],
    &[[8, 18], [248, 18], [128, 244]],
    &[[8, 8], [236, 8], [236, 136], [44, 136], [44, 248], [8, 248]],
    &[[12, 94], [128, 4], [244, 94], [212, 244], [44, 244]],
    &[
        [0, 84],
        [140, 84],
        [140, 14],
        [255, 128],
        [140, 242],
        [140, 172],
        [0, 172],
    ],
];

pub(super) fn markers(legend: &[String]) -> HashMap<String, TypeMarker> {
    let preferred = |kind: &String| STARTER.iter().position(|name| name == kind);
    let mut taken = [false; STARTER.len()];
    for slot in legend.iter().filter_map(preferred) {
        taken[slot] = true;
    }
    let mut free = (0..).filter(|&i| i >= taken.len() || !taken[i]);
    legend
        .iter()
        .map(|kind| {
            let slot = preferred(kind).unwrap_or_else(|| free.next().unwrap());
            let fallback = SHAPES[slot % SHAPES.len()];
            let color = COLORS.get(slot).copied().unwrap_or_else(|| {
                // Continue with bright colors rather than wrapping both cues together.
                let n = (slot as u32).wrapping_mul(0x9e3779b9);
                0x808080 | (n >> 8 & 0x7f7f7f)
            });
            (kind.clone(), TypeMarker { color, fallback })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_types_have_distinct_markers_and_keep_starter_colors() {
        let starter = markers(&STARTER.map(String::from));
        let mut types = STARTER.map(String::from).to_vec();
        types.extend(["character", "location", "clue", "quest"].map(String::from));
        types.sort();
        let mixed = markers(&types);
        for (kind, marker) in starter {
            assert_eq!(mixed[&kind], marker);
        }
        for (i, kind) in types.iter().enumerate() {
            for other in &types[..i] {
                let a = mixed[kind];
                let b = mixed[other];
                assert_ne!(a.fallback, b.fallback);
                // Catch near-duplicates like the old asset/faction pair, not just equal RGB.
                let distance = a
                    .color
                    .to_be_bytes()
                    .into_iter()
                    .zip(b.color.to_be_bytes())
                    .map(|(x, y)| i32::from(x.abs_diff(y)).pow(2))
                    .sum::<i32>();
                assert!(distance > 60 * 60, "{kind} and {other} are too similar");
            }
        }
    }
}
