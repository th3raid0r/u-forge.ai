use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use toml_edit::{DocumentMut, Item, Value};

use crate::{AppConfig, config::try_lock_profile, routing_activation::RoutingMode};

const KEY: &str = "manual_routing_preference";

/// One owner for the mode field of the actual profile. Reject observed
/// changes to the qualified snapshot, including unrelated edits.
pub(in crate::lemonade) struct PreferenceFile {
    path: PathBuf,
    text: String,
    pub(super) standard_unchanged: bool,
}

impl PreferenceFile {
    pub(in crate::lemonade) fn open(config: &AppConfig) -> Result<Self> {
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

    pub(in crate::lemonade) fn commit(
        &mut self,
        requested: RoutingMode,
        before_rename: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.commit_after_staging(requested, |_| {}, before_rename)
    }

    fn commit_after_staging(
        &mut self,
        requested: RoutingMode,
        after_staging: impl FnOnce(&Path),
        before_rename: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let _lock = try_lock_profile(&self.path)?;
        let metadata = self.check_observed_profile()?;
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
        after_staging(temp.path());
        // Catch edits made while staging. This is not a filesystem CAS: an
        // editor ignoring the sidecar lock can still race this check/rename.
        self.check_observed_profile()?;
        before_rename()?;
        temp.persist(&self.path)
            .map_err(|error| error.error)
            .context("Replacing the routing preference file")?;
        // Rename is the commit point; no fallible steps after this.
        self.text = next;
        Ok(())
    }

    fn check_observed_profile(&self) -> Result<fs::Metadata> {
        let metadata = fs::symlink_metadata(&self.path)?;
        ensure!(
            metadata.is_file() && fs::read_to_string(&self.path)? == self.text,
            "Profile was edited outside this session; restart before changing routing"
        );
        Ok(metadata)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = "# profile\nmanual_routing_preference = 'performance' # keep comment\n[chat]\npreferred_device = 'cpu'\n[chat.cpu]\nmodel = 'Gemma-4-E4B-it-GGUF'\n";

    fn preference(dir: &Path) -> PreferenceFile {
        let path = dir.join("u-forge.toml");
        fs::write(&path, PROFILE).unwrap();
        PreferenceFile::open(&AppConfig::load(&path).unwrap()).unwrap()
    }

    #[test]
    fn edit_after_staging_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let mut prefs = preference(dir.path());
        let path = prefs.path.clone();
        let edited = format!(
            "{}\n# removed opt-in in an editor\n",
            PROFILE.replace(
                "manual_routing_preference = 'performance' # keep comment\n",
                ""
            )
        );
        let error = prefs
            .commit_after_staging(
                RoutingMode::PowerSaver,
                |staged| {
                    assert!(fs::read_to_string(staged).unwrap().contains("power_saver"));
                    let editor_temp = dir.path().join("editor-save");
                    fs::write(&editor_temp, &edited).unwrap();
                    fs::rename(editor_temp, &path).unwrap();
                },
                || panic!("changed profile must abort before rename"),
            )
            .unwrap_err();
        assert!(error.to_string().contains("Profile was edited"));
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    }

    #[test]
    fn writers_share_one_lock_across_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = preference(dir.path());
        let config = AppConfig::load(&writer.path).unwrap();
        let mut stale = PreferenceFile::open(&config).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.path().join("u-forge.toml.lock"))
            .unwrap();
        lock.lock().unwrap();
        let error = writer
            .commit(RoutingMode::PowerSaver, || {
                panic!("no staging under contention")
            })
            .unwrap_err();
        assert!(error.is::<crate::config::ProfileBusy>());
        assert_eq!(fs::read_to_string(&writer.path).unwrap(), PROFILE);
        lock.unlock().unwrap();
        writer
            .commit(RoutingMode::PowerSaver, || {
                assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
                Ok(())
            })
            .unwrap();
        stale.commit(RoutingMode::Legacy, || Ok(())).unwrap_err();
        config
            .persist_ui_settings(20.0, 22.0, false, false)
            .unwrap();
        let saved = fs::read_to_string(&writer.path).unwrap();
        assert!(saved.contains("power_saver\" # keep comment"));
        assert!(saved.contains("font_size = 20.0"));
        assert!(lock.try_lock().is_ok());
    }

    #[test]
    fn failed_rename_keeps_file_and_baseline_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut prefs = preference(dir.path());
        let error = prefs
            .commit_after_staging(
                RoutingMode::PowerSaver,
                |staged| {
                    // Let the real replacement syscall fail without changing the profile.
                    fs::remove_file(staged).unwrap();
                },
                || Ok(()),
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "Replacing the routing preference file");
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(fs::read_to_string(&prefs.path).unwrap(), PROFILE);
        prefs.commit(RoutingMode::PowerSaver, || Ok(())).unwrap();
        assert!(
            fs::read_to_string(&prefs.path)
                .unwrap()
                .contains("power_saver\" # keep comment")
        );
    }
}
