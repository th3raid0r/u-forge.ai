//! Profile compatibility and rollback fixtures for independent routing opt-ins.

use std::io::Write as _;

use super::*;
use crate::routing_policy::ManualRoutingPreference::{self, Performance, PowerSaver};

const LEGACY: &str = include_str!("fixtures/legacy.toml");
const CUSTOM: &str = include_str!("fixtures/initialized-custom.toml");
const UNRELATED: &str = include_str!("fixtures/unrelated-keys.toml");
const PACKAGED: &str = include_str!("../../../../defaults/config/u-forge.toml");
const KEY: &str = "manual_routing_preference";

fn profile(toml: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, toml).unwrap();
    (dir, path)
}

fn staged_document(text: &str) -> Result<(Option<ManualRoutingPreference>, toml::Table)> {
    let mut document: toml::Table = toml::from_str(text)?;
    let preference = document
        .remove(KEY)
        .map(toml::Value::try_into)
        .transpose()?;
    Ok((preference, document))
}

// Exercise atomic edit/rollback on fixtures that may include unknown keys.
// The guarantee is semantic retention of unrelated TOML;
// document rendering can normalize formatting and remove key-attached decor.
fn edit_fixture(path: &Path, preference: Option<ManualRoutingPreference>) -> Result<()> {
    use toml_edit::{DocumentMut, Item, Value};

    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        bail!(
            "configuration path is not a regular file: {}",
            path.display()
        );
    }
    let text = std::fs::read_to_string(path)?;
    let mut document = text.parse::<DocumentMut>()?;
    if document
        .get(KEY)
        .is_some_and(|item| item.as_str().is_none())
    {
        bail!("{KEY} in {} is not a string", path.display());
    }
    match preference {
        Some(mode) => {
            let serialized = toml::Value::try_from(mode)?;
            let name = serialized
                .as_str()
                .context("invalid serialized routing preference")?;
            let mut value = Value::from(name);
            if let Some(existing) = document.get(KEY).and_then(Item::as_value) {
                if existing.as_str() == value.as_str() {
                    return Ok(());
                }
                *value.decor_mut() = existing.decor().clone();
            }
            document[KEY] = Item::Value(value);
        }
        None if document.remove(KEY).is_none() => return Ok(()),
        None => {}
    }
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("no fixture parent")?)?;
    temp.as_file().set_permissions(metadata.permissions())?;
    temp.write_all(document.to_string().as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .context("persisting staged routing fixture")?;
    Ok(())
}

#[test]
fn ordinary_chat_modes_preserve_effective_profiles_and_are_independent_of_the_pilot() {
    // Keep exercising the flat writer with the packaged Performance settings.
    let mut flat = AppConfig::parse_profile(PACKAGED).unwrap();
    flat.chat.routing_preference = None;
    let flat = toml::to_string(&flat).unwrap();
    for source in [LEGACY, CUSTOM, &flat] {
        let (_dir, path) = profile(source);
        let mut saved = AppConfig::load(&path).unwrap();
        let original = toml::Value::try_from(&saved).unwrap();
        assert!(saved.chat.routing_preference.is_none());
        for mode in [Some(PowerSaver), Some(Performance), None] {
            let mut desired = saved.clone();
            desired.chat.routing_preference = mode;
            saved.persist_settings(&desired).unwrap();
            saved = AppConfig::load(&path).unwrap();
            assert_eq!(saved.chat.routing_preference, mode);
            assert!(saved.manual_routing_preference.is_none());
            let mut restored = saved.clone();
            restored.chat.routing_preference = None;
            assert_eq!(toml::Value::try_from(restored).unwrap(), original);
        }
    }
    let (_dir, path) = profile(
        "manual_routing_preference = 'performance'\n[chat]\nrouting_preference = 'power_saver'\n",
    );
    let both = AppConfig::load(&path).unwrap();
    assert_eq!(both.chat.routing_preference, Some(PowerSaver));
    assert_eq!(both.manual_routing_preference, Some(Performance));
    for invalid in ["'follow_system'", "'legacy'", "false"] {
        std::fs::write(&path, format!("[chat]\nrouting_preference = {invalid}")).unwrap();
        assert!(AppConfig::load(&path).is_err());
    }
}

#[test]
fn live_config_accepts_only_typed_opt_in() {
    for (value, expected) in [("performance", Performance), ("power_saver", PowerSaver)] {
        let source = format!("{KEY} = '{value}'\n{CUSTOM}");
        let (_dir, path) = profile(&source);
        assert_eq!(
            AppConfig::load(&path).unwrap().manual_routing_preference,
            Some(expected)
        );
        assert_eq!(staged_document(&source).unwrap().0, Some(expected));
    }
    for unsupported in ["'follow_system'", "'legacy'", "true"] {
        let source = format!("{KEY} = {unsupported}\n{CUSTOM}");
        let (_dir, path) = profile(&source);
        assert!(AppConfig::load(&path).is_err());
        assert!(staged_document(&source).is_err());
    }
}

