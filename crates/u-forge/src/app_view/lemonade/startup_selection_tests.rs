use super::{activate_lemonade_capabilities, prepare_lemonade_chat};
use crate::{chat_panel::AvailableModel, startup::StartupTimeline};
use std::sync::Arc;
use u_forge_core::{
    AppConfig, ChatDevice, ModelLoadOptions,
    config::ModelLoadParams,
    lemonade::{
        CatalogModel, InstalledBackend, LemonadeConnection, LemonadeServerCatalog,
        system_info::AmdDevices,
    },
};

const GGUF: &str = "Pinned-GGUF";
const LOOM: &str = "gemma-4-E4B-it-Loom";
const GUFO: &str = "Qwen4-35B-A3B-Gufo";

fn catalog(xdna: bool) -> LemonadeServerCatalog {
    let mut devices = serde_json::json!({"amd_gpu": [{"available": true, "family": "gfx1151"}]});
    if xdna {
        devices["amd_npu"] = serde_json::json!({"available": true, "family": "XDNA2"});
    }
    LemonadeServerCatalog {
        amd_devices: AmdDevices::from_system_info(&serde_json::json!({"devices": devices})),
        models: [(GGUF, "llamacpp"), (LOOM, "loom"), (GUFO, "gufo")]
            .into_iter()
            .map(|(id, recipe)| CatalogModel {
                id: id.into(),
                recipe: recipe.into(),
                downloaded: true,
                labels: ["chat".into()].into(),
                ..Default::default()
            })
            .collect(),
        backends: [("llamacpp", "cpu"), ("loom", "hrx"), ("gufo", "rocm")]
            .into_iter()
            .map(|(recipe, backend)| InstalledBackend {
                recipe: recipe.into(),
                backend: backend.into(),
                state: "installed".into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

async fn startup_profiles(
    catalog: LemonadeServerCatalog,
    config: &AppConfig,
) -> [AvailableModel; 2] {
    // Chat-only catalog: neither startup path needs to contact a server.
    let connection = Arc::new(LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap());
    let early = prepare_lemonade_chat(connection.clone(), &catalog, config);
    let final_activation = activate_lemonade_capabilities(
        connection,
        catalog,
        Arc::new(config.clone()),
        StartupTimeline::default(),
    )
    .await
    .unwrap();
    let early_model = early.models[early.preferred_idx].clone();
    let final_model = final_activation.llm_models[final_activation.preferred_idx].clone();
    assert_eq!(early.provider.unwrap().model, early_model.model_id);
    assert_eq!(
        final_activation.chat_provider.unwrap().model,
        final_model.model_id
    );
    [early_model, final_model]
}

#[tokio::test]
async fn auto_startup_uses_loom_on_gpu_only_and_gufo_with_xdna_without_flm() {
    let mut config = AppConfig::default();
    config.lemonade.hardware_profile_initialized = false;
    config.models.llm_model_preferences = vec![GGUF.into()];
    config.chat.gpu.temperature = Some(0.25);
    for (id, ctx_size) in [(LOOM, 4096), (GUFO, 8192)] {
        config.models.load_params.insert(
            id.into(),
            ModelLoadParams {
                ctx_size: Some(ctx_size),
                ..Default::default()
            },
        );
    }
    // Both engines and weights are present; only the XDNA inventory changes.
    for (xdna, id, recipe, ctx_size) in [(false, LOOM, "loom", 4096), (true, GUFO, "gufo", 8192)] {
        let catalog = catalog(xdna);
        let mut config = config.clone();
        assert!(config.initialize_hardware_profile(&catalog));
        assert_eq!(config.chat.preferred_device, ChatDevice::Auto);
        assert!(config.chat.gpu.model.is_none());
        for profile in startup_profiles(catalog, &config).await {
            assert_eq!(
                (
                    profile.model_id.as_str(),
                    profile.recipe.as_str(),
                    profile.backend
                ),
                (id, recipe, None)
            );
            assert_eq!(
                profile.load_options,
                ModelLoadOptions {
                    ctx_size: Some(ctx_size),
                    ..Default::default()
                }
            );
            assert_eq!(profile.sampling.temperature, Some(0.25));
        }
    }
}

#[tokio::test]
async fn gpu_startup_diagnoses_conflicting_gguf_pin_without_rewriting_it() {
    const DEFAULT_CPU: &str = "First-CPU-GGUF";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let saved = format!(
        r#"
[lemonade]
hardware_profile_initialized = true
[chat]
preferred_device = "gpu"
[chat.gpu]
model = "{GGUF}"
temperature = 0.25
[chat.cpu]
temperature = 0.75
[models]
llm_model_preferences = ["{DEFAULT_CPU}", "{GGUF}"]
[models.load_params]
"{GGUF}" = {{ ctx_size = 4096, batch_size = 128 }}
"{LOOM}" = {{ ctx_size = 8192 }}
"#
    );
    std::fs::write(&path, &saved).unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut catalog = catalog(false);
    catalog.models.push(CatalogModel {
        id: DEFAULT_CPU.into(),
        recipe: "llamacpp".into(),
        downloaded: true,
        labels: ["chat".into()].into(),
        ..Default::default()
    });
    // A GPU profile can run only if Loom's weights are present; the pin is
    // runnable on CPU in both cases, and Gufo is ineligible without XDNA.
    for loom_downloaded in [false, true] {
        catalog
            .models
            .iter_mut()
            .find(|model| model.id == LOOM)
            .unwrap()
            .downloaded = loom_downloaded;
        if !loom_downloaded {
            // Without the pin, both startup paths really do prefer the other
            // CPU model; falling back to the first model cannot pass below.
            let mut unpinned = config.clone();
            unpinned.chat.gpu.model = None;
            for profile in startup_profiles(catalog.clone(), &unpinned).await {
                assert_eq!(profile.model_id, DEFAULT_CPU);
            }
        }
        let (id, recipe, device, temperature, load_options) = if loom_downloaded {
            (
                LOOM,
                "loom",
                "gpu",
                0.25,
                ModelLoadOptions {
                    ctx_size: Some(8192),
                    ..Default::default()
                },
            )
        } else {
            (
                GGUF,
                "llamacpp",
                "cpu",
                0.75,
                ModelLoadOptions {
                    ctx_size: Some(4096),
                    batch_size: Some(128),
                    llamacpp_backend: Some("cpu".into()),
                    ..Default::default()
                },
            )
        };
        for profile in startup_profiles(catalog.clone(), &config).await {
            assert_eq!(
                (profile.model_id.as_str(), profile.recipe.as_str()),
                (id, recipe)
            );
            assert_eq!(profile.backend, load_options.llamacpp_backend);
            assert_eq!(profile.load_options, load_options);
            assert_eq!(profile.sampling.temperature, Some(temperature));
            let conflict = format!(
                "configured model {GGUF} runs on cpu, not the preferred device gpu; using {id} on {device}"
            );
            assert!(
                profile
                    .effective_limits
                    .unwrap()
                    .diagnostics
                    .contains(&conflict)
            );
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    }
}
