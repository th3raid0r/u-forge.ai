use super::*;
use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
use std::fs;

const SAVER: &str = include_str!("fixtures/legacy-saver.toml");

fn load(source: &str) -> (tempfile::TempDir, PathBuf, AppConfig) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    fs::write(&path, source).unwrap();
    let app = AppConfig::load(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    (dir, path, app)
}

#[test]
fn migration_keeps_only_one_pair_across_two_saves_and_restart() {
    for source in [
        SAVER,
        &SAVER.replace("power_saver", "performance"),
        &SAVER.replace("routing_preference = \"power_saver\"", ""),
    ] {
        let (_dir, path, app) = load(source);
        let legacy = app.chat.mode();
        let mut profiles = app.backend_profiles();
        profiles.active = if legacy == Performance {
            PowerSaver
        } else {
            Performance
        };
        let other = profiles.get_mut(profiles.active);
        assert!(other.chat.selection().is_none());
        assert!(!other.models.load_params.contains_key("custom.model"));
        other.max_loaded_models = 4;
        other.chat.cpu.max_tokens = Some(300);
        other.embedding.high_quality_embedding = true;
        other.selections.high_quality = Some(ExactSelection {
            model: "pending".into(),
            target: ExecutionTarget::Gpu,
        });
        let saved = app.persist_backend_profiles(&profiles).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# shared"));
        let document: toml::Value = toml::from_str(&text).unwrap();
        assert!(document.get("models").is_none());
        assert!(document["chat"].get("gpu").is_none());
        assert!(document["chat"].get("routing_preference").is_none());
        assert_eq!(saved.backend_profiles(), profiles);
        assert_eq!(saved.lemonade.max_loaded_models, 4);
        assert_eq!(saved.manual_routing_preference, Some(Performance));
        assert_eq!(saved.storage.embedding_dimensions, 384);
        saved.persist_backend_profiles(&profiles).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        let reopened = AppConfig::load(&path).unwrap();
        assert_eq!(reopened.backend_profiles(), profiles);
        profiles.active = legacy;
        let saved = reopened.persist_backend_profiles(&profiles).unwrap();
        assert_eq!(saved.chat.gpu.model, app.chat.gpu.model);
        assert_eq!(saved.chat.max_context_tokens, 8192);
        assert_eq!(saved.reranking.llamacpp_device, LlamaCppDevice::Disabled);
        assert_eq!(
            saved.models.load_params["custom.model"].ctx_size,
            Some(2048)
        );
    }
}

#[test]
fn clears_optional_settings_in_both_profiles_and_removes_inline_load_params() {
    let (_dir, path, app) = load(
        "chat = { gpu = { model = 'old', stop = ['end'], seed = 4 }, system_prompt = 'shared' }\nmodels = { load_params = { a = {ctx_size = 32}, b = {batch_size = 64} } }\n",
    );
    let mut pair = app.backend_profiles();
    for mode in [Performance, PowerSaver] {
        let profile = pair.get_mut(mode);
        profile.embedding.native_cpu_standard_model = Some("private".into());
        profile.selections.standard = Some(ExactSelection {
            model: "same".into(),
            target: if mode == Performance {
                ExecutionTarget::Gpu
            } else {
                ExecutionTarget::Cpu
            },
        });
    }
    let saved = app.persist_backend_profiles(&pair).unwrap();
    assert_eq!(saved.backend_profiles(), pair);
    for mode in [Performance, PowerSaver] {
        let profile = pair.get_mut(mode);
        profile.embedding.native_cpu_standard_model = None;
        profile.selections.standard = None;
    }
    pair.performance.chat.select(None);
    pair.performance.chat.gpu.stop = None;
    pair.performance.chat.gpu.seed = None;
    pair.performance.models.load_params.remove("a");
    pair.performance
        .models
        .load_params
        .get_mut("b")
        .unwrap()
        .batch_size = None;
    let cleared = saved.persist_backend_profiles(&pair).unwrap();
    cleared.persist_backend_profiles(&pair).unwrap();
    let reopened = AppConfig::load(&path).unwrap();
    assert_eq!(reopened.backend_profiles(), pair);
    assert_eq!(reopened.chat.system_prompt, "shared");
}

#[test]
fn inactive_sampling_conflicts_but_shared_edits_rebase_and_old_writers_stay_paired() {
    let (_dir, path, app) = load(SAVER);
    let pair = app.backend_profiles();
    fs::write(&path, SAVER.replace("Campaign prompt", "New prompt")).unwrap();
    let saved = app.persist_backend_profiles(&pair).unwrap();
    assert_eq!(saved.chat.system_prompt, "New prompt");
    let mut external = pair.clone();
    external.performance.chat.cpu.temperature = Some(0.5);
    let latest = saved.persist_backend_profiles(&external).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(saved.persist_backend_profiles(&pair).is_err());
    assert!(saved.persist_settings(&saved).is_err());
    assert!(saved.persist_retrieval_settings(1, 2, true).is_err());
    assert!(
        saved
            .persist_lemonade_setup(false, ChatDevice::Auto, None, ReasoningControl::Request)
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    latest
        .persist_lemonade_setup(true, ChatDevice::Cpu, Some("new"), ReasoningControl::Reload)
        .unwrap();
    let setup = AppConfig::load(&path).unwrap();
    assert_eq!(setup.chat.cpu.model.as_deref(), Some("new"));
    setup.persist_retrieval_settings(16, 17, true).unwrap();
    let retrieval = AppConfig::load(&path).unwrap();
    assert!(retrieval.chat.rerank);
    assert_eq!(retrieval.chat.fts_limit, 16);
    let mut draft = retrieval.clone();
    draft.chat.cpu.model = None;
    draft.ui.font_size = 19.0;
    retrieval.persist_settings(&draft).unwrap();
    let final_config = AppConfig::load(&path).unwrap();
    assert_eq!(final_config.backend_profiles(), draft.backend_profiles());
    assert_eq!(
        final_config.backend_profiles().performance,
        external.performance
    );
    assert_eq!(final_config.ui.font_size, 19.0);
}
