use super::{Library, LibraryError, Result};
use rusqlite::params;
use uuid::Uuid;

/// The default group has a stable identity even if its name changes.
pub const UNGROUPED: i64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: i64,
    pub name: String,
    pub subscribed: bool,
}

fn group_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() {
        return Err(LibraryError::EmptyGroupName);
    }
    Ok(name)
}

impl Library {
    pub fn groups(&self, world: Uuid) -> Result<Vec<Group>> {
        let mut list = self.0.prepare(
            "SELECT g.group_id, name, coalesce(subscribed, g.group_id = ?2)
             FROM groups g LEFT JOIN subscriptions s ON s.group_id = g.group_id AND world_id = ?1
             ORDER BY g.group_id",
        )?;
        let rows = list.query_map(params![world.to_string(), UNGROUPED], |row| {
            Ok(Group {
                id: row.get(0)?,
                name: row.get(1)?,
                subscribed: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn create_group(&self, name: &str) -> Result<i64> {
        Ok(self.0.query_row(
            "INSERT INTO groups (name) VALUES (?1) RETURNING group_id",
            params![group_name(name)?],
            |row| row.get(0),
        )?)
    }

    pub fn rename_group(&self, id: i64, name: &str) -> Result<()> {
        if self.0.execute(
            "UPDATE groups SET name = ?2 WHERE group_id = ?1",
            params![id, group_name(name)?],
        )? == 0
        {
            return Err(LibraryError::UnknownGroup(id));
        }
        Ok(())
    }

    pub fn move_document(&self, document: Uuid, group: i64) -> Result<()> {
        if self.0.execute(
            "UPDATE documents SET group_id = ?2 WHERE document_id = ?1",
            params![document.to_string(), group],
        )? == 0
        {
            return Err(LibraryError::UnknownDocument(document));
        }
        Ok(())
    }

    pub fn set_subscription(&self, world: Uuid, group: i64, subscribed: bool) -> Result<()> {
        self.0.execute(
            "INSERT INTO subscriptions (world_id, group_id, subscribed) VALUES (?1, ?2, ?3)
             ON CONFLICT (world_id, group_id) DO UPDATE SET subscribed = excluded.subscribed",
            params![world.to_string(), group, subscribed],
        )?;
        Ok(())
    }
}
