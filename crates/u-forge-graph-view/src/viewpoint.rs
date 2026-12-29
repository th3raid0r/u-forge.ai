//! Read-only companion to GraphSnapshot. Anchored links have no layout
//! springs, so never infer their identity or visibility from EdgeView.
use anyhow::{Result, ensure};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    sync::Arc,
};
use u_forge_core::{
    Edge, EdgeKey, KnowledgeGraph, ObjectId, ObjectMetadata,
    graph::viewpoint::{Availability, Basis, EdgeCue, NodeCue},
};

pub struct Viewpoint {
    pub id: ObjectId,
    pub nodes: HashMap<ObjectId, Subject>,
    pub links: HashMap<EdgeKey, Link>,
    /// Public background only. The pin and direct evidence always stand apart.
    pub likely: Vec<ObjectId>,
    pub background_count: usize,
}

/// Keep a handful of highlights, not a second inventory of available facts.
const LIKELY_LIMIT: usize = 5;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Familiarity {
    pub public_links: usize,
    /// One available two-link path from the pin, for the GM's explanation.
    pub via: Option<ObjectId>,
}

impl Familiarity {
    fn score(&self) -> usize {
        self.public_links + if self.via.is_some() { 3 } else { 0 }
    }
}

pub struct Subject {
    pub object: ObjectMetadata,
    pub cue: NodeCue,
    pub familiarity: Familiarity,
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

fn other_end(key: &EdgeKey, id: ObjectId) -> ObjectId {
    if key.from == id { key.to } else { key.from }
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
                    familiarity: Familiarity::default(),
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
        // Only public links count toward proximity, in either direction.
        // The pin's own private rows and attributed speech remain direct
        // evidence, not shortcuts to other subjects.
        let neighbors: HashSet<_> = nodes[&id]
            .incident
            .iter()
            .filter(|key| links[*key].cue.row.basis == Basis::Direct)
            .map(|key| other_end(key, id))
            .collect();
        let mut likely = Vec::new();
        let mut background_count = 0;
        for (&subject, node) in &mut nodes {
            if node.cue.identity.availability != Availability::Background {
                continue;
            }
            background_count += 1;
            let evidence = &mut node.familiarity;
            for key in &node.incident {
                if key.from == key.to || links[key].cue.row.basis != Basis::Public {
                    continue;
                }
                evidence.public_links += 1;
                let peer = other_end(key, subject);
                if neighbors.contains(&peer) && evidence.via.is_none_or(|via| peer.0 < via.0) {
                    evidence.via = Some(peer);
                }
            }
            // A lone distant road (or just a public name) isn't a reason to
            // call something likely, even when there are spare slots.
            if evidence.score() >= 2 {
                likely.push(subject);
            }
        }
        likely.sort_unstable_by_key(|id| (Reverse(nodes[id].familiarity.score()), id.0));
        likely.truncate(LIKELY_LIMIT);
        Ok(Self {
            id,
            nodes,
            links,
            likely,
            background_count,
        })
    }
}
