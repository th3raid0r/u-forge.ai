//! Exact edits for a bound GM turn. A version guards the read that selected
//! the fact; GraphEdit then guards the interval from preparation to commit.
use super::*;
use serde_json::Value;
use std::collections::BTreeMap;
use u_forge_core::schema::Visibility;
use u_forge_core::{EdgeAnchor, EdgeKey, GraphEdit};

type Version = [u8; 32];
type Metadata = BTreeMap<String, String>;

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Anchor {
    collection: String,
    key: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Endpoint {
    id: String,
    // Explicit null selects the owner. Never infer a selector from its peers.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    anchor: Option<Anchor>,
}

impl Endpoint {
    fn id(&self) -> Result<ObjectId, &'static str> {
        ObjectId::parse_str(&self.id).map_err(|_| "Use a complete endpoint UUID.")
    }

    fn anchor(&self) -> Option<Box<EdgeAnchor>> {
        self.anchor
            .as_ref()
            .map(|a| Box::new(EdgeAnchor::new(&a.collection, &a.key)))
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Relationship {
    from: Endpoint,
    to: Endpoint,
    edge_type: String,
}

impl Relationship {
    fn edge(&self) -> Result<Edge, &'static str> {
        let mut edge = Edge::new(
            self.from.id()?,
            self.to.id()?,
            EdgeType::new(&self.edge_type),
        );
        edge.from_anchor = self.from.anchor();
        edge.to_anchor = self.to.anchor();
        Ok(edge)
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum VisibilityChoice {
    Public,
    Private,
    Default,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ExactEdit {
    Patch {
        id: String,
        version: Version,
        path: String,
        value: Value,
    },
    Replace {
        id: String,
        version: Version,
        properties: serde_json::Map<String, Value>,
    },
    Visibility {
        id: String,
        version: Version,
        property: String,
        value: VisibilityChoice,
    },
    Link {
        edge: Relationship,
        metadata: Option<Metadata>,
        weight: Option<f32>,
    },
    Update {
        edge: Relationship,
        version: Version,
        metadata: Option<Metadata>,
        weight: Option<f32>,
    },
    Move {
        edge: Relationship,
        version: Version,
        to: Endpoint,
        metadata: Option<Metadata>,
    },
    Unlink {
        edge: Relationship,
        version: Version,
    },
}

fn existing(edit: &GraphEdit, key: &EdgeKey) -> Option<Edge> {
    edit.original()?.edges().get(key).cloned()
}

fn guarded(edit: &GraphEdit, key: &EdgeKey, version: Version) -> Result<Edge, &'static str> {
    let old = existing(edit, key).ok_or("Link missing. Check the endpoints and anchors.")?;
    if old
        .revision_digest()
        .map_err(|_| "Could not verify the link version.")?
        != version
    {
        return Err("Link changed. Read its current version before editing.");
    }
    Ok(old)
}

fn put(
    edit: &mut GraphEdit,
    mut edge: Edge,
    weight: Option<f32>,
    metadata: Option<Metadata>,
) -> Result<(), &'static str> {
    if let Some(weight) = weight {
        if !(0.0..=1.0).contains(&weight) {
            return Err("Use a link weight between 0 and 1.");
        }
        edge.weight = weight;
    }
    if let Some(metadata) = metadata {
        // Legacy rows can carry opaque data, but may not author undeclared fields.
        if let Some(selected) = edit.ontology().edge(edge.edge_type.as_str())
            && selected.definition.rule.is_none()
            && metadata
                .keys()
                .any(|key| !selected.definition.properties.contains_key(key))
        {
            return Err("Use only metadata fields declared for this link.");
        }
        edge.metadata = metadata.into_iter().collect();
    }
    edit.edges.push(EdgeEdit::Put(edge));
    Ok(())
}

impl ExactEdit {
    fn subject(&self) -> Result<ObjectId, &'static str> {
        match self {
            Self::Patch { id, .. } | Self::Replace { id, .. } | Self::Visibility { id, .. } => {
                ObjectId::parse_str(id).map_err(|_| "Use a complete item UUID.")
            }
            Self::Link { edge, .. }
            | Self::Update { edge, .. }
            | Self::Move { edge, .. }
            | Self::Unlink { edge, .. } => edge.from.id(),
        }
    }

    fn apply(self, edit: &mut GraphEdit) -> Result<(), &'static str> {
        if let Self::Patch { version, .. }
        | Self::Replace { version, .. }
        | Self::Visibility { version, .. } = &self
            && edit
                .node
                .revision_digest()
                .map_err(|_| "Could not verify the item version.")?
                != *version
        {
            return Err(crate::report::ITEM_CHANGED);
        }
        match self {
            Self::Patch { path, value, .. } => {
                if !path.starts_with('/')
                    || path.split('~').skip(1).any(|s| !s.starts_with(['0', '1']))
                {
                    return Err("Use a valid property path starting with /.");
                }
                *edit
                    .node
                    .properties
                    .pointer_mut(&path)
                    .ok_or("Property missing. Add it to the original item before patching.")? =
                    value;
            }
            Self::Replace { properties, .. } => edit.node.properties = Value::Object(properties),
            Self::Visibility {
                property, value, ..
            } => {
                // After Clear Schema, Details can still reset a stored choice
                // but there is no declaration on which to make a new one.
                let node = &edit.node;
                let declared = edit
                    .ontology()
                    .object(&node.object_type, node.schema_name.as_deref())
                    .is_some_and(|schema| schema.definition.properties.contains_key(&property));
                let reset_existing = matches!(value, VisibilityChoice::Default)
                    && node.visibility_overrides.contains_key(&property);
                if !declared && !reset_existing {
                    return Err("Choose a property declared on this item type.");
                }
                let visibility = match value {
                    VisibilityChoice::Public => Visibility::Public,
                    VisibilityChoice::Private => Visibility::Private,
                    VisibilityChoice::Default => {
                        edit.node.visibility_overrides.remove(&property);
                        return Ok(());
                    }
                };
                edit.node.visibility_overrides.insert(property, visibility);
            }
            Self::Link {
                edge,
                weight,
                metadata,
            } => {
                let edge = edge.edge()?;
                if existing(edit, &EdgeKey::from(&edge)).is_some() {
                    return Err("This link exists. Read it before updating.");
                }
                put(edit, edge, weight, metadata)?;
            }
            Self::Update {
                edge,
                version,
                weight,
                metadata,
            } => {
                if weight.is_none() && metadata.is_none() {
                    return Err("Supply a new weight or metadata for this link.");
                }
                let old = guarded(edit, &EdgeKey::from(&edge.edge()?), version)?;
                put(edit, old, weight, metadata)?;
            }
            Self::Move {
                edge,
                version,
                to,
                metadata,
            } => {
                let key = EdgeKey::from(&edge.edge()?);
                let mut old = guarded(edit, &key, version)?;
                old.to = to.id()?;
                old.to_anchor = to.anchor();
                if existing(edit, &EdgeKey::from(&old)).is_some() {
                    return Err("A link to this destination already exists.");
                }
                if metadata.is_none()
                    && edit
                        .ontology()
                        .edge(old.edge_type.as_str())
                        .and_then(|e| e.definition.rule.as_ref())
                        .is_some_and(|rule| rule.disclosure.is_some())
                {
                    return Err(
                        "Review and supply the message metadata before moving a disclosure.",
                    );
                }
                edit.edges.push(EdgeEdit::Remove(key));
                put(edit, old, None, metadata)?;
            }
            Self::Unlink { edge, version } => {
                let key = EdgeKey::from(&edge.edge()?);
                guarded(edit, &key, version)?;
                edit.edges.push(EdgeEdit::Remove(key));
            }
        }
        Ok(())
    }
}

