use crate::{Issue, Workspace};
use serde::{Deserialize, Serialize};
use u_forge_core::{EdgeTypeSchema, ObjectTypeSchema, schema::IdField};

const PAGE_SIZE: usize = 32;

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_offset: Option<usize>,
}

pub(crate) fn page<T>(items: impl Iterator<Item = T>, offset: usize) -> Page<T> {
    let mut rest = items.skip(offset);
    let items = rest.by_ref().take(PAGE_SIZE).collect();
    let next_offset = rest.next().map(|_| offset + PAGE_SIZE);
    Page { items, next_offset }
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Types {
    #[serde(default)]
    pub offset: usize,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Type {
    Object { name: String, icon: Option<String> },
    Edge { name: String },
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Describe {
    pub object_type: String,
}

#[derive(Debug, Serialize)]
pub struct ObjectDescription {
    pub definition: ObjectTypeSchema,
    pub required_in_properties: Vec<String>,
    /// Exact rules in which this type participates. Inspect each with relationship.
    pub incoming_rules: Vec<String>,
    pub outgoing_rules: Vec<String>,
    pub icon: Option<String>,
    pub points: Vec<[u8; 2]>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Relationship {
    pub edge_type: String,
}

#[derive(Debug, Serialize)]
pub struct RelationshipDescription {
    pub definition: EdgeTypeSchema,
    pub directed_pairs: Vec<IdField>,
    pub anchored_pairs: Vec<AnchoredPair>,
}

#[derive(Debug, Serialize)]
pub struct AnchoredPair {
    pub source: Endpoint,
    pub target: Endpoint,
}

#[derive(Debug, Serialize)]
pub struct Endpoint {
    pub object_type: String,
    pub collection: Option<String>,
    pub key_field: Option<String>,
    pub retired_field: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Targets {
    pub source_type: String,
    pub edge_type: String,
    #[serde(default)]
    pub offset: usize,
}

fn unknown(kind: &str, name: &str) -> Issue {
    Issue::new(
        "unknown_type",
        format!("Unknown {kind} type {name:?}; list types first"),
    )
}

impl Workspace {
    pub fn types(&self, request: Types) -> Page<Type> {
        let view = self.graph.ontology();
        let objects = view.object_names().map(|name| Type::Object {
            name: name.to_owned(),
            icon: self.release.resolve_icon(name).key.map(str::to_owned),
        });
        let edges = view.edge_names().map(|name| Type::Edge {
            name: name.to_owned(),
        });
        page(objects.chain(edges), request.offset)
    }

    pub fn describe(&self, request: Describe) -> Result<ObjectDescription, Issue> {
        let view = self.graph.ontology();
        let object = view
            .object(&request.object_type, None)
            .ok_or_else(|| unknown("object", &request.object_type))?;
        let icon = self.release.resolve_icon(&request.object_type);
        let mut incoming_rules = Vec::new();
        let mut outgoing_rules = Vec::new();
        for name in view.edge_names() {
            let Some(rule) = view
                .edge(name)
                .and_then(|edge| edge.definition.rule.as_ref())
            else {
                continue;
            };
            if rule.endpoints.contains_key(&request.object_type) {
                outgoing_rules.push(name.to_owned());
            }
            if rule
                .endpoints
                .values()
                .flatten()
                .any(|p| p.target_type == request.object_type)
            {
                incoming_rules.push(name.to_owned());
            }
        }
        Ok(ObjectDescription {
            incoming_rules,
            outgoing_rules,
            definition: object.definition.clone(),
            required_in_properties: object
                .definition
                .required_in_properties()
                .cloned()
                .collect(),
            icon: icon.key.map(str::to_owned),
            points: icon.points.to_vec(),
        })
    }

    pub fn relationship(&self, request: Relationship) -> Result<RelationshipDescription, Issue> {
        let view = self.graph.ontology();
        let edge = view
            .edge(&request.edge_type)
            .ok_or_else(|| unknown("edge", &request.edge_type))?;
        // Core requires both owners in the selected edge namespace. Only
        // project its validated declarations; never combine endpoint sets.
        let objects = &edge.schema.object_types;
        let endpoint = |name: &str, collection: &Option<String>| {
            let anchor = collection.as_ref().map(|c| &objects[name].anchors[c]);
            Endpoint {
                object_type: name.to_owned(),
                collection: collection.clone(),
                key_field: anchor.map(|a| a.key.clone()),
                retired_field: anchor.and_then(|a| a.retired.clone()),
            }
        };
        let mut anchored_pairs = Vec::new();
        if let Some(rule) = &edge.definition.rule {
            for (source, pairs) in &rule.endpoints {
                for pair in pairs {
                    if pair.source_collection.is_some() || pair.target_collection.is_some() {
                        anchored_pairs.push(AnchoredPair {
                            source: endpoint(source, &pair.source_collection),
                            target: endpoint(&pair.target_type, &pair.target_collection),
                        });
                    }
                }
            }
        }
        for (source, object) in objects {
            for rule in &object.anchored_edges {
                if rule.edge_type == request.edge_type {
                    anchored_pairs.push(AnchoredPair {
                        source: endpoint(source, &rule.source_collection),
                        target: endpoint(&rule.target_type, &rule.target_collection),
                    });
                }
            }
        }
        anchored_pairs.sort_by(|a, b| a.source.object_type.cmp(&b.source.object_type));
        Ok(RelationshipDescription {
            anchored_pairs,
            definition: edge.definition.clone(),
            directed_pairs: edge.pairs.to_vec(),
        })
    }

    pub fn targets(&self, request: Targets) -> Result<Page<String>, Issue> {
        let view = self.graph.ontology();
        if view.object(&request.source_type, None).is_none() {
            return Err(unknown("source", &request.source_type));
        }
        let edge = view
            .edge(&request.edge_type)
            .ok_or_else(|| unknown("edge", &request.edge_type))?;
        let targets = view
            .object_names()
            .filter(|name| edge.allows_endpoints(&request.source_type, name))
            .map(str::to_owned);
        Ok(page(targets, request.offset))
    }
}
