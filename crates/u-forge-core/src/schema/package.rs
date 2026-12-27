//! Editable external declarations, separate from the merged runtime schema.
//! See `docs/ontology-packages.md` for the format and publication contract.
mod icons;
mod store;
pub use icons::ResolvedIcon;
pub(crate) use icons::WORLD_SCHEMA;
pub(crate) use store::decode_release;
pub use store::load_chain;

use super::{
    EffectiveOntology, PropertySchema, PropertyType, SchemaDefinition, SchemaIngestion, compiled,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub ontology: String,
    pub version: u32,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Origin {
    Legacy,
    Initial,
    /// Self-contained world rules. History before this version is not required.
    Snapshot,
    Upgrade {
        predecessor: Identity,
        rules: Vec<Rule>,
    },
}

/// Top-level property operations only. Never applied by the package reader.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Rule {
    DefaultIfAbsent {
        object: String,
        field: String,
        value: Value,
    },
    Rename {
        object: String,
        from: String,
        to: String,
    },
}

/// Asset IDs are local map keys, never filesystem paths. A vector is a closed
/// polygon in a 0..=255 square. See [`Release::resolve_icon`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assets {
    pub icons: BTreeMap<String, String>,
    pub polygons: BTreeMap<String, Vec<[u8; 2]>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub format: u32,
    pub ontology: String,
    pub version: u32,
    pub origin: Origin,
    /// Internal object label -> complete external schema (including action name).
    pub definitions: BTreeMap<String, Value>,
    pub assets: Assets,
}

/// Only constructed by validating against the exact previous release.
#[derive(Debug)]
pub struct Release {
    identity: Identity,
    source: Candidate,
    definition: SchemaDefinition,
}

impl Release {
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
    pub fn source(&self) -> &Candidate {
        &self.source
    }
    pub fn definition(&self) -> &SchemaDefinition {
        &self.definition
    }

    /// Compare the imported namespace's rules, not its generated ID, path or
    /// timestamps. This does not establish provenance or check other bindings.
    pub fn matches_legacy(&self, installed: &SchemaDefinition) -> bool {
        let mut objects = installed.object_types.clone();
        for object in objects.values_mut() {
            object.sort_memberships();
        }
        matches!(self.source.origin, Origin::Legacy)
            && installed.name == self.definition.name
            && installed.metadata == self.definition.metadata
            && installed.edge_types == self.definition.edge_types
            && objects == self.definition.object_types
    }

    /// Flatten a managed release for an editable world, without migration history.
    pub(crate) fn snapshot(&self) -> Result<Self> {
        let mut source = self.source.clone();
        source.origin = Origin::Snapshot;
        source.validate(None)
    }

    pub fn successor(&self) -> Result<Candidate> {
        Ok(Candidate {
            version: self
                .identity
                .version
                .checked_add(1)
                .context("Release version exhausted")?,
            origin: Origin::Upgrade {
                predecessor: self.identity.clone(),
                rules: vec![],
            },
            ..self.source.clone()
        })
    }
}

impl Candidate {
    pub fn initial(ontology: impl Into<String>) -> Self {
        Self {
            format: FORMAT,
            ontology: ontology.into(),
            version: 1,
            origin: Origin::Initial,
            definitions: BTreeMap::new(),
            assets: Assets::default(),
        }
    }

    /// Read all loose inputs selected by the existing directory reader, not
    /// just those surviving a merge. Never write to the input directory.
    pub fn legacy(ontology: impl Into<String>, directory: &Path) -> Result<Release> {
        let mut candidate = Self {
            origin: Origin::Legacy,
            ..Self::initial(ontology)
        };
        for path in SchemaIngestion::list_schema_files(directory)? {
            let mut read = || -> Result<_> {
                let (label, source) = SchemaIngestion::legacy_source(&fs::read_to_string(&path)?)?;
                ensure!(
                    candidate
                        .definitions
                        .insert(label.clone(), source)
                        .is_none(),
                    "Duplicate object type '{label}'"
                );
                Ok(())
            };
            read().with_context(|| format!("Invalid legacy schema {}", path.display()))?;
        }
        candidate.validate(None)
    }

