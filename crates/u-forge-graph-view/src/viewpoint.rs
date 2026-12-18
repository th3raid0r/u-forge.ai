//! Read-only companion to GraphSnapshot. Anchored links have no layout
//! springs, so never infer their identity or visibility from EdgeView.
use anyhow::{Result, ensure};
use std::{collections::HashMap, sync::Arc};
use u_forge_core::{
    Edge, EdgeKey, KnowledgeGraph, ObjectId, ObjectMetadata,
    graph::viewpoint::{EdgeCue, NodeCue},
};

pub struct Viewpoint {
    pub id: ObjectId,
    pub nodes: HashMap<ObjectId, Subject>,
    pub links: HashMap<EdgeKey, Link>,
}

pub struct Subject {
    pub object: ObjectMetadata,
    pub cue: NodeCue,
    /// Both incoming and outgoing, once per full directed key.
    pub incident: Vec<EdgeKey>,
}

pub struct Link {
    pub edge: Edge,
    pub cue: EdgeCue,
    /// Only the attributed content, never the selector or other payload.
    pub speech: Option<Speech>,
    /// Do not present the attributed content twice with conflicting cues.
    pub speech_fields: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub struct Speech {
    pub message: String,
    pub when: Option<String>,
}

impl Viewpoint {
    pub fn read(graph: &KnowledgeGraph, id: ObjectId) -> Result<Self> {
        let ontology = graph.ontology();
        let (rows, mut cues) = graph.viewpoint_canvas(Some(id))?;
        ensure!(
            Arc::ptr_eq(&ontology, &graph.ontology()),
            "Schema changed during viewpoint read"
        );
        let mut nodes = HashMap::with_capacity(rows.objects.len());
        for object in rows.objects {
            nodes.insert(
                object.id,
                Subject {
                    cue: cues
                        .nodes
                        .remove(&object.id)
                        .expect("classified canvas node"),
                    object,
                    incident: Vec::new(),
                },
            );
        }
        let mut links = HashMap::with_capacity(rows.edges.len());
        for edge in rows.edges {
            let key = EdgeKey::from(&edge);
            let cue = cues.edges.remove(&key).expect("classified canvas link");
            let mut speech_fields = Vec::new();
            let speech = cue.speech.map(|_| {
                let disclosure = ontology
                    .edge(edge.edge_type.as_str())
                    .and_then(|s| s.definition.rule.as_ref())
                    .and_then(|r| r.disclosure.as_ref())
                    .expect("classified disclosure rule");
                speech_fields.push(disclosure.message.clone());
                speech_fields.extend(disclosure.when.clone());
                Speech {
                    message: edge.metadata[&disclosure.message].clone(),
                    when: disclosure
                        .when
                        .as_ref()
                        .and_then(|k| edge.metadata.get(k))
                        .cloned(),
                }
            });
            nodes
                .get_mut(&edge.from)
                .unwrap()
                .incident
                .push(key.clone());
            if edge.to != edge.from {
                nodes.get_mut(&edge.to).unwrap().incident.push(key.clone());
            }
            links.insert(
                key,
                Link {
                    edge,
                    cue,
                    speech,
                    speech_fields,
                },
            );
        }
        Ok(Self { id, nodes, links })
    }
}
