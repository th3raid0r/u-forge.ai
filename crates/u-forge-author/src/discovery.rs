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
        Ok(ObjectDescription {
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
        Ok(RelationshipDescription {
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
