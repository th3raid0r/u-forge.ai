//! Real factory, registration lookups, admission and HTTP transports.
use super::*;
use crate::ai::embeddings::EmbeddingProvider;
use crate::lemonade::{
    LoadedModelEntry, ProviderSlot,
    topology::{AdapterId, FabricClaim, MemoryFabric, PlacementProbe, WorkerPlacement},
};

const GGUF: &str = "ggml-org/embeddinggemma-300M-GGUF:Q8_0";
const FLM: &str = "embed-gemma-300m-FLM";

struct Probe;
impl PlacementProbe for Probe {
    fn observe(&self, _: &str, row: &LoadedModelEntry) -> Option<WorkerPlacement> {
        let card = |bus: &str| MemoryFabric::DedicatedVram(AdapterId::PciBus(bus.into()));
        Some(WorkerPlacement {
            incarnation: row.model_name.clone(),
            gpu: if row.device == "gpu" {
                vec![card("0000:01:00.0")]
            } else {
                vec![]
            },
            npu: if row.device == "npu" {
                vec![card("0000:02:00.0")]
            } else {
                vec![]
            },
            host_staging: false,
        })
    }
}

fn candidate(name: &str, backend: Option<&str>) -> SelectedModel {
    SelectedModel {
        model_id: name.into(),
        recipe: if backend.is_some() { "llamacpp" } else { "flm" }.into(),
        checkpoint: if backend.is_some() {
            GGUF
        } else {
            "embed-gemma:300m"
        }
        .into(),
        backend: backend.map(str::to_owned),
        load_opts: ModelLoadOptions {
            llamacpp_device: (backend == Some("vulkan")).then(|| "Vulkan0".into()),
            ..Default::default()
        },
        quality_tier: QualityTier::Standard,
        max_context_window: None,
        tool_capable: false,
        reasoning_capable: false,
        diagnostics: vec![],
    }
}

fn resident(sel: &SelectedModel) -> Value {
    let name = sel.model_id.trim_start_matches("user.");
    let mut options = json!({"ctx_size":2048});
    if let Some(backend) = &sel.backend {
        options["llamacpp_backend"] = json!(backend);
        options["llamacpp_args"] = json!("--ubatch-size 2048");
        if let Some(device) = &sel.load_opts.llamacpp_device {
            options["llamacpp_device"] = json!(device);
        }
    }
    json!({"model_name":name,"recipe":sel.recipe,"checkpoint":sel.checkpoint,"type":"embedding",
        "backend_url":format!("http://localhost/{name}"),"recipe_options":options,
        "device":match sel.backend.as_deref() {None=>"npu",Some("cpu")=>"cpu",_=>"gpu"}})
}

fn health(rows: &[Value]) -> Value {
    json!({"status":"ok","version":"2026.50.10","max_models":{"embedding":2},"all_models_loaded":rows})
}

async fn build(
    service: &Service,
    connection: Arc<LemonadeConnection>,
    selected: &SelectedModel,
    rows: &mut Vec<Value>,
    primary: Option<&crate::LemonadeProvider>,
) -> crate::LemonadeProvider {
    let name = &selected.model_id;
    let row = resident(selected);
    service.bare_registration(
        row["model_name"].as_str().unwrap(),
        "user",
        &selected.recipe,
        &selected.checkpoint,
    );
    let (built, ()) = tokio::join!(
        async {
            if let Some(primary) = primary {
                return primary
                    .activate_companion(selected, &CancellationToken::new())
                    .await
                    .unwrap();
            }
            let built = ProviderFactory::build_with_connection(
                selected,
                Capability::Embedding,
                connection,
                1,
                &[],
            )
            .await
            .unwrap();
            let ProviderSlot::Embedding(provider) = built.provider else {
                panic!()
            };
            provider.as_lemonade().unwrap().clone()
        },
        async {
            if primary.is_some() {
                service
                    .next("GET /v1/health")
                    .await
                    .reply(health(rows))
                    .await;
            }
            service
                .next("GET /v1/health")
                .await
                .reply(health(rows))
                .await;
            let load = service.next("POST /v1/load").await;
            let mut exact = row["recipe_options"].clone();
            exact["model_name"] = json!(name);
            assert_eq!(load.body, exact);
            load.reply(json!({"status":"success","model_name":name,"recipe":selected.recipe,"checkpoint":selected.checkpoint})).await;
            rows.push(row);
            service
                .next("GET /v1/health")
                .await
                .reply(health(rows))
                .await;
            let probe = service.next("POST /v1/embeddings").await;
            assert_eq!(
                probe.body,
                json!({"model":name,"input":["dimension probe"]})
            );
            probe.vector_values(name, vec![1.; 768]).await;
            if primary.is_some() {
                for _ in 0..2 {
                    service
                        .next("GET /v1/health")
                        .await
                        .reply(health(rows))
                        .await;
                }
            }
        }
    );
    built
}

