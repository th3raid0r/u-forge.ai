use super::*;
use crate::KnowledgeGraphStorage;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use tempfile::{TempDir, tempdir};

const RELEASE: &str = include_str!("../../../../tests/fixtures/v0.1.1.sql");

fn unversioned(schema: &str) -> Result<(TempDir, Connection)> {
    let root = tempdir()?;
    super::super::register_sqlite_vec();
    let conn = Connection::open(root.path().join("knowledge.db"))?;
    conn.execute_batch(schema)?;
    Ok((root, conn))
}

fn development() -> String {
    format!(
        include_str!("001.sql"),
        embedding_dimensions = 4,
        high_quality_embedding_dimensions = 8,
    )
}

#[test]
fn reject_unknown_or_incomplete_worlds_without_adopting_them() -> Result<()> {
    for change in [
        "PRAGMA user_version=1",
        "PRAGMA user_version=2", // valid number but wrong schema
        "PRAGMA user_version=3",
        "ALTER TABLE nodes ADD COLUMN unknown TEXT",
        "DROP TRIGGER chunks_ad",
        "ALTER TABLE pending_import_index ADD COLUMN unknown TEXT",
        "DELETE FROM schema_metadata WHERE key='chunks_vec_dims'",
        "UPDATE schema_metadata SET value='12' WHERE key='chunks_vec_hq_dims'",
        "UPDATE schema_metadata SET value='0' WHERE key='chunks_vec_dims'",
        "UPDATE schema_metadata SET value='broken' WHERE key='chunks_vec_hq_dims'",
    ] {
        reject(&development(), change)?;
    }
    for change in [
        "DROP INDEX idx_nodes_name_only",
        "DROP TRIGGER chunks_vec_hq_ad",
        "CREATE TABLE extra (id TEXT)",
        "PRAGMA user_version=2",
        "PRAGMA user_version=3",
        "DELETE FROM schema_metadata WHERE key='chunks_vec_hq_dims'",
    ] {
        reject(RELEASE, change)?;
    }
    Ok(())
}

fn reject(schema: &str, change: &str) -> Result<()> {
    let (root, conn) = unversioned(schema)?;
    conn.execute_batch(change)?;
    drop(conn);
    let before = std::fs::read(root.path().join("knowledge.db"))?;
    assert!(
        KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8).is_err(),
        "accepted {change}"
    );
    assert_eq!(std::fs::read(root.path().join("knowledge.db"))?, before);
    Ok(())
}

