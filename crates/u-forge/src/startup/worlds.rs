//! Profile-local directory bookmarks. Listing them never opens a campaign.
use super::*;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedWorld {
    pub name: String,
    pub path: PathBuf,
}

pub(crate) struct Worlds {
    db: Connection,
    directory: PathBuf,
    configured: Option<PathBuf>,
}

// Resolve existing symlinks before applying "..". Even when a missing
// component prevents canonicalizing the whole path, e.g. new/../Harbour,
// creation must compare and use the same destination as the bookmark.
fn destination(absolute: &Path) -> PathBuf {
    let mut path = PathBuf::new();
    for part in absolute.components() {
        if part == std::path::Component::ParentDir {
            path.pop();
        } else {
            path.push(part);
            if let Ok(real) = path.canonicalize() {
                path = real;
            }
        }
    }
    path
}

// A failed import belongs to the allocated file, not to any legacy world
// later restored at that path. Identify it without opening or migrating it.
fn allocation_id(metadata: std::fs::Metadata) -> String {
    let created = metadata
        .created()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_nanos());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}:{created}", metadata.dev(), metadata.ino())
    }
    #[cfg(not(unix))]
    created.to_string()
}

impl Worlds {
    pub fn load(data: &Path, configured: &Path) -> Result<Self> {
        let db = Connection::open(data.join("worlds.db"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS worlds (path TEXT PRIMARY KEY, name TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS pending_databases (file_id TEXT PRIMARY KEY);",
        )?;
        // Legacy storage joined "knowledge.db" to the setting, so a blank
        // setting could already have a graph in the working directory.
        let blank = configured.as_os_str().is_empty();
        let path = if blank {
            std::env::current_dir()?
        } else {
            std::path::absolute(configured)?
        };
        let path = destination(&path);
        // An inaccessible path is still a useful bookmark: selecting it reports the error.
        let database = path.join("knowledge.db").metadata();
        let existing = !matches!(&database, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        let worlds = Self {
            db,
            directory: data.join("worlds"),
            configured: (!blank && !existing).then(|| path.clone()),
        };
        if existing && !worlds.bookmarked(&path)? {
            let name = match path.file_name().and_then(|s| s.to_str()) {
                None | Some("db") => "My universe",
                Some(name) => name,
            };
            worlds.db.execute(
                "INSERT INTO worlds(path,name)
                 SELECT ?1,?2 WHERE NOT EXISTS (SELECT 1 FROM pending_databases WHERE file_id=?3)
                 ON CONFLICT(path) DO NOTHING",
                params![
                    path.to_string_lossy(),
                    name,
                    database.ok().map(allocation_id)
                ],
            )?;
        }
        Ok(worlds)
    }

    // Fallback bookmarks retain the spelling of XDG_DATA_HOME, which can
    // itself be a symlink. Compare them just like configured destinations.
    fn bookmarked(&self, path: &Path) -> Result<bool> {
        Ok(self
            .list()?
            .iter()
            .any(|world| world.path == path || destination(&world.path) == path))
    }

    pub fn list(&self) -> Result<Vec<SavedWorld>> {
        let mut query = self
            .db
            .prepare("SELECT name,path FROM worlds ORDER BY rowid")?;
        Ok(query
            .query_map([], |row| {
                Ok(SavedWorld {
                    name: row.get(0)?,
                    path: PathBuf::from(row.get::<_, String>(1)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    // Reserve a distinct directory even if two launches race or a bookmarked
    // folder is offline. Never choose a destination by counting files on disk.
    pub fn allocate(&self) -> Result<PathBuf> {
        // A legacy workspace can outlive its graph, even before it has a bookmark.
        if let Some(path) = &self.configured
            && !self.bookmarked(path)?
            && !path.join("chat_history.db").try_exists()?
            && !crate::dock_state::DockState::state_path(path).try_exists()?
        {
            std::fs::create_dir_all(path)?;
            // Setup opens a graph before validating imports. Record our claim
            // before another launch can adopt that file as a legacy world.
            // A schema-less legacy graph is otherwise indistinguishable from
            // a failed import. Only remember() publishes a new workspace.
            let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
            match File::create_new(path.join("knowledge.db")) {
                Ok(file) => {
                    tx.execute(
                        "INSERT INTO pending_databases(file_id) VALUES (?1) ON CONFLICT DO NOTHING",
                        [allocation_id(file.metadata()?)],
                    )?;
                    tx.commit()?;
                    return Ok(path.clone());
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        std::fs::create_dir_all(&self.directory)?;
        Ok(tempfile::Builder::new()
            .prefix("world-")
            .tempdir_in(&self.directory)?
            .keep())
    }

    pub fn remember(&self, world: &SavedWorld) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO worlds(path,name) VALUES (?1,?2) ON CONFLICT(path) DO UPDATE SET name=excluded.name",
            params![world.path.to_string_lossy(), world.name],
        )?;
        tx.execute(
            "DELETE FROM pending_databases WHERE file_id=?1",
            [allocation_id(world.path.join("knowledge.db").metadata()?)],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_database_setting_keeps_saved_worlds_accessible() -> Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path();
        let port = data.join("Salt Harbour");
        let original = KnowledgeGraph::new(&port)?.world_id()?;
        Worlds::load(data, &port)?;
        let worlds = Worlds::load(data, Path::new(""))?;
        let saved = &worlds.list()?[0];
        assert_eq!(saved.path, port);
        assert_eq!(
            KnowledgeGraph::open_existing(&saved.path)?.world_id()?,
            original
        );
        Ok(())
    }

    #[test]
    fn fresh_database_setting_is_used_once_even_if_the_world_goes_missing() -> Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path();
        let port = data.join("Salt Harbour");
        let original = KnowledgeGraph::new(&port)?.world_id()?;
        Worlds::load(data, &port)?;
        let coast = data.join("Campaigns/Storm Coast");
        let worlds = Worlds::load(data, &coast)?;
        assert!(!coast.exists());
        let other_launch = Worlds::load(data, &coast)?;
        let path = worlds.allocate()?;
        assert_eq!(path, coast);
        assert_ne!(other_launch.allocate()?, coast);
        let second = KnowledgeGraph::new(&path)?.world_id()?;
        assert_ne!(second, original);
        worlds.remember(&SavedWorld {
            name: "Storm Coast".into(),
            path,
        })?;
        std::fs::rename(&coast, data.join("away"))?;
        let worlds = Worlds::load(data, &coast)?;
        let third = KnowledgeGraph::new(&worlds.allocate()?)?.world_id()?;
        assert_ne!(third, second);
        assert_ne!(third, original);
        assert!(!coast.exists());
        assert_eq!(worlds.list()?.len(), 2);
        Ok(())
    }

    #[test]
    fn missing_bookmark_cannot_be_reclaimed_through_a_missing_parent() -> Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path();
        let port = data.join("campaigns/Harbour");
        let original = KnowledgeGraph::new(&port)?.world_id()?;
        Worlds::load(data, &port)?;
        let away = data.join("away");
        std::fs::rename(&port, &away)?;
        let alias = data.join("campaigns/new/../Harbour");
        let worlds = Worlds::load(data, &alias)?;
        let station = SavedWorld {
            name: "Asterion Station".into(),
            path: worlds.allocate()?,
        };
        assert!(!port.exists());
        assert_ne!(KnowledgeGraph::new(&station.path)?.world_id()?, original);
        worlds.remember(&station)?;
        std::fs::rename(away, &port)?;
        let rows = Worlds::load(data, &alias)?.list()?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].path, port);
        assert_eq!(KnowledgeGraph::open_existing(&port)?.world_id()?, original);
        assert_eq!(rows[1], station);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn fallback_bookmark_survives_a_symlinked_data_home() -> Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path().join("share");
        std::os::unix::fs::symlink(home.path(), &data)?;
        let worlds = Worlds::load(&data, Path::new(""))?;
        let port = SavedWorld {
            name: "Salt Harbour".into(),
            path: worlds.allocate()?,
        };
        let original = KnowledgeGraph::new(&port.path)?.world_id()?;
        worlds.remember(&port)?;
        let away = home.path().join("away");
        std::fs::rename(&port.path, &away)?;

        let worlds = Worlds::load(&data, &port.path)?;
        let station = SavedWorld {
            name: "Asterion Station".into(),
            path: worlds.allocate()?,
        };
        assert!(!port.path.exists());
        assert_ne!(KnowledgeGraph::new(&station.path)?.world_id()?, original);
        worlds.remember(&station)?;

        std::fs::rename(away, &port.path)?;
        let rows = Worlds::load(&data, &port.path)?.list()?;
        assert_eq!(rows, [port, station]);
        assert_eq!(
            KnowledgeGraph::open_existing(&rows[0].path)?.world_id()?,
            original
        );
        Ok(())
    }

    #[test]
    fn pending_setup_does_not_hide_a_restored_legacy_world() -> Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path();
        let port = data.join("Salt Harbour");
        let original = KnowledgeGraph::new(&port)?.world_id()?;
        let away = data.join("away");
        std::fs::rename(&port, &away)?;

        let allocated = Worlds::load(data, &port)?.allocate()?;
        assert_eq!(allocated, port);
        assert_ne!(KnowledgeGraph::new(&allocated)?.world_id()?, original);
        assert!(Worlds::load(data, &port)?.list()?.is_empty());

        std::fs::rename(&port, data.join("failed"))?;
        std::fs::rename(away, &port)?;
        let rows = Worlds::load(data, &port)?.list()?;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            KnowledgeGraph::open_existing(&rows[0].path)?.world_id()?,
            original
        );
        Ok(())
    }

    #[test]
    fn saved_worlds_include_configured_and_unavailable_paths_once() -> Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path();
        let port = data.join("Salt Harbour");
        assert!(Worlds::load(data, &port)?.list()?.is_empty());
        let original = KnowledgeGraph::new(&port)?.world_id()?;
        let worlds = Worlds::load(data, &port)?;
        assert_eq!(
            worlds.list()?,
            [SavedWorld {
                name: "Salt Harbour".into(),
                path: port.clone()
            }]
        );
        let station = SavedWorld {
            name: "Asterion Station".into(),
            path: worlds.allocate()?,
        };
        assert_ne!(KnowledgeGraph::new(&station.path)?.world_id()?, original);
        worlds.remember(&station)?;
        drop(worlds);
        std::fs::rename(&port, data.join("away"))?;
        let worlds = Worlds::load(data, &station.path)?;
        let list = worlds.list()?;
        assert_eq!(list.len(), 2);
        assert_eq!(list[1], station);
        let timeline = StartupTimeline::default();
        assert!(reopen_world(&list[0].path, &timeline).is_err());
        assert!(!port.exists());
        assert!(reopen_world(&list[1].path, &timeline).is_ok());
        assert_eq!(worlds.list()?, list);
        Ok(())
    }
}
