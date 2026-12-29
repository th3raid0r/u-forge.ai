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
    /// Forget removed assignments before a later import can reuse an ID.
    /// On disk, retired handles are discarded at load time.
    pub(super) fn forget_removed(&mut self, snapshot: &GraphSnapshot) -> bool {
        if self
            .groups
            .members
            .keys()
            .all(|id| snapshot.id_to_idx.contains_key(id))
        {
            return false;
        }
        Arc::make_mut(&mut self.groups)
            .members
            .retain(|id, _| snapshot.id_to_idx.contains_key(id));
        true
    }

    pub(crate) fn all_visible(&self) -> bool {
        self.hidden.is_empty()
    }

    pub(crate) fn visible(&self, id: ObjectId) -> bool {
        self.all_visible() || !self.hidden.contains(self.groups.group(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use u_forge_core::{ObjectBuilder, ingest::import_data_only};

    #[tokio::test]
    async fn universe_groups_reopen_without_editing_lore_and_default_new_and_imported_nodes()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(dir.path())?;
        let mara = ObjectBuilder::custom("actor".into(), "Mara".into()).add_to_graph(&graph)?;
        let pier =
            ObjectBuilder::custom("place".into(), "Salt Pier".into()).add_to_graph(&graph)?;
        graph.connect_objects_str(mara, pier, "runs")?;
        let before = graph.begin_patch(pier)?;
        let mut groups = Groups::load(dir.path(), &graph)?;
        assert_eq!(groups.group(mara), DEFAULT);
        assert_eq!(groups.group(pier), DEFAULT);
        groups.create("Ferry strike")?;
        groups.create("Toll dispute")?;
        groups.move_to(&graph, mara, "Ferry strike")?;
        groups.move_to(&graph, pier, "Ferry strike")?;
        groups.move_to(&graph, mara, DEFAULT)?;
        groups.save(dir.path(), &graph)?;
        drop(graph);

        let graph = KnowledgeGraph::open_existing(dir.path())?;
        assert_eq!(graph.begin_patch(pier)?.node, before.node);
        assert_eq!(graph.display_rows()?.edges.len(), 1);
        let crew =
            ObjectBuilder::custom("faction".into(), "Unpaid Crew".into()).add_to_graph(&graph)?;
        let file = dir.path().join("river.jsonl");
        std::fs::write(
            &file,
            r#"{"entitytype":"node","id":"00000000-0000-4000-8000-000000000001","nodetype":"place","properties":{"name":"Flood Shrine"}}"#,
        )?;
        assert_eq!(import_data_only(&graph, file).await?.objects_created, 1);
        let groups = Groups::load(dir.path(), &graph)?;
        assert_eq!(
            groups.names().collect::<Vec<_>>(),
            ["Ferry strike", "Toll dispute", DEFAULT]
        );
        assert_eq!(groups.group(pier), "Ferry strike");
        assert_eq!(groups.group(mara), DEFAULT);
        assert_eq!(groups.group(crew), DEFAULT);
        let rows = graph.display_rows()?;
        let shrine = rows
            .objects
            .iter()
            .find(|n| n.name == "Flood Shrine")
            .unwrap();
        assert_eq!(groups.group(shrine.id), DEFAULT);
        assert_eq!(rows.objects.len(), 4);

        let other = KnowledgeGraph::new(dir.path().join("upstream"))?;
        assert_eq!(
            Groups::load(dir.path(), &other)?
                .names()
                .collect::<Vec<_>>(),
            [DEFAULT]
        );
        let mut eyes = GroupVisibility {
            groups: Arc::new(groups),
            hidden: HashSet::from(["Ferry strike".to_owned()]),
        };
        assert!(!eyes.visible(pier));
        graph.delete_object(pier)?;
        assert!(eyes.forget_removed(&u_forge_graph_view::build_snapshot(&graph)?));
        graph.add_object(before.node)?;
        assert!(eyes.visible(pier));
        assert_eq!(Groups::load(dir.path(), &graph)?.group(pier), DEFAULT);
        Ok(())
    }
}
