use crate::{
    GraphOnlyDriver,
    chat_history::{ChatHistoryStore, StoredChatMessage, StoredRole},
};

impl GraphOnlyDriver {
    /// Exercise the real graph subscriber, not a synthetic canvas refresh.
    pub fn unlink_tip(view: &crate::AppView) -> anyhow::Result<()> {
        use u_forge_core::{EdgeEdit, EdgeKey, queue::CancellationToken};
        let graph = &view.state.graph;
        let links = graph
            .get_all_edges()?
            .into_iter()
            .filter(|edge| edge.is_anchored())
            .collect::<Vec<_>>();
        let [tip] = links.as_slice() else {
            anyhow::bail!("expected one fixture disclosure")
        };
        anyhow::ensure!(
            tip.edge_type.as_str() == "shared_with"
                && tip.from.to_string() == "00000001-0000-4000-8000-000000000000"
                && tip.to.to_string() == "00000002-0000-4000-8000-000000000000"
                && tip.from_anchor.as_deref()
                    == Some(&u_forge_core::EdgeAnchor::new("secrets", "entrance"))
                && tip.to_anchor.is_none(),
            "not the seeded tip"
        );
        let mut patch = graph.begin_patch(tip.from)?;
        patch.edges.push(EdgeEdit::Remove(EdgeKey::from(tip)));
        graph.commit_edit(&patch, &CancellationToken::new())?;
        Ok(())
    }

    /// Populate the isolated world before AppView reopens the latest session.
    pub fn seed_encounter(db_path: &std::path::Path, world: uuid::Uuid) -> anyhow::Result<()> {
        let store = ChatHistoryStore::open(db_path)?;
        let title = "Moonrise";
        let id = store.create_session(title, Some(world))?;
        let message = |role, text: &str| StoredChatMessage {
            chat: None,
            role,
            citations: None,
            text: text.into(),
            tool_call: None,
            mutation_run: None,
        };
        store.save_session(
            &id,
            title,
            &[
                message(StoredRole::User, "**literal**"),
                message(StoredRole::Assistant, ENCOUNTER),
            ],
        )
    }
}

const ENCOUNTER: &str = "# Café at dusk

An **owl** circles the bell tower while a *white stag* waits beside the old stone bridge.

- Follow the tracks
- Listen for bells

> The fog lifts at moonrise.

| Roll | Encounter |
|---|---|
| 1 | White stag |
| 2 | Lost scout |

```unknown-realm
roll:
    λ = 42
```
";