#[test]
fn staged_fixture_round_trips_legacy_custom_and_packaged_profiles() {
    for source in [LEGACY, CUSTOM, PACKAGED] {
        let (_dir, path) = profile(source);
        let live_before = toml::Value::try_from(AppConfig::load(&path).unwrap()).unwrap();
        let (preference, baseline) = staged_document(source).unwrap();
        assert_eq!(preference, None);
        edit_fixture(&path, None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        for mode in [PowerSaver, Performance] {
            edit_fixture(&path, Some(mode)).unwrap();
            let edited = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                staged_document(&edited).unwrap(),
                (Some(mode), baseline.clone())
            );
            edit_fixture(&path, Some(mode)).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        }
        edit_fixture(&path, None).unwrap();
        let rolled_back = std::fs::read_to_string(&path).unwrap();
        assert_eq!(staged_document(&rolled_back).unwrap(), (None, baseline));
        assert_eq!(
            toml::Value::try_from(AppConfig::load(&path).unwrap()).unwrap(),
            live_before
        );
    }
}

#[test]
fn existing_legacy_settings_save_preserves_effective_lane_restrictions() {
    let (_dir, path) = profile(LEGACY);
    let before = AppConfig::load(&path).unwrap();
    before.persist_settings(&before).unwrap();
    let restarted = AppConfig::load(&path).unwrap();
    assert!(restarted.lemonade.hardware_profile_initialized);
    let cpu_only = EmbeddingLaneConfig {
        npu_enabled: false,
        llamacpp_device: LlamaCppDevice::Cpu,
    };
    assert_eq!(restarted.embedding.standard, cpu_only);
    assert_eq!(restarted.embedding.high_quality, cpu_only);
    assert!(restarted.embedding.high_quality_embedding);
    assert_eq!(
        (
            restarted.embedding.npu_weight,
            restarted.embedding.gpu_weight,
            restarted.embedding.cpu_weight
        ),
        (1, 321, 75)
    );
    assert_eq!(restarted.reranking.llamacpp_device, LlamaCppDevice::Cpu);
    assert_eq!(
        restarted.models.default_gpu_runtime,
        GpuRuntimePreference::Vulkan
    );
    assert_eq!(restarted.chat.preferred_device, ChatDevice::Cpu);
    assert_eq!(restarted.chat.cpu.model.as_deref(), Some("local-chat-GGUF"));
    let migrated = std::fs::read_to_string(&path).unwrap();
    assert!(!migrated.contains("gpu_enabled"));
    assert!(!migrated.contains("cpu_enabled"));
    assert!(!migrated.contains(KEY));
    restarted.persist_settings(&restarted).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), migrated);
}

#[test]
fn staged_fixture_retains_unrecognized_values_without_weakening_strict_load() {
    let (_dir, path) = profile(UNRELATED);
    let (_, unrelated) = staged_document(UNRELATED).unwrap();
    edit_fixture(&path, Some(PowerSaver)).unwrap();
    let edited = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        edited,
        UNRELATED.replace("\"performance\"", "\"power_saver\"")
    );
    assert_eq!(
        staged_document(&edited).unwrap(),
        (Some(PowerSaver), unrelated.clone())
    );

    edit_fixture(&path, None).unwrap();
    let rolled_back = std::fs::read_to_string(&path).unwrap();
    assert_eq!(staged_document(&rolled_back).unwrap(), (None, unrelated));
    let error = AppConfig::load(&path).unwrap_err().to_string();
    assert!(
        error.contains("unknown field") && error.contains("future"),
        "{error}"
    );
}

#[test]
fn staged_fixture_rollback_retains_values_when_editor_normalizes_bytes() {
    let source = format!(
        "# comment attached to mode\n{KEY} = 'power_saver' # inline mode comment\n{LEGACY}"
    )
    .trim_end_matches('\n')
    .replace('\n', "\r\n");
    let (_dir, path) = profile(&source);
    let (preference, baseline) = staged_document(&source).unwrap();
    assert_eq!(preference, Some(PowerSaver));
    edit_fixture(&path, Some(PowerSaver)).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);

    edit_fixture(&path, None).unwrap();
    let rolled_back = std::fs::read_to_string(&path).unwrap();
    assert_eq!(staged_document(&rolled_back).unwrap(), (None, baseline));
    assert!(!rolled_back.contains('\r'));
    assert!(rolled_back.ends_with('\n'));
    assert!(!rolled_back.contains("comment attached to mode"));
    assert!(!rolled_back.contains("inline mode comment"));
    assert!(rolled_back.contains("# Pre-lane hardware profile."));
    let config = AppConfig::load(&path).unwrap();
    assert_eq!(config.chat.cpu.model.as_deref(), Some("local-chat-GGUF"));
}

#[test]
fn staged_fixture_edit_does_not_clobber_malformed_or_create_missing_files() {
    for source in [
        "[embedding\n",
        "[manual_routing_preference]\nunknown = 17\n",
    ] {
        let (_dir, path) = profile(source);
        assert!(edit_fixture(&path, Some(PowerSaver)).is_err());
        assert!(edit_fixture(&path, None).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        std::fs::remove_file(&path).unwrap();
        assert!(edit_fixture(&path, Some(PowerSaver)).is_err());
        assert!(!path.exists());
    }
}

#[cfg(unix)]
#[test]
fn staged_fixture_edit_preserves_permissions_and_rejects_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (dir, path) = profile(CUSTOM);
    let link = dir.path().join("link.toml");
    symlink(&path, &link).unwrap();
    assert!(edit_fixture(&link, Some(PowerSaver)).is_err());
    assert_eq!(std::fs::read_to_string(&link).unwrap(), CUSTOM);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    edit_fixture(&path, Some(PowerSaver)).unwrap();
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o640
    );
}
