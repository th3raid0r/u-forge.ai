use super::{Candidate, Release};
use anyhow::{Result, ensure};

const MAX_BINDINGS: usize = 4096;
const MAX_POLYGONS: usize = 1024;

/// One closed outline in package coordinates. No renderer or I/O required.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedIcon<'a> {
    /// Local polygon key, or `None` for the built-in diamond.
    pub key: Option<&'a str>,
    pub points: &'a [[u8; 2]],
}

impl ResolvedIcon<'static> {
    /// Also usable for loose schemas without a package.
    pub const FALLBACK: Self = Self {
        key: None,
        points: &[[128, 0], [255, 128], [128, 255], [0, 128]],
    };
}

// Only desktop definition snapshots carry this display metadata. Never
// change package compilation, migration identity, or the objects' lore.
const CANVAS_ICON: &str = "u-forge.canvas.icon";

impl crate::schema::ObjectTypeSchema {
    pub fn canvas_icon(&self) -> Option<Vec<[u8; 2]>> {
        let points: Vec<_> = serde_json::from_str(self.metadata.get(CANVAS_ICON)?).ok()?;
        ((3..=256).contains(&points.len()) && spans_plane(&points)).then_some(points)
    }
}

pub(crate) const WORLD_SCHEMA: &str = "world_schema";

impl Release {
    pub(crate) fn canvas_definition(&self) -> Result<crate::schema::SchemaDefinition> {
        let mut schema = self.definition().clone();
        // The compiled form loses source declarations. Keep the selected rules
        // in the world so a later file edit cannot change what we export.
        if matches!(self.source().origin, super::Origin::Snapshot) {
            schema
                .metadata
                .insert(WORLD_SCHEMA.into(), serde_json::to_string(self.source())?);
        }
        for (label, object) in &mut schema.object_types {
            let icon = self.resolve_icon(label);
            if icon.key.is_some() {
                object
                    .metadata
                    .insert(CANVAS_ICON.to_owned(), serde_json::to_string(icon.points)?);
            }
        }
        Ok(schema)
    }

    /// Resolve an internal object label in this release only. Unknown and
    /// unbound types share the fallback; dangling bindings fail validation.
    pub fn resolve_icon(&self, object: &str) -> ResolvedIcon<'_> {
        let assets = &self.source.assets;
        match assets.icons.get(object) {
            Some(key) => ResolvedIcon {
                key: Some(key),
                points: &assets.polygons[key],
            },
            None => ResolvedIcon::FALLBACK,
        }
    }
}

impl Candidate {
    /// Bind an existing polygon or clear the binding. Returns the old key.
    /// Polygon contents (including unused assets) are checked at validation.
    pub fn set_icon(&mut self, object: &str, key: Option<&str>) -> Result<Option<String>> {
        let Some(key) = key else {
            return Ok(self.assets.icons.remove(object));
        };
        self.check_binding(object, key)?;
        ensure!(
            self.assets.icons.len() < MAX_BINDINGS || self.assets.icons.contains_key(object),
            "At most {MAX_BINDINGS} icon bindings allowed"
        );
        Ok(self.assets.icons.insert(object.into(), key.into()))
    }

    fn check_binding(&self, object: &str, key: &str) -> Result<()> {
        check_key(key)?;
        ensure!(object.len() <= 256, "Icon label exceeds 256 bytes");
        ensure!(
            self.definitions.contains_key(object),
            "Icon for unknown object '{object}'"
        );
        ensure!(
            self.assets.polygons.contains_key(key),
            "Missing icon '{key}' for '{object}'"
        );
        Ok(())
    }

    pub(super) fn validate_icons(&self) -> Result<()> {
        ensure!(
            self.assets.icons.len() <= MAX_BINDINGS,
            "At most {MAX_BINDINGS} icon bindings allowed"
        );
        ensure!(
            self.assets.polygons.len() <= MAX_POLYGONS,
            "At most {MAX_POLYGONS} icon polygons allowed"
        );
        for (object, key) in &self.assets.icons {
            self.check_binding(object, key)?;
        }
        for (key, points) in &self.assets.polygons {
            check_key(key)?;
            ensure!(
                (3..=256).contains(&points.len()),
                "Invalid polygon '{key}': expected 3..=256 points"
            );
            ensure!(
                spans_plane(points),
                "Invalid polygon '{key}': expected three non-collinear points"
            );
        }
        Ok(())
    }
}

fn check_key(key: &str) -> Result<()> {
    ensure!(
        (1..=80).contains(&key.len()),
        "Polygon key must be 1..=80 bytes"
    );
    ensure!(
        !matches!(key, "." | "..")
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
        "Invalid polygon key '{key}': use ASCII letters, digits, '-', '_' or '.', except '.' and '..'"
    );
    Ok(())
}

// A nonzero cross product rules out a dot or line without rejecting
// self-crossing outlines whose signed areas cancel.
fn spans_plane(points: &[[u8; 2]]) -> bool {
    let [x, y] = points[0].map(i32::from);
    let Some(second) = points.iter().find(|p| **p != points[0]) else {
        return false;
    };
    let [a, b] = second.map(i32::from);
    points.iter().any(|p| {
        let [u, v] = p.map(i32::from);
        (a - x) * (v - y) != (b - y) * (u - x)
    })
}
