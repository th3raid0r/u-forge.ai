//! SQLite-backed chat history storage.
//!
//! Stores chat sessions and their messages in `<db_path>/chat_history.db`.
//! Each session has a title (auto-derived from the first user message) and
//! an ordered list of messages preserving role, tool call metadata, etc.

use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{Connection, params};
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

// ── Schema ───────────────────────────────────────────────────────────────────

const CHAT_SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
PRAGMA foreign_keys=ON;

CREATE TABLE IF NOT EXISTS script_libraries (
    world_id TEXT PRIMARY KEY,
    scripts TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS chat_sessions (
    id         TEXT PRIMARY KEY,
    title      TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    world_id   TEXT
);

CREATE TABLE IF NOT EXISTS chat_messages (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id       TEXT NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    ordering         INTEGER NOT NULL,
    role             TEXT NOT NULL,
    text             TEXT NOT NULL,
    tool_args        TEXT,
    tool_result      TEXT,
    tool_internal_id TEXT,
    citations        TEXT,
    chat_turn        TEXT,
    collapsed        INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_messages_session ON chat_messages(session_id, ordering);
"#;

// ── Types ────────────────────────────────────────────────────────────────────

/// Summary of a chat session for the history list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatSessionSummary {
    pub id: String,
    pub title: String,
    /// Never inferred from the history file's directory or a later save.
    pub world_id: Option<Uuid>,
}

/// Message role — typed counterpart to the `role` column in `chat_messages`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoredRole {
    User,
    Macro,
    Assistant,
    Recovery,
    Thinking,
    ToolCall,
}

impl StoredRole {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            StoredRole::User => "user",
            StoredRole::Macro => "macro",
            StoredRole::Assistant => "assistant",
            StoredRole::Recovery => "recovery",
            StoredRole::Thinking => "thinking",
            StoredRole::ToolCall => "tool_call",
        }
    }

    pub(crate) fn from_str(s: &str) -> Self {
        match s {
            "user" => StoredRole::User,
            "macro" => StoredRole::Macro,
            "recovery" => StoredRole::Recovery,
            "thinking" => StoredRole::Thinking,
            "tool_call" => StoredRole::ToolCall,
            _ => StoredRole::Assistant,
        }
    }
}

/// Tool call metadata — present only when `StoredChatMessage.role == ToolCall`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredToolCall {
    /// Stable correlation ID matching the `ToolCallStart` event.
    pub internal_id: String,
    /// Pretty-printed JSON arguments.
    pub args: String,
    /// Result text, filled in when the tool returns.
    pub result: Option<String>,
    /// Whether the tool call body is collapsed in the UI.
    pub collapsed: bool,
}

/// Sidecar for UUID evidence, never added to the transcript or model history.
/// An absent entry in a captured map means the ID was already unavailable.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CitationBindings {
    pub world: Option<Uuid>,
    pub handles: std::collections::HashMap<u_forge_core::ObjectId, String>,
}

/// On a user prompt, even when lookup failed or Stop preceded generation.
/// The mode and universe survive independently of the current settings.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ChatTurn {
    pub world: Uuid,
    pub context: Option<u_forge_core::search::ChatContext>,
}

/// A stored chat message — the persistence-layer source of truth.
///
/// The UI layer (`ChatMessageView`) converts to/from this type at the
/// persistence boundary only (`from_stored` / `to_stored`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredChatMessage {
    pub chat: Option<ChatTurn>,
    pub role: StoredRole,
    pub citations: Option<CitationBindings>,
    pub mutation_run: Option<u_forge_core::MutationRun>,
    pub text: String,
    /// `Some` only when `role == StoredRole::ToolCall`.
    pub tool_call: Option<StoredToolCall>,
}

// ── ChatHistoryStore ─────────────────────────────────────────────────────────

/// Thread-safe handle to the chat history database.
#[derive(Clone)]
pub(crate) struct ChatHistoryStore {
    conn: Arc<Mutex<Connection>>,
}

