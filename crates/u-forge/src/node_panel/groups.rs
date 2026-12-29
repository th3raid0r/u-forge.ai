//! Universe organization is workspace data, not an edit to a node or its type.
use super::*;
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::Path};
use u_forge_core::KnowledgeGraph;

pub(super) const DEFAULT: &str = "Default";

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Groups {
    names: Vec<String>,
    // Sparse by design: old, new and imported nodes all belong to Default
    // unless explicitly moved. A deleted UUID can be imported again, but its
    // original citation handle retires, so it cannot inherit a previous move.
    members: HashMap<ObjectId, Member>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Member {
    group: String,
    handle: String,
}

impl Groups {
    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str).chain([DEFAULT])
    }

    pub(super) fn group(&self, id: ObjectId) -> &str {
        self.members.get(&id).map_or(DEFAULT, |m| m.group.as_str())
    }

    pub(super) fn create(&mut self, name: &str) -> Result<()> {
        let name = name.trim();
        ensure!(!name.is_empty(), "Enter a group name.");
        ensure!(
            !self.names().any(|n| n == name),
            "That group already exists."
        );
        self.names.push(name.to_owned());
        Ok(())
    }

    pub(super) fn move_to(
        &mut self,
        graph: &KnowledgeGraph,
        id: ObjectId,
        group: &str,
    ) -> Result<()> {
        ensure!(self.names().any(|n| n == group), "Group no longer exists.");
        if group == DEFAULT {
            self.members.remove(&id);
        } else {
            let handle = graph
                .citation_handle(graph.world_id()?, id)?
                .context("Node no longer exists.")?;
            self.members.insert(
                id,
                Member {
                    group: group.to_owned(),
                    handle,
                },
            );
        }
        Ok(())
    }

    pub(super) fn load(dir: &Path, graph: &KnowledgeGraph) -> Result<Self> {
        let world = graph.world_id()?;
        let path = dir.join(format!("workspace-groups-{world}.json"));
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let mut groups: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        let mut live = HashMap::new();
        for (id, member) in groups.members {
            if graph.resolve_citation_handle(world, &member.handle)? == Some(id) {
                live.insert(id, member);
            }
        }
        groups.members = live;
        Ok(groups)
    }

    pub(super) fn save(&self, dir: &Path, graph: &KnowledgeGraph) -> Result<()> {
        let world = graph.world_id()?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(dir.join(format!("workspace-groups-{world}.json")))?;
        Ok(())
    }
}

/// Eyes are session choices. The panel and the canvas share the same immutable
/// membership snapshot, including the fallback for nodes not yet published.
#[derive(Clone, Default)]
pub(crate) struct GroupVisibility {
    pub(super) groups: Arc<Groups>,
    pub(super) hidden: HashSet<String>,
}

impl GroupVisibility {
    pub(crate) fn all_visible(&self) -> bool {
        self.hidden.is_empty()
    }

    pub(crate) fn visible(&self, id: ObjectId) -> bool {
        !self.hidden.contains(self.groups.group(id))
    }
}
