//! A question about a fictional viewpoint, never an editing or access policy.
//! Only ContextPage is a transport. Canvas cues deliberately retain hidden
//! identities, alongside the GM's complete rows, and are not serializable.
use super::{KnowledgeGraphStorage as Storage, edit::check_ontology};
use crate::{
    CanvasRows, Edge, EdgeKey, EffectiveOntology, KnowledgeGraph, ObjectId, ObjectMetadata,
    SchemaManager, schema::Visibility,
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Unavailable,
    Background,
    Connected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    Unmarked,
    Private,
    HiddenEndpoint,
    Public,
    Viewpoint,
    OwnPrivate,
    Direct,
    Disclosure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Cue {
    pub availability: Availability,
    pub basis: Basis,
}

impl Cue {
    fn hidden(basis: Basis) -> Self {
        Self {
            availability: Availability::Unavailable,
            basis,
        }
    }
    fn connected(basis: Basis) -> Self {
        Self {
            availability: Availability::Connected,
            basis,
        }
    }
    fn visible(self) -> bool {
        self.availability != Availability::Unavailable
    }
    fn classify(visibility: Option<Visibility>, own: bool) -> Self {
        match visibility {
            None => Self::hidden(Basis::Unmarked),
            Some(Visibility::Private) if own => Self::connected(Basis::OwnPrivate),
            Some(Visibility::Private) => Self::hidden(Basis::Private),
            Some(Visibility::Public) => Self {
                availability: Availability::Background,
                basis: Basis::Public,
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct NodeCue {
    pub strongest: Cue,
    pub identity: Cue,
    pub properties: BTreeMap<String, Cue>,
}

#[derive(Debug, Clone)]
pub struct EdgeCue {
    pub row: Cue,
    /// Only the attributed speech, not the private edge or selected item.
    pub speech: Option<Cue>,
}

#[derive(Debug, Clone, Default)]
pub struct CanvasCues {
    pub nodes: HashMap<ObjectId, NodeCue>,
    pub edges: HashMap<EdgeKey, EdgeCue>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Identity {
    pub id: ObjectId,
    pub name: String,
    pub object_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

impl From<&ObjectMetadata> for Identity {
    fn from(node: &ObjectMetadata) -> Self {
        Self {
            id: node.id,
            name: node.name.clone(),
            object_type: node.object_type.clone(),
            handle: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextRecord {
    Identity {
        subject: Identity,
        cue: Cue,
    },
    Property {
        subject: Identity,
        field: String,
        value: Value,
        cue: Cue,
    },
    Relationship {
        source: Identity,
        target: Identity,
        key: EdgeKey,
        metadata: BTreeMap<String, String>,
        cue: Cue,
    },
    Speech {
        sender: Identity,
        recipient: Identity,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        when: Option<String>,
        cue: Cue,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContextPage {
    pub records: Vec<ContextRecord>,
    pub next_offset: Option<usize>,
}

impl KnowledgeGraph {
    /// Use None for the public baseline. Without a subject, a personal query
    /// includes the immediate neighborhood only. Limit counts complete facts.
    pub fn viewpoint(
        &self,
        viewpoint: Option<ObjectId>,
        subject: Option<ObjectId>,
        offset: usize,
        limit: usize,
    ) -> Result<ContextPage> {
        self.viewpoint_page(viewpoint, subject, offset, limit, false)
    }

    /// Ordinary Assistant reads cite only the identities on the projected page.
    pub fn cited_viewpoint(
        &self,
        viewpoint: ObjectId,
        subject: Option<ObjectId>,
        offset: usize,
        limit: usize,
    ) -> Result<ContextPage> {
        self.viewpoint_page(Some(viewpoint), subject, offset, limit, true)
    }

    fn viewpoint_page(
        &self,
        viewpoint: Option<ObjectId>,
        subject: Option<ObjectId>,
        offset: usize,
        limit: usize,
        cite: bool,
    ) -> Result<ContextPage> {
        ensure!(limit > 0, "Viewpoint page limit must be positive");
        let mut handles = HashMap::new();
        let (rows, ontology) = self.viewpoint_rows(false, cite.then_some(&mut handles))?;
        let (_, records) = classify(&rows, &ontology, viewpoint, subject, true)?;
        // Order only projected data: a hidden sibling or selector must not
        // affect page membership, offsets, or the order of attributed speech.
        let mut records = records
            .into_iter()
            .map(|record| Ok((serde_json::to_string(&record)?, record)))
            .collect::<Result<Vec<_>>>()?;
        records.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let end = offset.saturating_add(limit);
        let next_offset = (end < records.len()).then_some(end);
        let mut page = ContextPage {
            records: records
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(_, r)| r)
                .collect(),
            next_offset,
        };
        if cite {
            let attach = |identity: &mut Identity| {
                identity.handle = handles.get(&identity.id).cloned();
            };
            for record in &mut page.records {
                match record {
                    ContextRecord::Identity { subject, .. }
                    | ContextRecord::Property { subject, .. } => attach(subject),
                    ContextRecord::Relationship { source, target, .. }
                    | ContextRecord::Speech {
                        sender: source,
                        recipient: target,
                        ..
                    } => {
                        attach(source);
                        attach(target);
                    }
                }
            }
        }
        Ok(page)
    }

    /// Unlike canvas_rows, these GM rows include anchored relationships.
    pub fn viewpoint_canvas(
        &self,
        viewpoint: Option<ObjectId>,
    ) -> Result<(CanvasRows, CanvasCues)> {
        let (rows, ontology) = self.viewpoint_rows(true, None)?;
        let (cues, _) = classify(&rows, &ontology, viewpoint, None, false)?;
        Ok((rows, cues))
    }

    fn viewpoint_rows(
        &self,
        layout: bool,
        handles: Option<&mut HashMap<ObjectId, String>>,
    ) -> Result<(CanvasRows, std::sync::Arc<EffectiveOntology>)> {
        let ontology = self.ontology();
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction()?;
        check_ontology(&tx, &ontology)?;
        let rows = CanvasRows {
            objects: Storage::get_all_objects_on(&tx)?,
            edges: Storage::get_all_edges_on(&tx)?,
            positions: if layout {
                Storage::load_layout_on(&tx)?
            } else {
                Default::default()
            },
        };
        if let Some(handles) = handles {
            // Capture alongside the rows, not by UUID after releasing the snapshot.
            let mut query = tx.prepare(
                "SELECT node_id, handle FROM citation_handles WHERE node_id IS NOT NULL",
            )?;
            let mut entries = query.query([])?;
            while let Some(row) = entries.next()? {
                handles.insert(ObjectId::parse_str(row.get_ref(0)?.as_str()?)?, row.get(1)?);
            }
        }
        tx.commit()?;
        Ok((rows, ontology))
    }
}

fn node_cue(view: &EffectiveOntology, node: &ObjectMetadata, own: bool) -> Result<NodeCue> {
    let field = |key: &str| Cue::classify(view.property_visibility(node, key), own);
    let mut identity = field("name");
    if own {
        ensure!(
            identity.visible(),
            "Viewpoint requires an explicit name visibility declaration"
        );
        identity = Cue::connected(Basis::Viewpoint);
    }
    let mut properties = BTreeMap::new();
    for key in node
        .properties
        .as_object()
        .context("Malformed viewpoint properties")?
        .keys()
        .filter(|k| *k != "name")
    {
        properties.insert(
            key.clone(),
            if identity.visible() {
                field(key)
            } else {
                Cue::hidden(Basis::HiddenEndpoint)
            },
        );
    }
    Ok(NodeCue {
        strongest: identity,
        identity,
        properties,
    })
}

fn classify(
    rows: &CanvasRows,
    view: &EffectiveOntology,
    viewpoint: Option<ObjectId>,
    subject: Option<ObjectId>,
    project: bool,
) -> Result<(CanvasCues, Vec<ContextRecord>)> {
    let nodes: HashMap<_, _> = rows.objects.iter().map(|n| (n.id, n)).collect();
    ensure!(
        viewpoint.is_none_or(|id| nodes.contains_key(&id)),
        "Unknown viewpoint ID"
    );
    ensure!(
        subject.is_none_or(|id| nodes.contains_key(&id)),
        "Unknown subject ID"
    );
    ensure!(
        view.definitions().any(|s| s.object_types.values().any(|o| o
            .properties
            .get("name")
            .is_some_and(|p| p.visibility.is_some())))
            || rows
                .objects
                .iter()
                .any(|node| node.visibility_overrides.contains_key("name")
                    && view.property_visibility(node, "name").is_some()),
        "Viewpoint requires definitions with name visibility"
    );
    let mut cues = CanvasCues::default();
    let mut records = Vec::new();
    for node in &rows.objects {
        let cue = node_cue(view, node, viewpoint == Some(node.id))?;
        if subject == Some(node.id) {
            ensure!(
                cue.identity.basis != Basis::Unmarked,
                "Subject has no declared name visibility"
            );
        }
        cues.nodes.insert(node.id, cue);
    }
    for edge in &rows.edges {
        let source = *nodes
            .get(&edge.from)
            .context("Missing relationship source")?;
        let target = *nodes.get(&edge.to).context("Missing relationship target")?;
        let selected = view.edge(edge.edge_type.as_str());
        let rule = selected.as_ref().and_then(|s| s.definition.rule.as_ref());
        let incident = Some(edge.from) == viewpoint || Some(edge.to) == viewpoint;
        let include = project
            && subject.map_or(viewpoint.is_none() || incident, |id| {
                id == edge.from || id == edge.to
            });
        let mut row = Cue::classify(
            rule.and_then(|r| r.visibility),
            Some(edge.from) == viewpoint,
        );
        let mut speech = None;
        let identities =
            cues.nodes[&source.id].identity.visible() && cues.nodes[&target.id].identity.visible();
        let key = EdgeKey::from(edge);
        if rule.is_some() && identities {
            // Also enforces namespace and exact selectors. Never project raw
            // diagnostics (which can contain authored values) to this caller.
            SchemaManager::check_edge(
                view,
                edge,
                source,
                target,
                crate::schema::AnchorCheck::Retained,
            )
            .map_err(|_| {
                anyhow::anyhow!("Invalid relationship for viewpoint; inspect the GM graph")
            })?;
            if let Some(d) = rule.and_then(|r| r.disclosure.as_ref())
                && Some(edge.to) == viewpoint
                && view.property_visibility(source, "name") == Some(Visibility::Public)
            {
                let cue = Cue::connected(Basis::Disclosure);
                speech = Some(cue);
                if include {
                    records.push(ContextRecord::Speech {
                        sender: source.into(),
                        recipient: target.into(),
                        message: edge.metadata[&d.message].clone(),
                        when: d.when.as_ref().and_then(|k| edge.metadata.get(k)).cloned(),
                        cue,
                    });
                }
            }
        }
        if row.visible() {
            if !identities || !selectors_available(edge, &cues) {
                row = Cue::hidden(Basis::HiddenEndpoint);
            } else if incident && row.basis == Basis::Public {
                row = Cue::connected(Basis::Direct);
            }
        }
        if row.visible() && include {
            records.push(ContextRecord::Relationship {
                source: source.into(),
                target: target.into(),
                key: key.clone(),
                metadata: edge.metadata.clone().into_iter().collect(),
                cue: row,
            });
        }
        if speech.is_some() || row.availability == Availability::Connected {
            for id in [edge.from, edge.to] {
                let node = cues.nodes.get_mut(&id).unwrap();
                if node.identity.availability == Availability::Background
                    || (node.identity.basis == Basis::Direct && speech.is_some())
                {
                    node.identity = speech.unwrap_or(Cue::connected(Basis::Direct));
                    node.strongest = node.identity;
                }
            }
        }
        cues.edges.insert(key, EdgeCue { row, speech });
    }
    if project {
        for node in &rows.objects {
            let cue = &cues.nodes[&node.id];
            if !cue.identity.visible()
                || !subject.map_or(
                    viewpoint.is_none() || cue.strongest.availability == Availability::Connected,
                    |id| id == node.id,
                )
            {
                continue;
            }
            records.push(ContextRecord::Identity {
                subject: node.into(),
                cue: cue.identity,
            });
            for (key, &field) in &cue.properties {
                if field.visible() {
                    records.push(ContextRecord::Property {
                        subject: node.into(),
                        field: key.clone(),
                        value: node.properties[key].clone(),
                        cue: field,
                    });
                }
            }
        }
    }
    Ok((cues, records))
}

fn selectors_available(edge: &Edge, cues: &CanvasCues) -> bool {
    [(edge.from, &edge.from_anchor), (edge.to, &edge.to_anchor)]
        .into_iter()
        .all(|(id, anchor)| {
            anchor.as_ref().is_none_or(|a| {
                cues.nodes[&id]
                    .properties
                    .get(&a.collection)
                    .is_some_and(|c| c.visible())
            })
        })
}
