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
fn packaged_models_keep_factory_preferences_and_shared_contexts() {
    let (_, _, app) = load(include_str!("../../../../defaults/config/u-forge.toml"));
    let pair = app.backend_profiles();
    let defaults = ModelConfig::default();

    // The flat template supplies batch settings and an extra Nomic entry,
    // not the custom/legacy Gemma registrations. Compare explicit contexts
    // rather than ctx_size_for, whose fallback could mask a missing key.
    for id in [
        factory::GEMMA_FLM,
        factory::GEMMA_GGUF,
        factory::RERANKER,
        QwenProfile::DEFAULT.model,
        QwenProfile::LEGACY.model,
    ] {
        let context = defaults.load_params[id].ctx_size.unwrap();
        assert_eq!(app.models.load_params[id].ctx_size, Some(context), "{id}");
    }

    for mode in [Performance, PowerSaver] {
        let models = &pair.get(mode).models;
        assert_eq!(
            models.embedding_model_preferences,
            defaults.embedding_model_preferences
        );
        assert_eq!(
            models.high_quality_embedding_models,
            defaults.high_quality_embedding_models
        );
        assert_eq!(
            models.reranker_model_preferences,
            defaults.reranker_model_preferences
        );
        assert_eq!(models.stt_model_preferences, defaults.stt_model_preferences);
        assert_eq!(models.llm_model_preferences, defaults.llm_model_preferences);
        assert_eq!(models.tts_model_preferences, defaults.tts_model_preferences);
        let picker = pair.picker(mode);
        assert_eq!(picker, ChatPicker::factory(mode));
        assert_eq!(picker.lineup.len(), 6);
        if mode == PowerSaver {
            assert_eq!(picker.backends.len(), 6);
            for id in &picker.lineup {
                assert_eq!(picker.backends[id], ChatBackend::Flm);
            }
        } else {
            assert!(picker.backends.is_empty());
        }
    }
}

#[test]
fn only_new_profiles_get_automatic_retrieval_placement() {
    use LlamaCppDevice::{Auto, Cpu, Disabled, Gpu};
    let factory = include_str!("../../../../defaults/config/u-forge.toml");
    for (source, standard, rerank) in [
        (factory.to_string(), Auto, Auto),
        (
            factory
                .replace("llamacpp_device = \"auto\"", "llamacpp_device = \"cpu\"")
                .replace("npu_enabled = true", "npu_enabled = false"),
            Cpu,
            Cpu,
        ),
        (
            "[embedding.standard]\nllamacpp_device='gpu'\n[reranking]\nllamacpp_device='disabled'"
                .into(),
            Gpu,
            Disabled,
        ),
    ] {
        let (_dir, path, mut app) = load(&source);
        app.initialize_hardware_profile(&Default::default());
        let mut pair = app.backend_profiles();
        assert_eq!(
            pair.performance.embedding.standard.llamacpp_device,
            standard
        );
        assert_eq!(pair.performance.reranking.llamacpp_device, rerank);
        assert_eq!(pair.power_saver.embedding.standard.llamacpp_device, Auto);
        assert_eq!(pair.power_saver.reranking.llamacpp_device, Auto);
        for mode in [PowerSaver, Performance] {
            pair.active = mode;
            AppConfig::load(&path)
                .unwrap()
                .persist_backend_profiles(&pair)
                .unwrap();
            assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), pair);
        }
    }
}

#[test]
fn shared_models_round_trip_offline_without_becoming_device_pins() {
    let (_dir, path, app) = load("");
    let mut draft = app.backend_profiles();
    draft.logical = toml::from_str(
        r#"
        chat = "Qwen4-35B-A3B"
        standard = "embeddinggemma-300M"
        high_quality = "registration:custom.HQ"
        reranking = "registration:rank"
        lineup = ["gemma-4-E4B-it", "registration:missing", "Qwen4-35B-A3B"]
    "#,
    )
    .unwrap();
    draft.performance.embedding.high_quality_embedding = false;
    let mut baseline = app;
    for mode in [Performance, PowerSaver, Performance] {
        draft.active = mode;
        let projected = draft.project(&baseline);
        assert_eq!(projected.backend_profiles(), draft);
        assert!(!projected.chat.unpinned_auto());
        assert_eq!(
            AutoChat::ReadyOnly.effective(&projected.chat),
            AutoChat::Recommended
        );
        assert_eq!(draft.get(mode).chat.selection(), None);
        baseline.persist_backend_profiles(&draft).unwrap();
        baseline = AppConfig::load(&path).unwrap();
        assert_eq!(baseline.backend_profiles(), draft);
    }
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("[backend.logical]").count(), 1);
    assert!(!text.contains("-Gufo"));
    draft.logical.chat = None;
    assert!(draft.project(&baseline).chat.unpinned_auto());
    draft.logical.lineup.push(draft.logical.lineup[0].clone());
    assert!(baseline.persist_backend_profiles(&draft).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), text);
}

