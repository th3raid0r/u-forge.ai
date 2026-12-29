//! Durable delivery for Assistant turns and explicit guarded fact edits.
use super::*;
use crate::graph::world;
use anyhow::{Result, ensure};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

fn digest(value: impl Serialize) -> Result<[u8; 32]> {
    let mut value = serde_json::to_value(value)?;
    value.sort_all_objects();
    Ok(Sha256::digest(serde_json::to_vec(&value)?).into())
}

impl ObjectMetadata {
    /// Value guard for a read of this node, not a world-wide revision.
    pub fn revision_digest(&self) -> Result<[u8; 32]> {
        digest(self)
    }
}

impl Edge {
    /// Value guard for this complete directed relationship row.
    pub fn revision_digest(&self) -> Result<[u8; 32]> {
        digest(self)
    }
}

impl EffectiveOntology {
    /// Digest of the complete definition set captured by this snapshot.
    /// Compare against the edit's ontology before submitting a revision-bound write.
    pub fn revision_digest(&self) -> Result<[u8; 32]> {
        digest(
            self.definitions()
                .map(|s| (&s.name, s))
                .collect::<std::collections::BTreeMap<_, _>>(),
        )
    }
}

/// A fixed-size send-time binding. Safe to retain with a user turn, not a grant
/// from the model. Revocation during execution uses the publication token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationRun {
    world: Uuid,
    turn: Uuid,
    selection: Option<(ObjectId, [u8; 32])>,
    ontology: [u8; 32],
    writable: bool,
}

impl MutationRun {
    /// World captured with this turn, independent of the active workspace.
    pub fn world_id(&self) -> Uuid {
        self.world
    }

    pub fn selection(&self) -> Option<ObjectId> {
        self.selection.map(|(id, _)| id)
    }

    pub fn request(&self, slot: u64, tool: &str, args: impl Serialize) -> Result<MutationRequest> {
        let mut hash = Sha256::new();
        hash.update(self.world.as_bytes());
        hash.update(self.turn.as_bytes());
        hash.update(slot.to_be_bytes());
        let id = Uuid::from_bytes(hash.finalize()[..16].try_into()?);
        Ok(MutationRequest {
            id,
            binding: Binding::Assistant(self.clone()),
            intent: digest((tool, args))?,
            names: Vec::new(),
        })
    }
}

#[derive(Clone, Debug)]
enum Binding {
    Assistant(MutationRun),
    Explicit(Uuid),
}

#[derive(Clone, Debug)]
pub struct MutationRequest {
    id: Uuid,
    binding: Binding,
    intent: [u8; 32],
    names: Vec<(String, ObjectId)>,
}

impl MutationRequest {
    /// Advance only the requesting turn, from its own committed post-image.
    /// A replay must never adopt a newer live edit, even after restart.
    pub fn advance_selection(&self, run: &mut MutationRun, receipt: &MutationReceipt) {
        if matches!(&self.binding, Binding::Assistant(bound) if run == bound)
            && receipt.operation_id == self.id
            && run.selection() == Some(receipt.node)
            && let Some(post_image) = receipt.selected_post_image
        {
            run.selection = Some((receipt.node, post_image));
        }
    }

    /// Exact-name resolution must still be unique at the writer boundary.
    pub fn expect_name(&mut self, name: &str, id: ObjectId) {
        self.names.push((name.to_owned(), id));
    }