#[test]
fn version_two_upgrade_preserves_tickets_and_unrelated_catalog_entries() -> Result<()> {
    let schema = format!("{}\n{OWNED_CHUNKS}\nPRAGMA user_version=2;", development());
    reject(&schema, "DROP INDEX idx_nodes_name_only")?;
    reject(&schema, "PRAGMA user_version=4")?;
    let (root, conn) = unversioned(&schema)?;
    conn.execute_batch(
        "INSERT INTO nodes VALUES ('a','location',NULL,'Town','{}','now','now');
        INSERT INTO pending_import_index VALUES ('a',x'01')",
    )?;
    let unrelated = |db: &Connection| -> rusqlite::Result<Vec<String>> {
        db.prepare(
            "SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL
             AND name NOT IN ('nodes', 'edges', 'mutation_receipts', 'citation_handles') ORDER BY type, name",
        )?
        .query_map([], |row| row.get(0))?
        .collect()
    };
    let before = unrelated(&conn)?;
    let _storage = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8)?;
    assert!(Baseline::read(&conn)? == Baseline::Current);
    assert!(
        conn.prepare("SELECT 1 FROM pending_import_index WHERE ticket=x'01'")?
            .exists([])?
    );
    assert_eq!(before, unrelated(&conn)?);
    assert!(
        !conn
            .prepare("SELECT 1 FROM mutation_receipts")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn version_five_backfill_is_atomic_and_orders_collisions_by_id() -> Result<()> {
    let schema = format!(
        "{}\n{OWNED_CHUNKS}\n{RECEIPTS}\n{ANCHORED_EDGES}\n{PROPERTY_VISIBILITY}\nPRAGMA user_version=5;",
        development()
    );
    reject(&schema, "DROP INDEX idx_nodes_name_only")?;
    reject(&schema, "PRAGMA user_version=6")?;
    let (root, mut conn) = unversioned(&schema)?;
    conn.execute_batch(
        "INSERT INTO nodes (id, object_type, name, created_at, updated_at)
         VALUES ('b','place','Echo [North]','then','now'),
                ('a','place','Echo [North]','then','now');",
    )?;
    let original = catalog(&conn)?;
    // Fail the second allocation after the first handle is already staged.
    conn.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Update {
            table_name: "citation_handles",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))?;
    let error = Baseline::read(&conn)?.migrate(&mut conn, 4, 8).unwrap_err();
    assert!(error.to_string().contains("not authorized"), "{error}");
    assert!(Baseline::read(&conn)? == Baseline::PropertyVisibility);
    assert_eq!(catalog(&conn)?, original);
    drop(conn);

    let storage = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8)?;
    let conn = storage.conn.lock();
    assert!(Baseline::read(&conn)? == Baseline::Current);
    for (id, handle) in [("a", "place:echo-north"), ("b", "place:echo-north-2")] {
        assert!(
            conn.prepare("SELECT 1 FROM citation_handles WHERE node_id=? AND handle=?")?
                .exists([id, handle])?
        );
    }
    assert!(
        !conn
            .prepare("SELECT 1 FROM pending_import_index")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn version_four_upgrade_defaults_to_schema_without_rewriting_properties() -> Result<()> {
    let schema = format!(
        "{}\n{OWNED_CHUNKS}\n{RECEIPTS}\n{ANCHORED_EDGES}\nPRAGMA user_version=4;",
        development()
    );
    reject(&schema, "DROP INDEX idx_nodes_name_only")?;
    reject(&schema, "PRAGMA user_version=5")?;
    reject(&schema, "PRAGMA user_version=6")?;
    let (root, conn) = unversioned(&schema)?;
    conn.execute_batch(
        "INSERT INTO nodes VALUES ('a','location',NULL,'Town',' {  } ','then','now')",
    )?;
    let _storage = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8)?;
    assert!(Baseline::read(&conn)? == Baseline::Current);
    assert!(
        conn.prepare(
            "SELECT 1 FROM nodes WHERE id='a' AND properties=' {  } ' AND updated_at='now'
         AND visibility_overrides='{}'"
        )?
        .exists([])?
    );
    Ok(())
}

#[test]
fn version_three_upgrade_is_atomic_and_preserves_plain_facts() -> Result<()> {
    let schema = format!(
        "{}\n{OWNED_CHUNKS}\n{RECEIPTS}\nPRAGMA user_version=3;",
        development()
    );
    reject(&schema, "DROP INDEX idx_edges_target")?;
    reject(&schema, "ALTER TABLE edges ADD COLUMN extra TEXT")?;
    reject(&schema, "PRAGMA user_version=5")?;
    let (root, mut conn) = unversioned(&schema)?;
    conn.execute_batch(
        "INSERT INTO nodes VALUES ('a','location',NULL,'Town','{}','now','now'),
                                 ('b','location',NULL,'Port','{}','now','now');
         INSERT INTO edges VALUES ('b','a','road',0.25,' {  } ','then'),
                                  ('a','b','road',0.75,'{}','next'),
                                  ('a','a','road',2,'not json','later');
         INSERT INTO mutation_receipts VALUES ('request',zeroblob(32),'outcome');",
    )?;
    let original = catalog(&conn)?;
    conn.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::CreateIndex {
            index_name: "idx_edges_target",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))?;
    let error = Baseline::read(&conn)?.migrate(&mut conn, 4, 8).unwrap_err();
    assert!(error.to_string().contains("not authorized"), "{error}");
    assert!(Baseline::read(&conn)? == Baseline::Receipts);
    assert_eq!(catalog(&conn)?, original);
    drop(conn);

    let open = || KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8);
    let storage = open()?;
    let conn = storage.conn.lock();
    let version = || conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0));
    let before = version()?;
    drop(open()?);
    assert_eq!(version()?, before);
    assert!(Baseline::read(&conn)? == Baseline::Current);
    assert!(
        conn.prepare(
            "SELECT 1 FROM mutation_receipts WHERE request_id='request' AND outcome='outcome'"
        )?
        .exists([])?
    );
    for (src, dst, weight, metadata, created) in [
        ("b", "a", 0.25, " {  } ", "then"),
        ("a", "b", 0.75, "{}", "next"),
        ("a", "a", 2.0, "not json", "later"),
    ] {
        assert!(
            conn.prepare(
                "SELECT 1 FROM edges WHERE source_id=? AND target_id=? AND edge_type='road'
                 AND weight=? AND metadata=? AND created_at=?
                 AND source_collection='' AND source_key='' AND target_collection='' AND target_key=''",
            )?
            .exists(rusqlite::params![src, dst, weight, metadata, created])?
        );
    }
    let insert = |pair| {
        conn.execute(
            "INSERT INTO edges VALUES ('b','a','road',1,'{}','now',?,?,?,?)",
            pair,
        )
    };
    for invalid in [
        ["", "", "", ""],
        ["c", "", "", ""],
        ["", "k", "", ""],
        ["", "", "c", ""],
        ["", "", "", "k"],
    ] {
        assert!(insert(invalid).is_err());
    }
    for valid in [
        ["c", "k", "", ""],
        ["c", "other", "", ""],
        ["other", "k", "", ""],
        ["", "", "c", "k"],
        ["", "", "other", "k"],
        ["", "", "c", "other"],
        ["c", "k", "c", "k"],
    ] {
        insert(valid)?;
        assert!(insert(valid).is_err());
    }
    conn.execute("DELETE FROM nodes WHERE id='a'", [])?;
    assert!(!conn.prepare("SELECT 1 FROM edges")?.exists([])?);
    Ok(())
}

