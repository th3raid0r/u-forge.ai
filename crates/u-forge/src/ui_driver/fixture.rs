use crate::{
    GraphOnlyDriver,
    chat_history::{ChatHistoryStore, StoredChatMessage, StoredRole},
};

impl GraphOnlyDriver {
    /// Populate the isolated world before AppView reopens the latest session.
    pub fn seed_encounter(db_path: &std::path::Path) -> anyhow::Result<()> {
        let store = ChatHistoryStore::open(db_path)?;
        let title = "Moonrise";
        let id = store.create_session(title)?;
        let message = |role, text: &str| StoredChatMessage {
            role,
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
