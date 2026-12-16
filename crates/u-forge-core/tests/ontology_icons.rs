use anyhow::Result;
use serde_json::json;
use std::fs;
use tempfile::tempdir;
use u_forge_core::schema::package::{Assets, Candidate, Origin, ResolvedIcon, load_chain};

const PEAK: [[u8; 2]; 3] = [[0, 255], [128, 0], [255, 255]];

fn draft() -> Candidate {
    let mut draft = Candidate::initial("skies");
    for label in ["cloudwright", "town"] {
        draft.definitions.insert(
            label.into(),
            json!({
                "name":format!("add_{label}"),
                "properties":{"altitude":{"type":"number", "required":true}}
            }),
        );
    }
    draft.assets.polygons.insert("peak".into(), PEAK.into());
    draft
}

// Nine rows of nine pixels, bit x in row y. Sample each scaled line once
// per pixel on its longer axis, including the closing segment.
fn raster(icon: ResolvedIcon<'_>) -> [u16; 9] {
    let mut rows = [0; 9];
    let scale = |p: &[u8; 2]| p.map(|v| (i32::from(v) * 8 + 127) / 255);
    let mut from = scale(icon.points.last().unwrap());
    for to in icon.points.iter().map(scale) {
        let steps = (from[0] - to[0]).abs().max((from[1] - to[1]).abs()).max(1);
        for i in 0..=steps {
            let pixel = |axis: usize| {
                ((from[axis] * (steps - i) + to[axis] * i + steps / 2) / steps) as usize
            };
            rows[pixel(1)] |= 1 << pixel(0);
        }
        from = to;
    }
    rows
}

#[test]
fn render_custom_and_legacy_icons_before_and_after_portable_rebinding() -> Result<()> {
    let loose = tempdir()?;
    for (label, source) in draft().definitions {
        fs::write(
            loose.path().join(format!("{label}.json")),
            source.to_string(),
        )?;
    }
    let legacy = Candidate::legacy("skies", loose.path())?;
    loose.close()?;
    assert!(legacy.source().assets.icons.is_empty());
    assert_eq!(legacy.resolve_icon("cloudwright"), ResolvedIcon::FALLBACK);
    assert_eq!(legacy.resolve_icon("unknown"), ResolvedIcon::FALLBACK);
    let diamond = raster(legacy.resolve_icon("town"));
    assert_eq!(diamond, [16, 40, 68, 130, 257, 130, 68, 40, 16]);

    let mut with_icons = legacy.successor()?;
    with_icons
        .assets
        .polygons
        .insert("peak.v1".into(), PEAK.into());
    let square = [[0, 0], [255, 0], [255, 255], [0, 255]];
    with_icons
        .assets
        .polygons
        .insert("keep".into(), square.into());
    with_icons.set_icon("cloudwright", Some("peak.v1"))?;
    let first = with_icons.validate(Some(&legacy))?;
    let peak = first.resolve_icon("cloudwright");
    assert_eq!(peak.key, Some("peak.v1"));
    assert_eq!(peak.points, PEAK);
    let triangle = raster(peak);
    assert_eq!(triangle[0], 1 << 4);
    assert_eq!(triangle[4], (1 << 2) | (1 << 6));
    assert_eq!(triangle[8], 511);
    assert_eq!(raster(first.resolve_icon("town")), diamond);

    let mut changed = first.successor()?;
    assert_eq!(
        changed.set_icon("cloudwright", Some("keep"))?.as_deref(),
        Some("peak.v1")
    );
    let next = changed.validate(Some(&first))?;
    let keep = raster(next.resolve_icon("cloudwright"));
    assert_eq!(keep, [511, 257, 257, 257, 257, 257, 257, 257, 511]);
    assert_eq!(raster(next.resolve_icon("town")), diamond);

    let out = tempdir()?;
    let copied = tempdir()?;
    for release in [&legacy, &first, &next] {
        let file = release.publish(out.path())?;
        fs::copy(&file, copied.path().join(file.file_name().unwrap()))?;
    }
    out.close()?;
    let history = load_chain(copied.path(), "skies", 3)?;
    let [base, before, after] = history.as_slice() else {
        panic!("expected three releases")
    };
    assert_eq!(before.identity(), first.identity());
    assert_eq!(after.identity(), next.identity());
    assert_eq!(before.resolve_icon("cloudwright"), peak);
    assert_eq!(raster(before.resolve_icon("cloudwright")), triangle);
    let rebound = after.resolve_icon("cloudwright");
    assert_eq!(rebound.key, Some("keep"));
    assert_eq!(rebound.points, square);
    assert_eq!(raster(rebound), keep);
    for release in [before, after] {
        assert_eq!(release.resolve_icon("town"), ResolvedIcon::FALLBACK);
        assert_eq!(raster(release.resolve_icon("town")), diamond);
        assert!(base.matches_legacy(release.definition()));
        assert!(
            matches!(&release.source().origin, Origin::Upgrade { rules, .. } if rules.is_empty())
        );
    }
    Ok(())
}