#[tokio::test]
async fn two_warm_registrations_reach_the_wire_without_a_handoff_load() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    for other in [
        candidate("user.gemma-gpu", Some("vulkan")),
        candidate(FLM, None),
    ] {
        let service = Service::new().await;
        let connection = Arc::new(
            (*service.connection())
                .clone()
                .with_placement_probe(Arc::new(Probe)),
        );
        let mut rows = Vec::new();
        let a = build(
            &service,
            connection.clone(),
            &candidate("user.gemma-cpu", Some("cpu")),
            &mut rows,
            None,
        )
        .await;
        let b = build(&service, connection.clone(), &other, &mut rows, Some(&a)).await;
        service.1.lock().insert("/v1/health".into(), health(&rows));
        let (left, right, ()) = tokio::join!(a.embed("left"), b.embed("right"), async {
            // Neither request receives a byte until both are inside the service.
            let first = service.next("POST /v1/embeddings").await;
            let second = service.next("POST /v1/embeddings").await;
            assert_ne!(first.body["model"], second.body["model"]);
            for request in [second, first] {
                let (model, input) = if request.body["model"] == a.model {
                    (&a.model, "left")
                } else {
                    (&b.model, "right")
                };
                assert_eq!(request.body, json!({"model":model,"input":[input]}));
                request.vector_values(model, vec![1.; 768]).await;
            }
        });
        left.unwrap();
        right.unwrap();
        // Health can describe an evicted worker, a replacement at a new port,
        // or two names fronting the same process. None can keep a partial grant.
        let check = async |snapshot: Value| {
            let (claim, ()) = tokio::join!(b.resident_claim(), async {
                service.next("GET /v1/health").await.reply(snapshot).await;
            });
            claim
        };
        let FabricClaim::Resident(binding) = check(health(&rows)).await else {
            panic!()
        };
        let mut replacement = rows.clone();
        replacement[1]["backend_url"] = json!("http://localhost/replaced");
        let client = crate::lemonade::LemonadeHttpClient::from_connection(connection.clone());
        for stale in [health(&replacement), health(&rows[..1])] {
            let (result, ()) = tokio::join!(binding.verify(&client), async {
                service.next("GET /v1/health").await.reply(stale).await;
            });
            assert!(result.is_err());
        }
        replacement[1]["backend_url"] = rows[0]["backend_url"].clone();
        assert!(matches!(
            check(health(&replacement)).await,
            FabricClaim::ServerExclusive { .. }
        ));
        let mut single = health(&rows);
        single["max_models"]["embedding"] = json!(1);
        assert!(matches!(
            check(single).await,
            FabricClaim::ServerExclusive { .. }
        ));
        let mut full = health(&rows[..1]);
        full["max_models"]["embedding"] = json!(1);
        let token = CancellationToken::new();
        service.1.lock().insert("/v1/health".into(), full);
        let rejected = tokio::select! {
            result = a.activate_companion(&other, &token) => result,
            _ = service.next("POST /v1/load") => panic!("one slot must not trigger a companion load"),
        };
        assert!(matches!(
            rejected,
            Err(InferenceError::CapabilityUnavailable {
                capability: "spare companion embedding residency"
            })
        ));
    }
}