    fn lookup(&self, conn: &Connection) -> Result<Option<MutationReceipt>, EditError> {
        match &self.binding {
            Binding::Assistant(run) => run.check_world(conn)?,
            Binding::Explicit(id) if *id != world(conn)? => {
                return Err(anyhow::anyhow!(
                    "Universe changed; open the original universe to retry"
                )
                .into());
            }
            Binding::Explicit(_) => {}
        }
        let row = conn
            .query_row(
                "SELECT intent_hash, outcome FROM mutation_receipts WHERE request_id=?1",
                [self.id.to_string()],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((hash, outcome)) = row else {
            return Ok(None);
        };
        if hash != self.intent {
            return Err(EditError::RequestConflict(self.id));
        }
        Ok(Some(
            serde_json::from_str(&outcome).map_err(anyhow::Error::from)?,
        ))
    }

    fn validate(&self, tx: &Transaction<'_>, edit: &GraphEdit) -> Result<(), EditError> {
        if let Binding::Assistant(run) = &self.binding {
            run.validate(tx, edit)?;
        }
        for (name, id) in &self.names {
            let unique: bool = tx.query_row(
                "SELECT count(*)=1 AND min(id)=?2 FROM nodes WHERE name=?1",
                params![name, id.to_string()],
                |row| row.get(0),
            )?;
            if !unique {
                return Err(anyhow::anyhow!(
                    "Name {name:?} no longer uniquely identifies {id}; search again and use a UUID"
                )
                .into());
            }
        }
        Ok(())
    }
}

impl MutationRun {
    fn validate(&self, tx: &Transaction<'_>, edit: &GraphEdit) -> Result<(), EditError> {
        if edit.ontology().revision_digest()? != self.ontology {
            return Err(EditError::OntologyChanged);
        }
        if let Some((id, expected)) = self.selection
            && (id == edit.subject
                || edit.edges.iter().any(|op| match op {
                    EdgeEdit::Put(edge) => edge.from == id || edge.to == id,
                    EdgeEdit::Remove(key) => key.from == id || key.to == id,
                }))
        {
            let node = Storage::get_node_on(tx, id)?.ok_or(EditError::Deleted(id))?;
            if node.revision_digest()? != expected {
                return Err(EditError::NodeChanged(id));
            }
        }
        Ok(())
    }