    fn check_property(&self, property: &PropertySchema) -> Result<()> {
        if let Some(target) = property
            .relationship
            .as_ref()
            .and_then(|r| r.target_type.as_ref())
        {
            ensure!(
                self.definitions.contains_key(target),
                "Unknown relationship target '{target}'"
            );
        }
        let mut kind = &property.property_type;
        while let PropertyType::Array(item) = kind {
            kind = item;
        }
        match kind {
            PropertyType::Reference(target) => ensure!(
                self.definitions.contains_key(target),
                "Unknown reference target '{target}'"
            ),
            PropertyType::Object(fields) => {
                for (field, nested) in fields {
                    self.check_property(nested)
                        .with_context(|| format!("Nested field '{field}'"))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn validate(self, previous: Option<&Release>) -> Result<Release> {
        ensure!(
            self.format == FORMAT,
            "Unsupported ontology package format {}",
            self.format
        );
        check_id(&self.ontology)?;
        ensure!(!self.definitions.is_empty(), "Release has no definitions");
        let mut definition = SchemaDefinition::new(
            "imported_schemas".into(),
            self.version.to_string(),
            self.ontology.clone(),
        );
        for (label, declaration) in &self.definitions {
            let object = SchemaIngestion::source_object(declaration, &mut definition)
                .with_context(|| format!("Invalid definition '{label}'"))?;
            ensure!(
                object.name == *label,
                "Definition '{label}' declares '{}'",
                object.name
            );
            definition.add_object_type(label.clone(), object);
        }
        for (label, object) in &definition.object_types {
            for (field, property) in &object.properties {
                self.check_property(property)
                    .with_context(|| format!("Invalid target in {label}.{field}"))?;
            }
        }
        SchemaIngestion::add_relationship_edge_types(&mut definition);
        EffectiveOntology::new(vec![definition.clone()])?;
        self.validate_icons()?;
        match (&self.origin, previous) {
            (Origin::Initial | Origin::Legacy, None) => {
                ensure!(self.version == 1, "Root release must be version 1")
            }
            (Origin::Snapshot, None) => {
                ensure!(self.version > 0, "Expected a positive schema version")
            }
            (Origin::Upgrade { predecessor, rules }, Some(old)) => {
                ensure!(
                    predecessor == old.identity()
                        && predecessor.ontology == self.ontology
                        && predecessor.version.checked_add(1) == Some(self.version),
                    "Incorrect predecessor for {} v{}: declared {predecessor:?}, supplied {:?}",
                    self.ontology,
                    self.version,
                    old.identity()
                );
                validate_rules(rules, old.definition(), &definition)?;
            }
            _ => anyhow::bail!(
                "Missing or unexpected predecessor for {} v{}",
                self.ontology,
                self.version
            ),
        }
        let identity = Identity {
            ontology: self.ontology.clone(),
            version: self.version,
            sha256: format!("{:x}", Sha256::digest(canonical(&self)?)),
        };
        Ok(Release {
            identity,
            source: self,
            definition,
        })
    }
}

fn check_id(id: &str) -> Result<()> {
    ensure!(
        (1..=80).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "Invalid ontology ID '{id}': use 1..80 lowercase ASCII letters, digits or hyphens"
    );
    Ok(())
}

fn canonical(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut json = serde_json::to_value(value)?;
    // Independent of feature unification with serde_json/preserve_order.
    json.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&json)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// A migration default rejected by the target property's validator.
#[derive(Debug, thiserror::Error)]
#[error("Invalid default for {object}.{field}: {message}")]
pub struct InvalidDefault {
    pub object: String,
    pub field: String,
    pub message: String,
}

fn validate_rules(rules: &[Rule], old: &SchemaDefinition, new: &SchemaDefinition) -> Result<()> {
    let mut sources = BTreeSet::new();
    let mut targets = BTreeSet::new();
    for rule in rules {
        let (object, field) = match rule {
            Rule::DefaultIfAbsent { object, field, .. } => (object, field),
            Rule::Rename { object, to, .. } => (object, to),
        };
        let before = old
            .object_types
            .get(object)
            .with_context(|| format!("Unknown source type '{object}'"))?;
        let after = new
            .object_types
            .get(object)
            .with_context(|| format!("Unknown target type '{object}'"))?;
        let target = after
            .properties
            .get(field)
            .with_context(|| format!("Unknown target {object}.{field}"))?;
        ensure!(
            field != "name" && targets.insert((object, field)),
            "Reserved or repeated target {object}.{field}"
        );
        match rule {
            Rule::DefaultIfAbsent { value, .. } => {
                let fields = [(field.clone(), target.clone())].into();
                let validator = compiled::compile(&fields, &[])?;
                if let Err(error) = validator.validate(&json!({(field): value})) {
                    return Err(InvalidDefault {
                        object: object.clone(),
                        field: field.clone(),
                        message: error.to_string(),
                    }
                    .into());
                }
            }
            Rule::Rename { from, .. } => {
                ensure!(
                    from != "name"
                        && before.properties.contains_key(from)
                        && !before.properties.contains_key(field)
                        && !after.properties.contains_key(from)
                        && sources.insert((object, from)),
                    "Invalid or conflicting rename {object}.{from} -> {field}"
                );
            }
        }
    }
    Ok(())
}
