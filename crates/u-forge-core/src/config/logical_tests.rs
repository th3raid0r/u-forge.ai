use super::*;
use crate::lemonade::{Capability, CatalogModel, LemonadeServerCatalog};
use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
use ExecutionTarget::{Cpu, Gpu, Npu};
use LegacyModelSlot::{Chat, HighQuality, Reranking, Standard};
use std::fs;

const GUFO: &str = "Qwen4-35B-A3B-Gufo";
const GGUF: &str = "Qwen4-35B-A3B-GGUF";
const LOOM: &str = "gemma-4-E4B-it-Loom";

fn catalog(rows: &[(&str, &str, &str)]) -> LemonadeServerCatalog {
    LemonadeServerCatalog {
        models: rows
            .iter()
            .map(|&(id, recipe, label)| CatalogModel {
                id: id.into(),
                recipe: recipe.into(),
                labels: [label.into()].into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn promotion_requires_evidence_and_separate_release_of_device_and_other_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let original = include_str!("fixtures/legacy-saver.toml");
    fs::write(&path, original).unwrap();
    let app = AppConfig::load(&path).unwrap();
    let mut pair = app.backend_profiles();
    pair.performance.chat.select(Some(ExactSelection {
        model: GUFO.into(),
        target: Gpu,
    }));
    pair.performance.chat.npu.model = Some("offline-npu".into());
    pair.performance.chat.cpu.model = Some("offline-cpu".into());
    pair.performance.chat.gpu.max_tokens = Some(700);
    pair.performance.workload.auto_chat = AutoChat::ReadyOnly;
    let baseline = app.persist_backend_profiles(&pair).unwrap();
    let before = fs::read(&path).unwrap();
    let mut draft = AppConfig::load(&path).unwrap().backend_profiles();
    assert_eq!(draft, pair);
    assert!(draft.performance.chat.release_device().is_err());
    for snapshot in [
        LemonadeServerCatalog::default(),
        catalog(&[(GUFO, "gufo", "chat"), (GUFO, "llamacpp", "chat")]),
    ] {
        assert!(
            draft
                .promote_legacy_model(Performance, Chat(Gpu), &snapshot)
                .is_err()
        );
        assert_eq!(draft, pair);
    }
    let gufo = catalog(&[
        (GUFO, "gufo", "chat"),
        ("my-local-chat", "llamacpp", "chat"),
    ]);
    draft
        .promote_legacy_model(Performance, Chat(Gpu), &gufo)
        .unwrap();
    assert_eq!(
        draft.picker(Performance).chat.as_ref().unwrap().as_str(),
        "Qwen4-35B-A3B"
    );
    assert_eq!(draft.performance.chat.preferred_device, ChatDevice::Gpu);
    assert_eq!(draft.performance.chat.gpu.max_tokens, Some(700));
    assert_eq!(
        draft.performance.legacy_model(Chat(Npu)),
        Some("offline-npu")
    );
    assert_eq!(
        draft.performance.legacy_model(Chat(Cpu)),
        Some("offline-cpu")
    );
    draft.performance.chat.release_device().unwrap();
    assert_eq!(draft.power_saver.chat, pair.power_saver.chat);
    assert_eq!(draft.picker(PowerSaver), pair.picker(PowerSaver));
    let mut independent = draft.clone();
    independent
        .promote_legacy_model(PowerSaver, Chat(Gpu), &gufo)
        .unwrap();
    assert_ne!(
        independent.picker(PowerSaver).chat,
        independent.picker(Performance).chat
    );
    assert_eq!(independent.performance, draft.performance);
    assert_eq!(
        draft.power_saver.chat.legacy_auto_pin(),
        Some("my-local-chat")
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(baseline.backend_profiles(), pair); // Discard by dropping the draft.
    draft.power_saver.release_legacy_model(Chat(Gpu));
    assert_eq!(draft.sampling.legacy[0].values.temperature, Some(0.25));
    draft.active = Performance;
    baseline.persist_backend_profiles(&draft).unwrap();
    let moved = AppConfig::load(&path).unwrap();
    let id = moved.chat.logical_model.as_ref().unwrap();
    assert_eq!(
        catalog(&[(GGUF, "llamacpp", "chat")])
            .logical_id_for(Capability::TextGeneration, GGUF)
            .as_ref(),
        Some(id)
    );
    assert_eq!(moved.backend_profiles(), draft);
    assert!(!fs::read_to_string(path).unwrap().contains(GUFO));
}

#[test]
fn conversion_preserves_remote_consent_and_disabled_lanes() {
    let mut pair = AppConfig::default().backend_profiles();
    let profile = &mut pair.performance;
    profile.chat.remote_chat = Some(RemoteChat {
        model: "lab.chat".into(),
        provider: "lab".into(),
        checkpoint: "chat".into(),
    });
    profile.chat.local_models_only = false;
    profile.chat.gpu.model = Some(LOOM.into());
    profile.embedding.high_quality_embedding = false;
    profile.chat.rerank = false;
    let exact = |name: &str| {
        Some(ExactSelection {
            model: name.into(),
            target: Gpu,
        })
    };
    profile.selections.standard = exact("user.embed");
    profile.selections.high_quality = exact("user.hq");
    profile.selections.reranking = exact("user.rank");
    let old = pair.clone();
    let snapshot = catalog(&[
        (LOOM, "loom", "chat"),
        ("user.embed", "llamacpp", "embeddings"),
        ("user.hq", "llamacpp", "embeddings"),
        ("user.rank", "llamacpp", "reranking"),
    ]);
    for slot in [Chat(Gpu), Standard, HighQuality, Reranking] {
        pair.promote_legacy_model(Performance, slot, &snapshot)
            .unwrap();
        assert!(pair.performance.legacy_model(slot).is_none());
    }
    assert_eq!(
        pair.picker(Performance).chat.as_ref().unwrap().as_str(),
        "gemma-4-E4B-it"
    );
    assert_eq!(
        pair.logical.standard.as_ref().unwrap().as_str(),
        "registration:user.embed"
    );
    assert_eq!(
        pair.logical.high_quality.as_ref().unwrap().as_str(),
        "registration:user.hq"
    );
    assert_eq!(
        pair.logical.reranking.as_ref().unwrap().as_str(),
        "registration:user.rank"
    );
    assert_eq!(
        pair.performance.chat.remote_chat,
        old.performance.chat.remote_chat
    );
    assert!(!pair.performance.chat.local_models_only);
    assert_eq!(pair.performance.embedding, old.performance.embedding);
    assert!(!pair.performance.chat.rerank);
    assert_eq!(pair.power_saver.chat, old.power_saver.chat);
    assert_eq!(pair.picker(PowerSaver), old.picker(PowerSaver));
    for mode in [Performance, PowerSaver] {
        pair.active = mode;
        for runtime in [GpuRuntimePreference::Vendor, GpuRuntimePreference::Vulkan] {
            pair.get_mut(mode).models.default_gpu_runtime = runtime;
            let projected = pair.project(&AppConfig::default());
            assert_eq!(projected.backend_profiles(), pair);
            assert_eq!(projected.chat.logical_model, pair.picker(mode).chat);
            assert_eq!(projected.chat.local_models_only, mode == PowerSaver);
            assert_eq!(projected.chat.remote_chat.is_some(), mode == Performance);
        }
    }
}

#[test]
fn missing_lineup_blocks_partial_conversion_and_aliases_keep_first_position() {
    let mut pair = AppConfig::default().backend_profiles();
    pair.performance.models.chat_lineup = ChatLineup::try_from(vec![
        GUFO.into(),
        "missing".into(),
        GGUF.into(),
        LOOM.into(),
    ])
    .unwrap();
    pair.power_saver.models.chat_lineup = ChatLineup::try_from(vec![LOOM.into()]).unwrap();
    let old = pair.clone();
    let mut snapshot = catalog(&[
        (GUFO, "gufo", "chat"),
        (GGUF, "llamacpp", "chat"),
        (LOOM, "loom", "chat"),
    ]);
    assert!(pair.promote_legacy_lineup(Performance, &snapshot).is_err());
    assert_eq!(pair, old);
    snapshot
        .models
        .extend(catalog(&[("missing", "llamacpp", "chat")]).models);
    pair.promote_legacy_lineup(Performance, &snapshot).unwrap();
    assert_eq!(
        pair.picker(Performance)
            .lineup
            .iter()
            .map(LogicalModelId::as_str)
            .collect::<Vec<_>>(),
        ["Qwen4-35B-A3B", "registration:missing", "gemma-4-E4B-it"]
    );
    assert!(pair.performance.models.chat_lineup.ids().is_empty());
    assert_eq!(pair.power_saver.models, old.power_saver.models);
    let performance = pair.performance.clone();
    pair.promote_legacy_lineup(PowerSaver, &snapshot).unwrap();
    assert_eq!(pair.performance, performance);
    assert_eq!(pair.picker(PowerSaver).lineup[0].as_str(), "gemma-4-E4B-it");
    let projected = pair.project(&AppConfig::default());
    assert!(projected.chat.unpinned_auto());
    assert_eq!(
        AutoChat::ReadyOnly.effective(&projected.chat),
        AutoChat::ReadyOnly
    );
    assert!(pair.logical.chat.is_none());
}