impl ChatHistoryStore {
    /// Open (or create) the chat history database at `<db_path>/chat_history.db`.
    pub fn open(db_path: &Path) -> Result<Self> {
        let total_start = std::time::Instant::now();
        let directory_start = std::time::Instant::now();
        std::fs::create_dir_all(db_path)
            .with_context(|| format!("creating db directory: {}", db_path.display()))?;
        let directory_duration_us = directory_start.elapsed().as_micros() as u64;

        let db_file = db_path.join("chat_history.db");
        let open_start = std::time::Instant::now();
        let mut conn = Connection::open(&db_file)
            .with_context(|| format!("opening chat history db: {}", db_file.display()))?;
        let open_duration_us = open_start.elapsed().as_micros() as u64;
        let schema_start = std::time::Instant::now();
        conn.execute_batch(CHAT_SCHEMA)
            .context("initializing chat history schema")?;
        // Serialize the catalog check with the upgrade across openers. Old
        // sessions can contain turns from more than one world; leave them NULL.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !tx
            .prepare("SELECT 1 FROM pragma_table_info('chat_sessions') WHERE name='world_id'")?
            .exists([])?
        {
            tx.execute("ALTER TABLE chat_sessions ADD COLUMN world_id TEXT", [])?;
        }
        if !tx
            .prepare("SELECT 1 FROM pragma_table_info('chat_messages') WHERE name='citations'")?
            .exists([])?
        {
            tx.execute("ALTER TABLE chat_messages ADD COLUMN citations TEXT", [])?;
        }
        if !tx
            .prepare("SELECT 1 FROM pragma_table_info('chat_messages') WHERE name='chat_turn'")?
            .exists([])?
        {
            tx.execute("ALTER TABLE chat_messages ADD COLUMN chat_turn TEXT", [])?;
        }
        tx.commit()?;
        tracing::info!(
            db_path = %db_file.display(),
            directory_duration_us,
            open_duration_us,
            schema_duration_us = schema_start.elapsed().as_micros() as u64,
            duration_us = total_start.elapsed().as_micros() as u64,
            "Chat history store opened"
        );

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn macros(&self, world: Uuid) -> Result<Vec<u_forge_agent::ScriptMacro>> {
        use rusqlite::OptionalExtension;
        let scripts: Option<String> = self
            .conn
            .lock()
            .query_row(
                "SELECT scripts FROM script_libraries WHERE world_id=?1",
                [world.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        match scripts {
            Some(json) => Ok(serde_json::from_str(&json)?),
            None => Ok(u_forge_agent::ScriptMacro::examples()),
        }
    }

    pub fn save_macros(&self, world: Uuid, scripts: &[u_forge_agent::ScriptMacro]) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO script_libraries(world_id,scripts) VALUES (?1,?2)
             ON CONFLICT(world_id) DO UPDATE SET scripts=excluded.scripts",
            params![world.to_string(), serde_json::to_string(scripts)?],
        )?;
        Ok(())
    }

    /// Create a new empty session. Returns the session ID.
    pub fn create_session(&self, title: &str, world_id: Option<Uuid>) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO chat_sessions (id, title, created_at, updated_at, world_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, title, now, now, world_id.map(|id| id.to_string())],
        )?;
        Ok(id)
    }

    /// List all sessions, most-recently-updated first.
    pub fn list_sessions(&self) -> Result<Vec<ChatSessionSummary>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT id, title, world_id FROM chat_sessions ORDER BY updated_at DESC")?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ChatSessionSummary {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    world_id: row
                        .get::<_, Option<String>>(2)?
                        .and_then(|id| Uuid::parse_str(&id).ok()),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    #[cfg(test)]
    pub fn load_messages(&self, session_id: &str) -> Result<Vec<StoredChatMessage>> {
        Ok(self
            .load_rows(session_id)?
            .into_iter()
            .map(|(_, msg)| msg)
            .collect())
    }

    /// Row IDs are only valid until the next transcript save.
    pub fn load_rows(&self, session_id: &str) -> Result<Vec<(i64, StoredChatMessage)>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT role, text, tool_args, tool_result, tool_internal_id, collapsed, id, citations, chat_turn \
             FROM chat_messages WHERE session_id = ?1 ORDER BY ordering",
        )?;
        let rows = stmt
            .query_map(params![session_id], |row| {
                let role_str: String = row.get(0)?;
                let role = StoredRole::from_str(&role_str);
                let tool_call = if role == StoredRole::ToolCall {
                    let internal_id: Option<String> = row.get(4)?;
                    Some(StoredToolCall {
                        internal_id: internal_id.unwrap_or_default(),
                        args: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        result: row.get(3)?,
                        collapsed: row.get::<_, i32>(5)? != 0,
                    })
                } else {
                    None
                };
                // The correlation column is role-scoped. Legacy user rows
                // have NULL; tool rows retain Rig's internal ID verbatim.
                let mutation_run = if matches!(role, StoredRole::User | StoredRole::Macro) {
                    row.get::<_, Option<String>>(4)?
                        .map(|value| {
                            serde_json::from_str(&value).map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    4,
                                    rusqlite::types::Type::Text,
                                    Box::new(error),
                                )
                            })
                        })
                        .transpose()?
                } else {
                    None
                };
                // Malformed sidecars must not erase history or enable rebinding.
                let citations = row
                    .get::<_, Option<String>>(7)?
                    .map(|json| serde_json::from_str(&json).unwrap_or_default());
                Ok((
                    row.get(6)?,
                    StoredChatMessage {
                        chat: row
                            .get::<_, Option<String>>(8)?
                            .map(|json| {
                                serde_json::from_str(&json).map_err(|error| {
                                    rusqlite::Error::FromSqlConversionFailure(
                                        8,
                                        rusqlite::types::Type::Text,
                                        Box::new(error),
                                    )
                                })
                            })
                            .transpose()?,
                        role,
                        citations,
                        mutation_run,
                        text: row.get(1)?,
                        tool_call,
                    },
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Backfill attributable old rows without rewriting the conversation, its
    /// retry keys or recency. A concurrent save replaces the autoincrement IDs.
    pub fn pin_citations(
        &self,
        mut pins: Vec<(i64, CitationBindings)>,
    ) -> Result<Vec<CitationBindings>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for (row, binding) in &mut pins {
            let changed = tx.execute(
                "UPDATE chat_messages SET citations=?1 WHERE id=?2 AND citations IS NULL",
                params![serde_json::to_string(binding)?, *row],
            )?;
            if changed == 0 {
                // Adopt only a winner on this exact row. If a competing save
                // replaced it, abort instead of overwriting the newer transcript.
                let winner: String = tx
                    .query_row(
                        "SELECT citations FROM chat_messages WHERE id=?1 AND citations IS NOT NULL",
                        [*row],
                        |row| row.get(0),
                    )
                    .context("Original chat row no longer available for citation pinning")?;
                *binding = serde_json::from_str(&winner).unwrap_or_default();
            }
        }
        tx.commit()?;
        Ok(pins.into_iter().map(|(_, binding)| binding).collect())
    }

    /// Save (replace) all messages for a session and update its title/timestamp.
    pub fn save_session(
        &self,
        session_id: &str,
        title: &str,
        messages: &[StoredChatMessage],
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let now = Utc::now().to_rfc3339();
        let transaction = conn.transaction()?;

        transaction.execute(
            "UPDATE chat_sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![title, now, session_id],
        )?;

        // Replace all messages atomically.
        transaction.execute(
            "DELETE FROM chat_messages WHERE session_id = ?1",
            params![session_id],
        )?;
        let mut insert = transaction.prepare(
            "INSERT INTO chat_messages \
             (session_id, ordering, role, text, tool_args, tool_result, tool_internal_id, collapsed, citations, chat_turn) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        for (i, msg) in messages.iter().enumerate() {
            let (tool_args, tool_result, tool_internal_id, collapsed) =
                if let Some(tc) = &msg.tool_call {
                    (
                        Some(tc.args.clone()),
                        tc.result.clone(),
                        Some(tc.internal_id.clone()),
                        tc.collapsed,
                    )
                } else {
                    let binding = msg
                        .mutation_run
                        .as_ref()
                        .map(serde_json::to_string)
                        .transpose()?;
                    (None, None, binding, false)
                };
            insert.execute(params![
                session_id,
                i as i64,
                msg.role.as_str(),
                msg.text,
                tool_args,
                tool_result,
                tool_internal_id,
                if collapsed { 1i32 } else { 0i32 },
                msg.citations
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
                msg.chat.as_ref().map(serde_json::to_string).transpose()?,
            ])?;
        }
        drop(insert);
        transaction.commit()?;
        Ok(())
    }

    /// Delete a session and all its messages.
    pub fn delete_session(&self, session_id: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM chat_sessions WHERE id = ?1",
            params![session_id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn session_round_trip_preserves_message_order_and_tool_state() {
        let temp_dir = TempDir::new().unwrap();
        let store = ChatHistoryStore::open(temp_dir.path()).unwrap();
        let graph = u_forge_core::KnowledgeGraph::new(temp_dir.path()).unwrap();
        let origin = graph.world_id().unwrap();
        let session_id = store.create_session("First title", Some(origin)).unwrap();
        let messages = vec![
            StoredChatMessage {
                chat: None,
                role: StoredRole::User,
                citations: None,
                mutation_run: Some(graph.begin_mutation_run(None, true).unwrap()),
                text: "Tell me about the observatory.".into(),
                tool_call: None,
            },
            StoredChatMessage {
                chat: None,
                role: StoredRole::Thinking,
                citations: None,
                mutation_run: None,
                text: "Find the location before answering.".into(),
                tool_call: None,
            },
            StoredChatMessage {
                chat: None,
                role: StoredRole::ToolCall,
                citations: None,
                mutation_run: None,
                text: "search_world".into(),
                tool_call: Some(StoredToolCall {
                    internal_id: "tool-1".into(),
                    args: r#"{"query":"observatory"}"#.into(),
                    result: Some("The old observatory".into()),
                    collapsed: false,
                }),
            },
            StoredChatMessage {
                chat: None,
                role: StoredRole::Assistant,
                citations: None,
                mutation_run: None,
                text: "The old observatory overlooks the northern pass.".into(),
                tool_call: None,
            },
        ];

        store
            .save_session(&session_id, "The old observatory", &messages)
            .unwrap();

        drop(store);
        let store = ChatHistoryStore::open(temp_dir.path()).unwrap();
        assert_eq!(store.load_messages(&session_id).unwrap(), messages);
        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, session_id);
        assert_eq!(sessions[0].title, "The old observatory");
        assert_eq!(sessions[0].world_id, Some(origin));
    }

    #[test]
    fn upgrading_and_resaving_legacy_history_never_adopts_the_neighboring_graph() {
        let dir = TempDir::new().unwrap();
        let db = Connection::open(dir.path().join("chat_history.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE chat_sessions (
                id TEXT PRIMARY KEY, title TEXT NOT NULL,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             INSERT INTO chat_sessions VALUES ('old', 'Before', 'then', 'then');",
        )
        .unwrap();
        db.execute_batch(&CHAT_SCHEMA.replace("    citations        TEXT,\n", ""))
            .unwrap();
        db.execute(
            "INSERT INTO chat_messages (session_id, ordering, role, text)
             VALUES ('old', 0, 'assistant', 'Original answer')",
            [],
        )
        .unwrap();
        drop(db);

        let graph = u_forge_core::KnowledgeGraph::new(dir.path()).unwrap();
        let store = ChatHistoryStore::open(dir.path()).unwrap();
        let messages = store.load_messages("old").unwrap();
        assert_eq!(messages[0].text, "Original answer");
        store.save_session("old", "After", &messages).unwrap();
        let world = graph.world_id().unwrap();
        let new = store.create_session("New", Some(world)).unwrap();
        drop(store);

        let reopened = ChatHistoryStore::open(dir.path()).unwrap();
        let sessions = reopened.list_sessions().unwrap();
        assert_eq!(sessions.len(), 2);
        let origin = |id| sessions.iter().find(|s| s.id == id).unwrap().world_id;
        assert_eq!(origin("old"), None);
        assert_eq!(origin(&new), Some(world));
        assert_eq!(reopened.load_messages("old").unwrap(), messages);
    }

    #[test]
    fn reopened_history_lists_the_last_saved_session_first() {
        let temp_dir = TempDir::new().unwrap();
        let store = ChatHistoryStore::open(temp_dir.path()).unwrap();
        let first = store.create_session("First", None).unwrap();
        let second = store.create_session("Second", None).unwrap();
        // Separate the save from both creation times without relying on clock resolution.
        store
            .conn
            .lock()
            .execute(
                "UPDATE chat_sessions SET updated_at = '2000-01-01T00:00:00Z'",
                [],
            )
            .unwrap();
        store.save_session(&second, "Updated", &[]).unwrap();
        drop(store);

        let reopened = ChatHistoryStore::open(temp_dir.path()).unwrap();
        let sessions = reopened.list_sessions().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, second);
        assert_eq!(sessions[0].title, "Updated");
        assert_eq!(sessions[1].id, first);
    }

    #[test]
    fn deleting_a_session_cascades_to_its_messages() {
        let temp_dir = TempDir::new().unwrap();
        let store = ChatHistoryStore::open(temp_dir.path()).unwrap();
        let session_id = store.create_session("Temporary", None).unwrap();
        store
            .save_session(
                &session_id,
                "Temporary",
                &[StoredChatMessage {
                    chat: None,
                    role: StoredRole::Assistant,
                    citations: None,
                    mutation_run: None,
                    text: "This will be removed.".into(),
                    tool_call: None,
                }],
            )
            .unwrap();

        store.delete_session(&session_id).unwrap();

        assert!(store.list_sessions().unwrap().is_empty());
        assert!(store.load_messages(&session_id).unwrap().is_empty());
    }
}
