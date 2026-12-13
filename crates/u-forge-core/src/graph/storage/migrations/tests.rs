use super::*;
use crate::KnowledgeGraphStorage;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use tempfile::{TempDir, tempdir};

fn unversioned() -> Result<(TempDir, Connection)> {
    let root = tempdir()?;
    // Register vec0 on a separate, freshly created world.
    KnowledgeGraphStorage::new(&root.path().join("fresh"))?;
    let conn = Connection::open(root.path().join("knowledge.db"))?;
    conn.execute_batch(&format!(
        include_str!("001.sql"),
        embedding_dimensions = 4,
        high_quality_embedding_dimensions = 8,
    ))?;
    Ok((root, conn))
}

#[test]
fn reject_unknown_or_incomplete_worlds_without_adopting_them() -> Result<()> {
    for change in [
        "PRAGMA user_version=1",
        "PRAGMA user_version=2", // valid number but wrong schema
        "PRAGMA user_version=3",
        "ALTER TABLE nodes ADD COLUMN unknown TEXT",
        "DROP TRIGGER chunks_ad",
        "DROP TABLE pending_import_index",
        "DELETE FROM schema_metadata WHERE key='chunks_vec_dims'",
        "UPDATE schema_metadata SET value='12' WHERE key='chunks_vec_hq_dims'",
    ] {
        let (root, conn) = unversioned()?;
        conn.execute_batch(change)?;
        drop(conn);
        let before = std::fs::read(root.path().join("knowledge.db"))?;
        assert!(
            KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8).is_err(),
            "accepted {change}"
        );
        assert_eq!(std::fs::read(root.path().join("knowledge.db"))?, before);
    }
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
    let (root, legacy) = unversioned()?;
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
    let (root, mut conn) = unversioned()?;
    conn.execute_batch(
        "INSERT INTO nodes VALUES ('a','location',NULL,'Town','{}','now','now');
         INSERT INTO chunks VALUES ('b','a','description','Manuscript',1,'now');
         INSERT INTO pending_import_index VALUES ('a',x'01');",
    )?;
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
    assert!(
        conn.prepare("SELECT 1 FROM pending_import_index WHERE ticket=x'01'")?
            .exists([])?
    );
    drop(conn);
    let open = || KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8);
    let storage = open()?;
    let conn = storage.conn.lock();
    assert!(Baseline::read(&conn)? == Baseline::Current);
    let version = || conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0));
    let before = version()?;
    let again = open()?;
    assert_eq!(again.get_stats()?.chunk_count, 1);
    assert_eq!(version()?, before);
    Ok(())
}
