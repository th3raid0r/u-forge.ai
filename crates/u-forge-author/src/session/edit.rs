use super::*;
use anyhow::{Context, Result, bail};
use serde_json::Map;
use u_forge_core::schema::package::{Origin, Rule};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub draft: Uuid,
    pub change: Change,
}

/// Work on external declarations, never the lossy compiled projection.
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Object {
        object: String,
        declaration: Map<String, Value>,
    },
    RemoveObject {
        object: String,
    },
    Property {
        object: String,
        field: String,
        declaration: Map<String, Value>,
    },
    RemoveProperty {
        object: String,
        field: String,
    },
    /// Replace or clear the relationship on an existing property.
    Relationship {
        object: String,
        field: String,
        declaration: Option<Map<String, Value>>,
    },
    Icon {
        object: String,
        key: Option<String>,
        points: Option<Vec<[u8; 2]>>,
    },
    /// Replace all predecessor rules (default_if_absent or rename).
    Rules {
        #[schemars(with = "Vec<Map<String, Value>>")]
        rules: Vec<Rule>,
    },
}

fn properties<'a>(
    candidate: &'a mut Candidate,
    object: &str,
) -> Result<&'a mut Map<String, Value>> {
    candidate
        .definitions
        .get_mut(object)
        .and_then(|d| d.get_mut("properties"))
        .and_then(Value::as_object_mut)
        .with_context(|| format!("Missing properties on {object}"))
}

impl Change {
    pub(super) fn apply(self, candidate: &mut Candidate) -> Result<()> {
        match self {
            Self::Object {
                object,
                declaration,
            } => {
                candidate.definitions.insert(object, declaration.into());
            }
            Self::RemoveObject { object } => {
                candidate
                    .definitions
                    .remove(&object)
                    .context("Unknown type")?;
                candidate.set_icon(&object, None)?;
            }
            Self::Property {
                object,
                field,
                declaration,
            } => {
                properties(candidate, &object)?.insert(field, declaration.into());
            }
            Self::RemoveProperty { object, field } => {
                properties(candidate, &object)?
                    .remove(&field)
                    .context("Unknown field")?;
            }
            Self::Relationship {
                object,
                field,
                declaration,
            } => {
                let property = properties(candidate, &object)?
                    .get_mut(&field)
                    .and_then(Value::as_object_mut)
                    .with_context(|| format!("Missing declaration for {object}.{field}"))?;
                if let Some(value) = declaration {
                    property.insert("relationship".into(), value.into());
                } else {
                    property.remove("relationship");
                }
            }
            Self::Icon {
                object,
                key,
                points,
            } => {
                if let Some(points) = points {
                    let key = key.as_ref().context("Polygon requires a key")?;
                    candidate.assets.polygons.insert(key.clone(), points);
                }
                candidate.set_icon(&object, key.as_deref())?;
            }
            Self::Rules { rules } => {
                let Origin::Upgrade { rules: current, .. } = &mut candidate.origin else {
                    bail!("Not a successor")
                };
                *current = rules;
            }
        }
        Ok(())
    }
}
