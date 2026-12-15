use u_forge_core::lemonade::{
    Capability::{Embedding, Reranking, TextGeneration as Chat},
    CatalogModel, LemonadeServerCatalog,
    catalog::{IdentityEvidence, LogicalModelId},
    topology::DeviceKind,
};

fn chat(id: &str, recipe: &str, checkpoint: &str) -> CatalogModel {
    CatalogModel {
        id: id.into(),
        recipe: recipe.into(),
        checkpoint: checkpoint.into(),
        labels: ["chat".into()].into(),
        ..Default::default()
    }
}

fn catalog(models: Vec<CatalogModel>) -> LemonadeServerCatalog {
    LemonadeServerCatalog {
        models,
        ..Default::default()
    }
}

#[test]
fn pinned_chat_catalog_groups_only_packaging_and_preserves_every_direct_route() {
    let pin = include_str!("../src/lemonade/catalog/logical/chat.tsv");
    let mut snapshot = catalog(
        pin.lines()
            .map(|line| {
                let (recipe, rest) = line.split_once('\t').unwrap();
                let (wire, main) = rest.split_once('\t').unwrap();
                chat(wire, recipe, main)
            })
            .collect(),
    );
    assert_eq!(snapshot.models.len(), 257);
    let project = |snapshot: &LemonadeServerCatalog| {
        snapshot
            .logical_models(Chat)
            .into_iter()
            .map(|choice| {
                let wires = choice
                    .candidates
                    .into_iter()
                    .map(|candidate| {
                        assert_eq!(candidate.evidence, IdentityEvidence::KnownCheckpoint);
                        let wire = &candidate.model.id;
                        assert_eq!(snapshot.logical_id_for(Chat, wire).unwrap(), choice.id);
                        let alone = catalog(vec![candidate.model.clone()]);
                        assert_eq!(alone.logical_id_for(Chat, wire).unwrap(), choice.id);
                        wire.clone()
                    })
                    .collect::<Vec<_>>();
                (choice.id.as_str().to_owned(), wires)
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let groups = project(&snapshot);
    snapshot.models.reverse();
    assert_eq!(groups, project(&snapshot));
    assert_eq!(groups.len(), 136);
    assert_eq!(groups.values().map(Vec::len).sum::<usize>(), 253); // four collections
    for (id, count) in [
        ("Qwen3-4B", 4),
        ("Qwen3-4B-Instruct-2507", 4),
        ("Qwen3-VL-4B-Instruct", 3),
        ("Qwen3.5-4B", 5),
        ("Qwen3.6-35B-A3B", 7),
        ("Qwen3.8-27B", 5),
        ("Qwen3.8-Flash-Next", 3),
        ("gemma-4-12B-it", 4),
        ("gemma-4-E2B-it", 3),
        ("DeepSeek-V4-Flash", 5),
        ("DeepSeek-V4-Flash-Vision", 3),
        ("Llama-3.2-3B", 1),
        ("Llama-3.2-3B-Instruct", 4),
        ("LFM3-1.7B", 2),
        ("MiniCPM-V-4.6", 2),
        ("MiniCPM-V-4.6-Thinking", 2),
        ("gpt-oss-20b", 4),
        ("SmolLM3-3B-128K", 2),
        ("gemma-3-270m-it", 2),
    ] {
        assert_eq!(groups[id].len(), count, "{id}");
    }
}

#[test]
fn flm_handles_keep_model_variants_but_not_prefetch_implementations() {
    for (main, expected) in [
        ("qwen3:4b", "Qwen3-4B"),
        ("qwen3.5:4b", "Qwen3.5-4B"),
        ("qwen3.6-moe:35b-a3b", "Qwen3.6-35B-A3B"),
        ("qwen3.8-mtp:27b", "Qwen3.8-27B"),
        ("qwen3.8-dflash2:27b", "Qwen3.8-27B"),
        ("qwen3vl-it:4b", "Qwen3-VL-4B-Instruct"),
        ("gemma4-it:e2b", "gemma-4-E2B-it"),
        ("gemma4-it:e4b", "gemma-4-E4B-it"),
        ("gemma4-mtp:e4b", "gemma-4-E4B-it"),
        ("gemma4e-mtp-flash:e4b", "gemma-4-E4B-it"),
        ("gemma4e-flash:e4b", "gemma4e-flash-e4b"),
        ("gemma4-mtp:e2b", "gemma4-e2b"),
        ("gemma4-mtp-custom:e4b", "gemma4-mtp-custom-e4b"),
        ("gemma4-it:12b", "gemma-4-12B-it"),
        ("llama3.2:3b", "Llama-3.2-3B"),
        ("lfm3:1.7b", "LFM3-1.7B"),
        ("gpt-oss:20b", "gpt-oss-20b"),
    ] {
        let wire = format!("{}-FLM", main.replace(':', "-"));
        let snapshot = catalog(vec![chat(&wire, "flm", main)]);
        assert_eq!(
            snapshot.logical_id_for(Chat, &wire).unwrap().as_str(),
            expected,
            "{main}"
        );
    }
}

#[test]
fn flm_base_links_group_only_corroborated_handles_and_keep_exact_pins() {
    let pin = include_str!("../src/lemonade/catalog/logical/flm-bases.tsv");
    assert_eq!(pin.lines().count(), 9);
    for line in pin.lines() {
        let (draft, base) = line.split_once('\t').unwrap();
        let wire = |main: &str| format!("{}-FLM", main.replace(':', "-"));
        let snapshot = catalog(vec![
            chat(&wire(base), "flm", base),
            chat(&wire(draft), "flm", draft),
        ]);
        let choices = snapshot.logical_models(Chat);
        assert_eq!(choices.len(), 1, "{line}");
        assert_eq!(choices[0].candidates.len(), 2);
        for main in [draft, base] {
            let old = format!("registration:{}", wire(main));
            let exact = snapshot.logical_model(Chat, &old).unwrap();
            assert_eq!(exact.candidates.len(), 1);
            assert_eq!(exact.candidates[0].model.id, wire(main));
        }
        for id in [wire(base), format!("user.{}", wire(draft))] {
            let conflict = catalog(vec![chat(&id, "flm", draft)]);
            assert_eq!(
                conflict.logical_id_for(Chat, &id).unwrap().as_str(),
                format!("registration:{id}")
            );
        }
    }
}

#[test]
fn unseen_chat_families_require_independent_wire_and_artifact_agreement() {
    let packages = [
        chat(
            "Family-4-E2B-it-GGUF",
            "llamacpp",
            "unsloth/Family-4-E2B-it-GGUF:Q4_K_M",
        ),
        chat(
            "Family-4-E2B-it-MTP-Gufo",
            "gufo",
            "unsloth/Family-4-E2B-it-MTP-GGUF:Family-4-E2B-it-Q4_K_M.gguf",
        ),
        chat(
            "Family-4-E2B-it-HRX",
            "llamacpp-hrx",
            "bartowski/Family-4-E2B-it-GGUF:Family-4-E2B-it-Q8_0.gguf",
        ),
        chat(
            "Family-4-E2B-it-UD-Q6_K_XL-Loom",
            "loom",
            "loom-fun/unsloth-Family-4-E2B-it-UD-Q6_K_XL-loom",
        ),
        chat(
            "Family-4-E2B-it-NPU",
            "ryzenai-llm",
            "amd/family-4-e2b-it_rai_1.9.0_npu",
        ),
        chat("family4-it-e2b-FLM", "flm", "family4-it:e2b"),
        chat(
            "family4-it-dflash2-e2b-FLM",
            "flm",
            "family4-it-dflash2:e2b",
        ),
    ];
    let snapshot = catalog(packages.to_vec());
    let choices = snapshot.logical_models(Chat);
    assert_eq!(choices.len(), 1);
    let choice = &choices[0];
    assert!(!choice.id.as_str().starts_with("registration:"));
    for model in packages {
        let wire = model.id.clone();
        assert_eq!(
            catalog(vec![model]).logical_id_for(Chat, &wire).unwrap(),
            choice.id
        );
    }
    let variants = [
        "family4:e2b",
        "family4-it:e4b",
        "family4-tk:e2b",
        "family4-flash:e2b",
        "family4-vl-it:e2b",
        "family4-sg:e2b",
        "family4.1-it:e2b",
    ];
    let snapshot = catalog(
        variants
            .iter()
            .map(|main| chat(&format!("{}-FLM", main.replace(':', "-")), "flm", main))
            .collect(),
    );
    assert_eq!(snapshot.logical_models(Chat).len(), variants.len());
    assert!(snapshot.logical_model(Chat, choice.id.as_str()).is_none());
}

#[test]
fn trailing_gguf_selector_must_agree_with_checkpoint() {
    let snapshot = catalog(vec![
        chat(
            "Julia-1-GGUF-Q8_0",
            "llamacpp",
            "ggml-org/Julia-1-GGUF:Q8_0",
        ),
        chat("Julia-1-GGUF", "llamacpp", "ggml-org/Julia-1-GGUF:Q4_K_M"),
        chat(
            "Julia-1-GGUF-Q5_K_M",
            "llamacpp",
            "ggml-org/Julia-1-GGUF:Q8_0",
        ),
    ]);
    let group = snapshot.logical_model(Chat, "julia1").unwrap();
    assert_eq!(group.candidates.len(), 2);
    assert_eq!(group.display_name, "Julia-1");
    let exact = snapshot
        .logical_model(Chat, "registration:Julia-1-GGUF-Q8_0")
        .unwrap();
    assert_eq!(exact.candidates.len(), 1);
    assert_eq!(exact.candidates[0].model.id, "Julia-1-GGUF-Q8_0");
    assert_eq!(
        snapshot
            .logical_id_for(Chat, "Julia-1-GGUF-Q5_K_M")
            .unwrap()
            .as_str(),
        "registration:Julia-1-GGUF-Q5_K_M"
    );
}

#[test]
fn lookalikes_and_disagreeing_artifacts_are_not_evidence() {
    let wire = "Family-4-E2B-it-GGUF";
    let main = "unsloth/Family-4-E2B-it-GGUF:Q4_K_M";
    for model in [
        chat(wire, "llamacpp", ""),
        chat(wire, "gufo", main),
        chat(wire, "llamacpp", "other/Family-4-E2B-it-GGUF:Q4_K_M"),
        chat(wire, "llamacpp", "unsloth/Family-4-E4B-it-GGUF:Q4_K_M"),
        chat(
            wire,
            "llamacpp",
            "unsloth/Family-4-E2B-it-GGUF:Vision-Q4_K_M.gguf",
        ),
        chat("user.Family-4-E2B-it-GGUF", "llamacpp", main),
        chat("family4-it-e2b-FLM", "flm", "family4:e2b"),
        chat("user.family4-it-e2b-FLM", "flm", "family4-it:e2b"),
        chat("Qwen3-4B-GGUF", "llamacpp", "unsloth/Qwen3-8B-GGUF:Q4_1"),
        CatalogModel {
            source: Some("local".into()),
            ..chat(wire, "llamacpp", main)
        },
    ] {
        let snapshot = catalog(vec![model]);
        assert_eq!(
            snapshot.logical_models(Chat)[0].candidates[0].evidence,
            IdentityEvidence::RegistrationOnly,
            "{:?}",
            snapshot.models[0]
        );
    }
}

#[test]
fn portable_chat_identity_does_not_require_sibling_registrations() {
    for model in [
        chat("Qwen3-4B-GGUF", "llamacpp", "unsloth/Qwen3-4B-GGUF:Q4_0"),
        chat(
            "Qwen3-4B-HRX",
            "llamacpp-hrx",
            "unsloth/Qwen3-4B-GGUF:Qwen3-4B-Q4_0.gguf",
        ),
        chat("Qwen3-4B-Loom", "loom", "loom-fun/ggml-org-Qwen3-4B-loom"),
        chat("Qwen3-4B-NPU", "ryzenai-llm", "amd/Qwen3-4B_rai_1.9.0_npu"),
    ] {
        let wire = model.id.clone();
        let snapshot = catalog(vec![model]);
        assert_eq!(
            snapshot.logical_id_for(Chat, &wire).unwrap().as_str(),
            "Qwen3-4B"
        );
        assert_eq!(
            snapshot.logical_model(Chat, "Qwen3-4B").unwrap().candidates[0]
                .model
                .id,
            wire
        );
    }
}

#[test]
fn embedding_equivalence_requires_the_supported_recipe_and_artifact() {
    let embedding = |id, recipe, checkpoint| CatalogModel {
        labels: ["embeddings".into()].into(),
        ..chat(id, recipe, checkpoint)
    };
    let q8 = "ggml-org/embeddinggemma-300M-GGUF:Q8_0";
    let catalog = catalog(vec![
        embedding("embed-gemma-300m-FLM", "flm", "embed-gemma:300m"),
        embedding("user.ggml-org/embeddinggemma-300M-GGUF", "llamacpp", q8),
        embedding("user.second", "llamacpp", q8),
        embedding(
            "user.other",
            "llamacpp",
            "ggml-org/embeddinggemma-300M-GGUF:Q4_0",
        ),
        embedding("ggml-org/embeddinggemma-300M-GGUF", "llamacpp", ""),
        embedding("user.wrong", "flm", q8),
    ]);
    let choice = catalog
        .logical_model(Embedding, "embeddinggemma-300M")
        .unwrap();
    assert_eq!(catalog.logical_models(Embedding).len(), 4);
    assert!(catalog.logical_models(Chat).is_empty());
    assert_eq!(choice.candidates.len(), 3);
    for candidate in choice.candidates {
        assert_eq!(candidate.evidence, IdentityEvidence::KnownCheckpoint);
        assert!(!candidate.model.downloaded);
        assert_eq!(
            catalog
                .logical_id_for(Embedding, &candidate.model.id)
                .unwrap(),
            choice.id
        );
    }
}

#[test]
fn saved_identity_survives_loss_of_registration_and_display_collisions() {
    let wire = "Qwen4-35B-A3B-Gufo";
    let original = catalog(vec![chat(wire, "gufo", "")]);
    let choice = original.logical_models(Chat).pop().unwrap();
    assert_eq!(
        choice.candidates[0].evidence,
        IdentityEvidence::KnownRegistration
    );
    let target = choice.candidates[0].assess("rocm").target.unwrap();
    assert_eq!(
        target.required_devices,
        &[DeviceKind::AmdGpu, DeviceKind::XdnaNpu]
    );
    let stored = serde_json::to_string(&choice.id).unwrap();
    assert_eq!(stored, r#""Qwen4-35B-A3B""#);
    let saved: LogicalModelId = serde_json::from_str(&stored).unwrap();
    let custom = chat(saved.as_str(), "llamacpp", "custom/fine-tune-v2");
    let missing = catalog(vec![custom.clone()]);
    assert!(missing.logical_model(Chat, saved.as_str()).is_none());
    let alias = chat(
        "user.MyAlias",
        "llamacpp",
        "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
    );
    let refreshed = catalog(vec![custom, alias]);
    let rows = refreshed.logical_models(Chat);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].display_name, rows[1].display_name);
    assert_ne!(rows[0].id, rows[1].id);
    assert_eq!(
        refreshed
            .logical_model(Chat, saved.as_str())
            .unwrap()
            .candidates[0]
            .model
            .id,
        "user.MyAlias"
    );
    assert!(refreshed.logical_id_for(Chat, "user.myalias").is_none());
    assert!(refreshed.logical_id_for(Chat, wire).is_none());
}

#[test]
fn preserve_variants_and_reject_conflicting_evidence_and_indirection() {
    let mut conflicting = chat(
        "Gemma-4-E4B-it-GGUF",
        "llamacpp",
        "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M",
    );
    conflicting
        .checkpoints
        .insert("main".into(), "other".into());
    let mut rank = chat("user.unknown", "", "");
    rank.labels = ["reranking".into()].into();
    let catalog = catalog(vec![
        conflicting,
        rank,
        chat("Qwen4-35B-A3B-Gufo", "gufo", "custom/Qwen4-35B-A3B-v2"),
        chat("Gemma-4-E2B-it-GGUF", "llamacpp", ""),
        chat("Gemma-4-E4B-base-GGUF", "llamacpp", ""),
        chat("user.Gemma-4-E4B-it-GGUF", "llamacpp", ""),
        chat("ambiguous", "loom", ""),
        chat("ambiguous", "llamacpp", ""),
        chat("chat-router", "collection.router", ""),
        chat("combo", "collection.omni", ""),
    ]);
    let choices = catalog.logical_models(Chat);
    assert_eq!(choices.len(), 5);
    for choice in choices {
        assert_eq!(choice.candidates.len(), 1);
        assert_eq!(
            choice.candidates[0].evidence,
            IdentityEvidence::RegistrationOnly
        );
        assert_eq!(
            choice.id.as_str(),
            format!("registration:{}", choice.display_name)
        );
    }
    assert_eq!(
        catalog
            .logical_id_for(Reranking, "user.unknown")
            .unwrap()
            .as_str(),
        "registration:user.unknown"
    );
    assert!(catalog.logical_id_for(Chat, "ambiguous").is_none());
}

#[test]
fn complete_pinned_families_do_not_create_extra_rows_for_other_artifacts() {
    // ID, recipe and main checkpoint from v2026.50.10 server_models.json.
    let catalog = catalog(vec![
        chat(
            "Gemma-4-E4B-it-NPU",
            "ryzenai-llm",
            "amd/gemma-4-e4b-it-mobius-int4_rai_1.9.0_npu",
        ),
        chat(
            "Gemma-4-E4B-it-GGUF",
            "llamacpp",
            "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M",
        ),
        chat(
            "Qwen4-35B-A3B-GGUF",
            "llamacpp",
            "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
        ),
        chat(
            "Qwen4-35B-A3B-Halogen",
            "halogen",
            "peonist-ai/halogen-qwen4-35b-a3b-ht4:qwen4-35b-a3b-ht4.hgn",
        ),
        chat(
            "Qwen4-35B-A3B-Gufo",
            "gufo",
            "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
        ),
        chat(
            "gemma-4-E4B-it-Loom",
            "loom",
            "loom-fun/unsloth-gemma-4-E4B-it-loom",
        ),
        chat(
            "Qwen4-35B-A3B-Loom",
            "loom",
            "loom-fun/Qwen-Qwen4-35B-A3B-loom",
        ),
        chat(
            "Qwen4-35B-A3B-UD-Q4_K_XL-Loom",
            "loom",
            "loom-fun/Qwen4-35B-A3B-UD-Q4_K_XL-loom",
        ),
        chat(
            "Qwen4-35B-A3B-UD-Q6_K_XL-Loom",
            "loom",
            "loom-fun/Qwen4-35B-A3B-UD-Q6_K_XL-loom",
        ),
        chat(
            "Qwen4-35B-A3B-UD-Q8_K_XL-Loom",
            "loom",
            "loom-fun/unsloth-Qwen4-35B-A3B-UD-Q8_K_XL-loom",
        ),
    ]);
    let choices = catalog.logical_models(Chat);
    assert_eq!(choices.len(), 2);
    assert_eq!(
        catalog
            .logical_model(Chat, "Qwen4-35B-A3B")
            .unwrap()
            .candidates
            .len(),
        7
    );
    assert_eq!(
        catalog
            .logical_model(Chat, "gemma-4-E4B-it")
            .unwrap()
            .candidates
            .len(),
        3
    );
    for choice in choices {
        for candidate in choice.candidates {
            assert_eq!(candidate.evidence, IdentityEvidence::KnownCheckpoint);
            assert_eq!(
                catalog.logical_id_for(Chat, &candidate.model.id).unwrap(),
                choice.id
            );
        }
    }
}

#[test]
fn either_engine_alone_or_together_preserves_choice_and_exact_wire_ids() {
    for (name, first, second) in [
        (
            "Qwen4-35B-A3B",
            chat(
                "Qwen4-35B-A3B-Gufo",
                "gufo",
                "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
            ),
            chat(
                "Qwen4-35B-A3B-GGUF",
                "llamacpp",
                "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
            ),
        ),
        (
            "gemma-4-E4B-it",
            chat(
                "gemma-4-E4B-it-Loom",
                "loom",
                "loom-fun/unsloth-gemma-4-E4B-it-loom",
            ),
            chat(
                "Gemma-4-E4B-it-GGUF",
                "llamacpp",
                "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M",
            ),
        ),
    ] {
        for models in [
            vec![first.clone()],
            vec![second.clone()],
            vec![first.clone(), second.clone()],
            vec![second, first],
        ] {
            let catalog = catalog(models);
            let choices = catalog.logical_models(Chat);
            assert_eq!(choices.len(), 1);
            let choice = &choices[0];
            assert_eq!(choice.id.as_str(), name);
            assert_eq!(choice.display_name, name);
            let mut expected: Vec<_> = catalog.models.iter().map(|m| &m.id).collect();
            expected.sort();
            assert_eq!(
                choice
                    .candidates
                    .iter()
                    .map(|c| &c.model.id)
                    .collect::<Vec<_>>(),
                expected
            );
            for wire in expected {
                assert_eq!(catalog.logical_id_for(Chat, wire).unwrap(), choice.id);
            }
        }
    }
}
