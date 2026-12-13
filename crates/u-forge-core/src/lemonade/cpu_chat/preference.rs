use std::{fs, io::Write, path::PathBuf};

use anyhow::{Context, Result, ensure};
use toml_edit::{DocumentMut, Item, Value};

use crate::{AppConfig, routing_activation::RoutingMode};

const KEY: &str = "manual_routing_preference";

/// One owner for the mode field of the actual profile. Do not overwrite a
/// profile that was edited or replaced after we qualified the session.
pub(super) struct PreferenceFile {
    path: PathBuf,
    text: String,
    pub(super) standard_unchanged: bool,
}

impl PreferenceFile {
    pub(super) fn open(config: &AppConfig) -> Result<Self> {
        let path = config
            .source_path
            .clone()
            .context("Native CPU chat requires a saved profile")?;
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "Routing preference needs a regular profile file"
        );
        let text = fs::read_to_string(&path)?;
        let on_disk = AppConfig::parse_profile(&text)?;
        super::validate(&on_disk)?;
        ensure!(
            on_disk.manual_routing_preference == config.manual_routing_preference,
            "Routing preference changed on disk; restart to requalify it"
        );
        let standard_unchanged = config.embedding.native_cpu_standard_model
            == on_disk.embedding.native_cpu_standard_model
            && super::standard::select(config).ok() == super::standard::select(&on_disk).ok();
        Ok(Self {
            path,
            text,
            standard_unchanged,
        })
    }

    pub(super) fn commit(&mut self, requested: RoutingMode) -> Result<()> {
        let metadata = fs::symlink_metadata(&self.path)?;
        ensure!(
            metadata.is_file() && fs::read_to_string(&self.path)? == self.text,
            "Profile was edited outside this session; restart before changing routing"
        );
        let mut document = self.text.parse::<DocumentMut>()?;
        match requested {
            RoutingMode::Legacy => {
                document.remove(KEY);
            }
            new => {
                let mut value = Value::from(match new {
                    RoutingMode::Performance => "performance",
                    RoutingMode::PowerSaver => "power_saver",
                    RoutingMode::Legacy => unreachable!(),
                });
                if let Some(old) = document.get(KEY).and_then(Item::as_value) {
                    *value.decor_mut() = old.decor().clone();
                }
                document[KEY] = Item::Value(value);
            }
        }
        let next = document.to_string();
        let parent = self
            .path
            .parent()
            .context("Profile has no parent directory")?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.as_file().set_permissions(metadata.permissions())?;
        temp.write_all(next.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path)
            .context("Replacing the routing preference file")?;
        // Rename is the commit point; no fallible steps after this.
        self.text = next;
        Ok(())
    }
}
