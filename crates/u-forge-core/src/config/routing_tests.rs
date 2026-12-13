use super::*;
use ManualRoutingPreference::{Performance, PowerSaver};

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

#[test]
fn routing_preference_is_an_explicit_typed_opt_in() {
    let default = AppConfig::default();
    assert_eq!(default.manual_routing_preference, None);
    assert!(!toml::to_string(&default).unwrap().contains(KEY));
    for (value, expected) in [("performance", Performance), ("power_saver", PowerSaver)] {
        let source = format!("{KEY} = '{value}'\n{CUSTOM}");
        let (_dir, path) = profile(&source);
        assert_eq!(
            AppConfig::load(&path).unwrap().manual_routing_preference,
            Some(expected)
        );
    }
    for unsupported in ["'follow_system'", "'legacy'", "true"] {
        let (_dir, path) = profile(&format!("{KEY} = {unsupported}\n{CUSTOM}"));
        assert!(
            AppConfig::load(&path)
                .unwrap_err()
                .to_string()
                .contains(KEY)
        );
    }
}

#[test]
fn staged_edit_round_trips_legacy_custom_and_packaged_profiles_without_reseeding() {
    for source in [LEGACY, CUSTOM, PACKAGED] {
        let (_dir, path) = profile(source);
        let before = AppConfig::load(&path).unwrap();
        let baseline = toml::Value::try_from(&before).unwrap();
        assert_eq!(before.manual_routing_preference, None);
        before.persist_manual_routing_preference(None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        for mode in [PowerSaver, Performance] {
            assert_eq!(
                before
                    .persist_manual_routing_preference(Some(mode))
                    .unwrap(),
                path
            );
            let after_save = std::fs::read_to_string(&path).unwrap();
            // Only the opted-in key may change, preserving even legacy keys and comments byte-for-byte.
            assert_eq!(
                after_save
                    .lines()
                    .filter(|line| !line.starts_with(KEY))
                    .collect::<Vec<_>>(),
                source.lines().collect::<Vec<_>>()
            );
            let mut restarted = AppConfig::load(&path).unwrap();
            assert_eq!(restarted.manual_routing_preference.take(), Some(mode));
            assert_eq!(toml::Value::try_from(&restarted).unwrap(), baseline);
            restarted
                .persist_manual_routing_preference(Some(mode))
                .unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), after_save);
        }
        before.persist_manual_routing_preference(None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        assert_eq!(
            AppConfig::load(&path).unwrap().manual_routing_preference,
            None
        );
    }
}

#[test]
fn existing_legacy_save_migration_preserves_effective_lane_restrictions_and_manual_opt_in() {
    for mode in [None, Some(PowerSaver)] {
        let (_dir, path) = profile(LEGACY);
        let before = AppConfig::load(&path).unwrap();
        before.persist_manual_routing_preference(mode).unwrap();
        // Existing Settings does not own this key: even a stale settings snapshot must not reset it.
        before.persist_settings(&before).unwrap();
        let restarted = AppConfig::load(&path).unwrap();
        assert_eq!(restarted.manual_routing_preference, mode);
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
        restarted.persist_settings(&restarted).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), migrated);
    }
}

#[test]
fn staged_save_preserves_unrecognized_keys_without_weakening_strict_load() {
    let (_dir, path) = profile(UNRELATED);
    assert!(AppConfig::load(&path).is_err());
    let config = AppConfig {
        source_path: Some(path.clone()),
        ..AppConfig::default()
    };
    config
        .persist_manual_routing_preference(Some(PowerSaver))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        UNRELATED.replace("\"performance\"", "\"power_saver\"")
    );
    assert!(AppConfig::load(&path).is_err());
}

#[test]
fn staged_save_does_not_clobber_unreadable_malformed_or_unseeded_profiles() {
    for source in [
        "[embedding\n",
        "[manual_routing_preference]\nunknown = 17\n",
    ] {
        let (_dir, path) = profile(source);
        let config = AppConfig {
            source_path: Some(path.clone()),
            ..AppConfig::default()
        };
        assert!(
            config
                .persist_manual_routing_preference(Some(PowerSaver))
                .is_err()
        );
        assert!(config.persist_manual_routing_preference(None).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        std::fs::remove_file(&path).unwrap();
        assert!(
            config
                .persist_manual_routing_preference(Some(PowerSaver))
                .is_err()
        );
        assert!(!path.exists());
    }
}

#[cfg(unix)]
#[test]
fn staged_save_preserves_profile_permissions_and_rejects_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (dir, path) = profile(CUSTOM);
    let link = dir.path().join("link.toml");
    symlink(&path, &link).unwrap();
    assert!(
        AppConfig::load(&link)
            .unwrap()
            .persist_manual_routing_preference(Some(PowerSaver))
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&link).unwrap(), CUSTOM);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    AppConfig::load(&path)
        .unwrap()
        .persist_manual_routing_preference(Some(PowerSaver))
        .unwrap();
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