#[test]
fn concurrent_first_open_cannot_skip_the_width_guard() -> Result<()> {
    let root = tempdir()?;
    let mut first = Connection::open(root.path().join("knowledge.db"))?;
    let observed = Baseline::read(&first)?;
    assert!(observed == Baseline::Empty);
    // Another opener wins after our empty check but before to_latest, which
    // now has no steps to run. Its dimensions still govern the world.
    let winner = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8)?;
    assert!(observed.migrate(&mut first, 16, 8).is_err());
    assert_eq!(winner.get_stats()?.node_count, 0);
    Ok(())
}

#[test]
fn stale_empty_observation_must_not_complete_a_partial_schema() -> Result<()> {
    let (root, legacy) = unversioned(&development())?;
    let mut first = Connection::open(root.path().join("race.db"))?;
    let observed = Baseline::read(&first)?;
    let nodes: String = legacy.query_row(
        "SELECT sql FROM sqlite_schema WHERE name='nodes'",
        [],
        |r| r.get(0),
    )?;
    first.execute_batch(&nodes)?;
    assert!(observed.migrate(&mut first, 4, 8).is_err());
    assert_eq!(catalog(&first)?, [nodes]);
    Ok(())
}

#[test]
fn failure_after_table_copy_rolls_back_catalog_content_and_version() -> Result<()> {
    check_rollback_and_retry(RELEASE, false)?;
    check_rollback_and_retry(&development(), true)
}

fn check_rollback_and_retry(schema: &str, has_ticket: bool) -> Result<()> {
    let (root, mut conn) = unversioned(schema)?;
    conn.execute_batch(
        "INSERT INTO nodes VALUES ('a','location',NULL,'Town','{}','now','now');
         INSERT INTO chunks VALUES ('b','a','description','Manuscript',1,'now');",
    )?;
    if has_ticket {
        conn.execute_batch("INSERT INTO pending_import_index VALUES ('a',x'01');")?;
    }
    let original = catalog(&conn)?;
    conn.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::CreateTrigger {
            trigger_name: "chunks_ai",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))?;
    let error = Baseline::read(&conn)?.migrate(&mut conn, 4, 8).unwrap_err();
    assert!(error.to_string().contains("not authorized"), "{error}");
    assert!(Baseline::read(&conn)? == Baseline::Legacy);
    assert_eq!(catalog(&conn)?, original);
    assert!(
        conn.prepare("SELECT 1 FROM chunks_fts WHERE chunks_fts MATCH 'Manuscript'")?
            .exists([])?
    );
    if has_ticket {
        assert!(
            conn.prepare("SELECT 1 FROM pending_import_index WHERE ticket=x'01'")?
                .exists([])?
        );
    }
    drop(conn);
    // A different active profile must not change either legacy catalog on upgrade.
    let storage = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 16, 32)?;
    assert_eq!(storage.get_stats()?.chunk_count, 1);
    drop(storage);
    let open = || KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8);
    let storage = open()?;
    let conn = storage.conn.lock();
    assert!(Baseline::read(&conn)? == Baseline::Current);
    assert_eq!(
        conn.prepare("SELECT 1 FROM pending_import_index")?
            .exists([])?,
        has_ticket
    );
    let version = || conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0));
    let before = version()?;
    let again = open()?;
    assert_eq!(again.get_stats()?.chunk_count, 1);
    assert_eq!(version()?, before);
    Ok(())
}