#[test]
fn broken_bindings_are_not_fallbacks() -> Result<()> {
    let mut draft = draft();
    draft.set_icon("cloudwright", Some("peak"))?;
    assert!(draft.set_icon("cloudwright", Some("gone")).is_err());
    assert!(draft.set_icon("typo", Some("peak")).is_err());
    assert_eq!(draft.assets.icons["cloudwright"], "peak");
    assert_eq!(
        draft.set_icon("cloudwright", None)?.as_deref(),
        Some("peak")
    );
    assert!(draft.assets.icons.is_empty());

    for (object, key, message) in [
        ("cloudwright", "gone", "Missing icon 'gone'"),
        ("typo", "peak", "unknown object 'typo'"),
    ] {
        let mut edited = draft.clone();
        edited.assets.icons.insert(object.into(), key.into());
        assert!(
            edited
                .validate(None)
                .unwrap_err()
                .to_string()
                .contains(message)
        );
    }
    Ok(())
}

#[test]
fn reject_non_vector_payloads_and_out_of_range_coordinates() {
    for polygon in [
        json!("<svg><script/></svg>"),
        json!({"href":"https://example.org/a.svg"}),
        json!([[0, 0], [255, 0], [128]]),
        json!([[0, 0], [256, 0], [128, 255]]),
        json!([[0, 0], [255, 0], [-1, 255]]),
    ] {
        let assets = json!({"icons":{}, "polygons":{"peak":polygon}});
        assert!(serde_json::from_value::<Assets>(assets).is_err());
    }
}

#[test]
fn bound_the_entire_asset_library_including_unused_polygons() -> Result<()> {
    for key in [
        "",
        ".",
        "..",
        "../outside",
        "https://host",
        "a/b",
        &"a".repeat(81),
    ] {
        let mut bad = draft();
        bad.assets.polygons.insert(key.into(), PEAK.into());
        assert!(bad.validate(None).unwrap_err().to_string().contains("key"));
    }
    for points in [
        PEAK[..2].to_vec(),
        vec![[0, 0]; 3],
        vec![[0, 0], [128, 128], [255, 255]],
        PEAK.into_iter().cycle().take(257).collect(),
    ] {
        let mut bad = draft();
        bad.assets.polygons.insert("unused".into(), points);
        assert!(
            bad.validate(None)
                .unwrap_err()
                .to_string()
                .contains("unused")
        );
    }
    let mut full = draft();
    full.assets
        .polygons
        .insert("a".repeat(80), PEAK.into_iter().cycle().take(256).collect());
    for i in 2..1024 {
        full.assets.polygons.insert(i.to_string(), PEAK.into());
    }
    full.clone().validate(None)?;
    full.assets.polygons.insert("extra".into(), PEAK.into());
    assert!(
        full.validate(None)
            .unwrap_err()
            .to_string()
            .contains("1024")
    );
    let mut many = draft();
    many.assets.icons = (0..4097).map(|i| (i.to_string(), "peak".into())).collect();
    assert!(
        many.validate(None)
            .unwrap_err()
            .to_string()
            .contains("4096")
    );
    Ok(())
}
