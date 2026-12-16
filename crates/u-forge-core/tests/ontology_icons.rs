use anyhow::Result;
use serde_json::json;
use u_forge_core::schema::package::{Assets, Candidate};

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
    for key in ["", "../outside", "https://host", "a/b", &"a".repeat(81)] {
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