impl UpsertNodeTool {
    pub(crate) async fn edit(
        &self,
        args: ExactEdit,
        call: u64,
    ) -> Result<MutationOutcome, ToolError> {
        let operation = match &args {
            ExactEdit::Patch { .. } => WriteOperation::Patch,
            ExactEdit::Replace { .. } => WriteOperation::Replace,
            ExactEdit::Visibility { .. } => WriteOperation::Visibility,
            ExactEdit::Link { .. } => WriteOperation::Link,
            ExactEdit::Update { .. } => WriteOperation::UpdateLink,
            ExactEdit::Move { .. } => WriteOperation::Move,
            ExactEdit::Unlink { .. } => WriteOperation::Unlink,
        };
        let attempt = attempt(self.deferred.as_ref(), operation, Some(call));
        let request = issue(self.deferred.as_ref(), None, "edit", &args)?;
        if let Some(saved) = attempt.lookup(&self.graph, &request).map_err(no_write)? {
            self.advance_selection(&request, &saved);
            return Ok(replay(
                &self.graph,
                &self.queue,
                saved,
                "",
                self.deferred.as_ref(),
            ));
        }
        let subject = args
            .subject()
            .inspect_err(|reason| attempt.refuse(reason))
            .map_err(no_write)?;
        let mut edit = self
            .graph
            .begin_patch(subject)
            .inspect_err(|_| attempt.refuse("Check that the item still exists."))
            .map_err(no_write)?;
        if let Some(run) = &self.deferred {
            run.check_revision(&edit)
                .inspect_err(|_| attempt.refuse(crate::report::RULES_CHANGED))
                .map_err(no_write)?;
        }
        args.apply(&mut edit)
            .inspect_err(|reason| attempt.refuse(reason))
            .map_err(no_write)?;
        self.commit(&request, &edit, "", &attempt).await
    }
}