    fn check_world(&self, conn: &Connection) -> Result<()> {
        ensure!(
            self.world == world(conn)?,
            "Universe changed; open the original universe to retry"
        );
        ensure!(
            self.writable,
            "Read-only run; start a new turn with editing enabled"
        );
        Ok(())
    }
}

/// No node values, raw arguments, prompts, projections or cached readiness.
#[derive(Debug, Serialize, Deserialize)]
pub struct MutationReceipt {
    pub operation_id: Uuid,
    pub node: ObjectId,
    pub edges: Vec<EdgeKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected_post_image: Option<[u8; 32]>,
    // Handles can contain names. Retain only identity checks, not display data.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    citation_digests: HashMap<ObjectId, [u8; 32]>,
    /// Present only on the first delivery, for post-commit publication.
    #[serde(skip)]
    pub publication: Option<EditReceipt>,
}

impl MutationReceipt {
    fn bind_citations(&mut self, tx: &Transaction<'_>) -> Result<()> {
        let mut query =
            tx.prepare_cached("SELECT handle FROM citation_handles WHERE node_id=?1")?;
        let endpoints = self.edges.iter().flat_map(|edge| [edge.from, edge.to]);
        for id in std::iter::once(self.node).chain(endpoints) {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                self.citation_digests.entry(id)
                && let Some(handle) = query
                    .query_row([id.to_string()], |r| r.get::<_, String>(0))
                    .optional()?
            {
                entry.insert(digest(handle)?);
            }
        }
        Ok(())
    }
}

impl KnowledgeGraph {
    /// Live (handle, name) pairs for the original targets of an Assistant write.
    /// Check both in one snapshot. Old receipts prove no incarnation; a missing
    /// endpoint must not hide other endpoints that still match.
    pub fn mutation_citations(
        &self,
        origin: Uuid,
        operation: Uuid,
    ) -> Result<HashMap<ObjectId, (String, String)>> {
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction()?;
        let mut matches = HashMap::new();
        if world(&tx)? != origin {
            return Ok(matches);
        }
        let Some(outcome) = tx
            .query_row(
                "SELECT outcome FROM mutation_receipts WHERE request_id=?1",
                [operation.to_string()],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(matches);
        };
        let receipt: MutationReceipt = serde_json::from_str(&outcome)?;
        let mut query = tx.prepare_cached(
            "SELECT handle, name FROM citation_handles JOIN nodes ON nodes.id = node_id WHERE node_id=?1",
        )?;
        for (id, expected) in receipt.citation_digests {
            if let Some((handle, name)) = query
                .query_row([id.to_string()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get(1)?))
                })
                .optional()?
                && digest(&handle)? == expected
            {
                matches.insert(id, (handle, name));
            }
        }
        Ok(matches)
    }

    pub fn begin_mutation_run(
        &self,
        selected: Option<ObjectId>,
        writable: bool,
    ) -> Result<MutationRun> {
        let ontology = self.ontology().revision_digest()?;
        let conn = self.storage.conn.lock();
        let selection = match selected {
            None => None,
            Some(id) => Some((
                id,
                Storage::get_node_on(&conn, id)?
                    .ok_or(EditError::Deleted(id))?
                    .revision_digest()?,
            )),
        };
        Ok(MutationRun {
            world: world(&conn)?,
            turn: Uuid::new_v4(),
            selection,
            ontology,
            writable,
        })
    }

    /// Bind a host-authorized edit to a caller's delivery ID. The intent must
    /// include all input guards. The host checks those guards against the edit
    /// baseline; `commit_mutation` checks that baseline at the writer boundary.
    /// A matching committed receipt takes precedence over current facts/rules.
    pub fn explicit_mutation_request(
        &self,
        delivery_id: Uuid,
        operation: &str,
        args: impl Serialize,
    ) -> Result<MutationRequest> {
        let world = self.world_id()?;
        let domain = "explicit-graph-edit-v1";
        let id = Uuid::from_bytes(digest((domain, world, delivery_id))?[..16].try_into()?);
        Ok(MutationRequest {
            id,
            binding: Binding::Explicit(world),
            intent: digest((domain, operation, args))?,
            names: Vec::new(),
        })
    }

    /// Lookup before resolving live names/subjects: they may have disappeared.
    pub fn lookup_mutation(
        &self,
        request: &MutationRequest,
    ) -> Result<Option<MutationReceipt>, EditError> {
        request.lookup(&self.storage.conn.lock())
    }

    pub fn commit_mutation(
        &self,
        request: &MutationRequest,
        edit: &GraphEdit,
        token: &CancellationToken,
    ) -> Result<MutationReceipt, EditError> {
        self.write_edit(
            token,
            |tx| {
                if let Some(saved) = request.lookup(tx)? {
                    return Ok(saved);
                }
                request.validate(tx, edit)?;
                let mut publication = self.stage_edit(tx, edit)?;
                publication.operation_id = request.id;
                let mut receipt = MutationReceipt {
                    operation_id: request.id,
                    citation_digests: HashMap::new(),
                    node: edit.subject,
                    edges: edit
                        .edges
                        .iter()
                        .map(|op| match op {
                            EdgeEdit::Put(edge) => edge.into(),
                            EdgeEdit::Remove(key) => key.clone(),
                        })
                        .collect(),
                    selected_post_image: match &request.binding {
                        Binding::Assistant(run) if run.selection() == Some(edit.subject) => {
                            Some(publication.committed.node().revision_digest()?)
                        }
                        _ => None,
                    },
                    publication: Some(publication),
                };
                if matches!(request.binding, Binding::Assistant(_)) {
                    receipt.bind_citations(tx)?;
                }
                let written = tx.execute(
                    "INSERT INTO mutation_receipts VALUES (?1,?2,?3)",
                    params![
                        request.id.to_string(),
                        request.intent,
                        serde_json::to_string(&receipt).map_err(anyhow::Error::from)?
                    ],
                )?;
                if written != 1 {
                    return Err(anyhow::anyhow!("Mutation receipt was not stored").into());
                }
                Ok(receipt)
            },
            |receipt| {
                receipt
                    .publication
                    .as_ref()
                    .map_or(&[], |edit| edit.changes.as_slice())
            },
        )
    }
}
