use u_forge_core::lemonade::{
    Capability::TextGeneration as Chat, CatalogModel, LemonadeServerCatalog,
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