#[test]
fn failed_projection_does_not_publish_backend_cutover() {
    let (_dir, path, app) = load("");
    // The inference baseline still matches, but the shared UI cannot be decoded.
    let changed = "[ui]\nfont_size = 'large'\n";
    fs::write(&path, changed).unwrap();
    let error = app
        .persist_backend_profiles(&app.backend_profiles())
        .unwrap_err();
    assert!(error.to_string().contains("font_size"));
    assert_eq!(fs::read_to_string(path).unwrap(), changed);
}

#[test]
fn shared_choices_participate_in_every_inference_writer_baseline() {
    let (_dir, path, app) = load(SAVER);
    let mut draft = app.backend_profiles();
    let old = app.persist_backend_profiles(&draft).unwrap();
    AppConfig::load_desktop_profile(&path).unwrap();
    draft.logical =
        toml::from_str(r#"lineup = ["registration:missing", "Qwen4-35B-A3B"]"#).unwrap();
    let saved = old.persist_backend_profiles(&draft).unwrap();
    // An interrupted writer's sibling is not published configuration.
    fs::write(
        path.with_file_name(".u-forge.toml.tmp-interrupted"),
        "[backend",
    )
    .unwrap();
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), draft);
    assert_eq!(
        AppConfig::load_desktop_profile(&path)
            .unwrap()
            .backend_profiles(),
        draft
    );
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        old.persist_backend_profiles(&old.backend_profiles())
            .is_err()
    );
    assert!(old.persist_settings(&old).is_err());
    assert!(old.persist_retrieval_settings(4, 5, true).is_err());
    assert!(
        old.persist_lemonade_setup(true, ChatDevice::Auto, None, ReasoningControl::Request)
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), text);

    saved.persist_retrieval_settings(8, 9, true).unwrap();
    let retrieval = AppConfig::load(&path).unwrap();
    assert_eq!(retrieval.backend_profiles().logical, draft.logical);
    retrieval
        .persist_lemonade_setup(false, ChatDevice::Auto, None, ReasoningControl::Request)
        .unwrap();
    let setup = AppConfig::load(&path).unwrap();
    assert_eq!(setup.backend_profiles().logical, draft.logical);
    let mut edit = setup.clone();
    edit.ui.font_size = 22.0;
    setup.persist_settings(&edit).unwrap();
    let current = AppConfig::load(&path).unwrap();
    assert_eq!(current.backend_profiles().logical, draft.logical);
    let mut next = current.backend_profiles();
    next.logical = toml::from_str(r#"standard = "embeddinggemma-300M""#).unwrap();
    let before_clear = current.persist_backend_profiles(&next).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    assert!(current.persist_backend_profiles(&next).is_err());
    next.performance.chat.cpu.seed = Some(u64::MAX);
    next.logical = LogicalModels::default();
    assert!(before_clear.persist_backend_profiles(&next).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    next.performance.chat.cpu.seed = None;
    before_clear.persist_backend_profiles(&next).unwrap();
    let cleared = AppConfig::load_desktop_profile(&path).unwrap();
    assert_eq!(cleared.backend_profiles(), next);
    assert!(
        !fs::read_to_string(&path)
            .unwrap()
            .contains("[backend.logical]")
    );
}

#[test]
fn invalid_shared_settings_fail_closed_on_open() {
    let (_dir, path, app) = load("");
    app.persist_backend_profiles(&app.backend_profiles())
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    for invalid in [
        "chat = ' '",
        "lineup = ['a', 'b', 'a']",
        "lineup = ['a','b','c','d','e','f','g']",
        "lineup = [' bad']",
        "worker = 'gpu'",
    ] {
        let changed = format!("{text}\n[backend.logical]\n{invalid}\n");
        fs::write(&path, &changed).unwrap();
        assert!(AppConfig::load(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }
}

#[test]
fn remote_chat_requires_independent_consent_even_with_a_retained_pin() {
    let (_dir, path, app) = load(SAVER);
    let mut pair = app.backend_profiles();
    assert!(pair.performance.chat.local_models_only && pair.power_saver.chat.local_models_only);
    let pin = RemoteChat {
        model: "lab.Qwen3-GGUF".into(),
        provider: "lab".into(),
        checkpoint: "Qwen3-GGUF".into(),
    };
    pair.performance.chat.remote_chat = Some(pin.clone());
    pair.performance.chat.local_models_only = false;
    app.persist_backend_profiles(&pair).unwrap();
    let saved = AppConfig::load(&path).unwrap();
    assert!(saved.chat.local_models_only);
    assert_eq!(saved.backend_profiles(), pair);
    pair.active = Performance;
    pair.performance.chat.local_models_only = true;
    saved.persist_backend_profiles(&pair).unwrap();
    let restored = AppConfig::load(&path).unwrap();
    assert!(restored.chat.local_models_only);
    assert_eq!(restored.chat.remote_chat, Some(pin));
}

#[test]
fn lineup_rejects_empty_duplicate_and_excess_ids() {
    for ids in [
        vec![" ".into()],
        vec!["A".into(), "A".into()],
        (0..=ChatLineup::LIMIT).map(|i| i.to_string()).collect(),
    ] {
        assert!(ChatLineup::try_from(ids).is_err());
    }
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
        assert_eq!(profiles.performance.workload, WorkloadPlan::default());
        assert_eq!(profiles.power_saver.workload, WorkloadPlan::default());
        profiles.get_mut(legacy).workload.indexing = BackgroundIndexing::Responsive;
        let other = profiles.get_mut(profiles.active);
        assert!(other.models.chat_lineup.ids().is_empty());
        other.models.chat_lineup =
            ChatLineup::try_from(vec!["offline".into(), "local".into()]).unwrap();
        other.workload.auto_chat = AutoChat::PreferReady;
        other.workload.search_admission = SearchAdmission::Immediate;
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
        assert_eq!(saved.workload.auto_chat, AutoChat::PreferReady);
        assert_eq!(saved.workload.indexing, BackgroundIndexing::Throughput);
        assert_eq!(saved.lemonade.max_loaded_models, 4);
        assert_eq!(saved.manual_routing_preference, Some(Performance));
        assert_eq!(
            saved.storage.embedding_dimensions,
            crate::EMBEDDING_DIMENSIONS
        );
        saved.persist_backend_profiles(&profiles).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        let reopened = AppConfig::load(&path).unwrap();
        assert_eq!(reopened.backend_profiles(), profiles);
        profiles.active = legacy;
        let saved = reopened.persist_backend_profiles(&profiles).unwrap();
        assert_eq!(saved.workload.auto_chat, AutoChat::Recommended);
        assert_eq!(saved.workload.indexing, BackgroundIndexing::Responsive);
        assert_eq!(saved.workload.search_admission, SearchAdmission::Bounded);
        assert!(saved.models.chat_lineup.ids().is_empty());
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
fn old_pairs_default_both_plans_and_flat_settings_cannot_drop_a_plan() {
    let (_dir, path, app) = load(SAVER);
    let mut changed = app.clone();
    changed.workload.auto_chat = AutoChat::PreferReady;
    app.persist_settings(&changed).unwrap();
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.workload, changed.workload);
    let mut document: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for mode in ["performance", "power_saver"] {
        document["backend"][mode]
            .as_table_mut()
            .unwrap()
            .remove("workload")
            .unwrap();
    }
    let old = toml::to_string(&document).unwrap();
    let (_, _, reopened) = load(&old);
    assert_eq!(reopened.backend_profiles(), app.backend_profiles());
}

#[test]
fn native_cpu_veto_survives_even_when_the_ordinary_lane_permits_cpu() {
    let (_dir, path, app) =
        load("[embedding]\ncpu_enabled = false\n[embedding.standard]\nllamacpp_device = 'cpu'\n");
    app.persist_settings(&app).unwrap();
    let flat = AppConfig::load(&path).unwrap();
    assert!(!flat.embedding.cpu_enabled);
    let saved = flat
        .persist_backend_profiles(&flat.backend_profiles())
        .unwrap();
    assert!(!saved.embedding.cpu_enabled);
    assert_eq!(
        saved.embedding.standard.llamacpp_device,
        LlamaCppDevice::Cpu
    );
    assert!(saved.backend_profiles().power_saver.embedding.cpu_enabled);
}

#[test]
fn explicit_save_before_discovery_prevents_reseeding_or_startup_writes() {
    let (_dir, path, app) = load(include_str!("../../../../defaults/config/u-forge.toml"));
    assert!(!app.lemonade.hardware_profile_initialized);
    let mut pair = app.backend_profiles();
    pair.power_saver.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    pair.performance.chat.gpu.temperature = Some(0.375);
    let saved = app.persist_backend_profiles(&pair).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let mut reopened = AppConfig::load(&path).unwrap();
    assert!(!reopened.initialize_hardware_profile(&Default::default()));
    assert_eq!(reopened.backend_profiles(), pair);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    saved.persist_backend_profiles(&pair).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn conflicting_unknown_or_unrepresentable_edits_never_replace_the_file() {
    let (_dir, path, app) = load(SAVER);
    let mut pair = app.backend_profiles();
    let saved = app.persist_backend_profiles(&pair).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let mut dropped = saved.clone();
    dropped.inactive_backend = None;
    assert!(saved.persist_settings(&dropped).is_err());
    pair.power_saver.chat.gpu.seed = Some(u64::MAX);
    assert!(saved.persist_backend_profiles(&pair).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    for changed in [
        text.replace("[chat]", "[chat]\nrerank = true"),
        format!("future = 42\n{text}"),
        text.replace("[chat]", "[chat]\ncustom = 42"),
    ] {
        assert!(toml::from_str::<toml::Value>(&changed).is_ok());
        fs::write(&path, &changed).unwrap();
        assert!(
            saved
                .persist_backend_profiles(&saved.backend_profiles())
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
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
