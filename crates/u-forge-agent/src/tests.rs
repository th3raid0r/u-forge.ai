#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "../../u-forge-core/tests/support/discovery.rs"]
mod discovery;
#[path = "../../u-forge-core/tests/support/location_world.rs"]
mod location_world;
mod mutations;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod saved_writes;

/// The same saved source and explicit alternative on the RC and Pi paths.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) fn uuid_macros() -> [crate::ScriptMacro; 2] {
    [
        ("compactId", "return params.id.replace(/-/g, '');"),
        ("compactIdPlain", "return params.id.replaceAll('-', '');"),
    ]
    .map(|(name, code)| crate::ScriptMacro {
        name: name.into(),
        description: "Remove UUID separators".into(),
        params: serde_json::from_value(json!({"id":"7606784d-7172-44e0-996e-bebdb640227b"}))
            .unwrap(),
        code: code.into(),
    })
}

pub(crate) mod ordinary;
#[path = "../../u-forge-core/tests/support/pairs.rs"]
mod pairs;

#[tokio::test]
async fn assistant_cites_renamed_location_not_the_title() -> anyhow::Result<()> {
    use u_forge_core::{Edge, EdgeEdit, EdgeType};
    let temp = TempDir::new()?;
    let graph = location_world::world(temp.path(), Some("Windport"), Some("Windport")).await?;
    let id = graph.find_by_name("npc", location_world::WARDEN)?[0].id;
    let mut vault = graph
        .find_by_name("location", location_world::VAULT)?
        .remove(0);
    let before = graph.get_relationships(id)?.remove(0);
    let mut edit = graph.begin_patch(id)?;
    edit.edges.push(EdgeEdit::Remove((&before).into()));
    edit.edges.push(EdgeEdit::Put(Edge::new(
        id,
        vault.id,
        EdgeType::new("located_in"),
    )));
    edit.confirm_field("located_in", Some(vault.id));
    graph.commit_edit(&edit, &CancellationToken::new())?;
    vault.name = "Chroniclevault".into();
    graph.update_object(vault.clone())?;
    drop(graph);
    let graph = Arc::new(KnowledgeGraph::new(temp.path())?);
    graph.refresh_search(&CancellationToken::new())?;
    let tool = super::tools::FtsSearchTool::new(graph);
    let hits = tool
        .call(&mut ToolContext::new(), json!({"query":"Chroniclevault"}))
        .await?;
    assert!(
        hits.contains("Chunk:")
            && hits.contains(&format!("/relationships/located_in/{id}/{}", vault.id))
            && hits.contains("Warden Mira Reed located_in Chroniclevault"),
        "{hits}"
    );
    assert!(!hits.contains(&format!("/relationships/located_in/{id}/{}", before.to)));
    let title = tool
        .call(&mut ToolContext::new(), json!({"query":"Windport"}))
        .await?;
    assert!(
        title.contains("Warden of Windport")
            && !title.contains("Warden Mira Reed located_in Windport"),
        "{title}"
    );
    Ok(())
}

#[tokio::test]
async fn offline_assistant_cites_oath_and_rejects_stale_bell_link() -> anyhow::Result<()> {
    use u_forge_core::PropertyType;

    let temp = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(temp.path())?);
    let rules = |cardinality| -> anyhow::Result<_> {
        let mut schema = pairs::rules(temp.path(), "Bell", cardinality)?;
        let condition =
            PropertyType::Object([("when".into(), PropertySchema::string("Trigger"))].into());
        let oath = schema.object_types.get_mut("Oath").unwrap();
        oath.properties
            .insert("conditions".into(), PropertySchema::array(condition));
        Ok(schema)
    };
    graph.get_schema_manager().save_schema(&rules("one")?)?;
    let add =
        |kind: &str, name: &str| graph.add_object(ObjectMetadata::new(kind.into(), name.into()));
    let oath = graph.add_object(
        ObjectMetadata::new("Oath".into(), "Vow".into())
            .with_json_property("conditions".into(), json!([{"when":"Moondawn"}])),
    )?;
    let bell = add("Bell", "Dawn")?;
    let second = add("Bell", "Noon")?;
    let seal = add("Seal", "Wax")?;
    let door = add("Door", "Gate")?;
    let summary =
        super::budget::bounded_schema_summary(&graph.ontology(), Default::default(), 4096).text;
    assert!(
        summary.contains("Oath.bound → Bell (one; inverse: bound by)")
            && summary.contains("Seal.bound → Door")
            && !summary.contains("sources: ["),
        "{summary}"
    );
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let tool = super::UpsertEdgeTool::new(graph.clone(), queue.clone(), None);
    let mut ctx = ToolContext::new();
    for (from, to, ok) in [
        (oath, door, false),
        (seal, bell, false),
        (oath, bell, true),
        (seal, door, true),
        (oath, second, false),
    ] {
        let result = tool
            .clone()
            .with_delivery(delivery(&graph))
            .call(
                &mut ctx,
                json!({"source":from.to_string(),"target":to.to_string(),"edge_type":"binds"}),
            )
            .await;
        assert_eq!(result.is_ok(), ok, "{result:?}");
    }
    super::UpsertNodeTool::new(graph.clone(), queue, None)
        .with_delivery(delivery(&graph))
        .call(
            &mut ctx,
            json!({"node_id":bell.to_string(),"name":"Nightfall","object_type":"Bell"}),
        )
        .await?;
    let search = super::tools::FtsSearchTool::new(graph.clone());
    let edge = format!("/relationships/binds/{oath}/{bell}: Vow binds Nightfall");
    let hits = search.call(&mut ctx, json!({"query":"Nightfall"})).await?;
    let nested = search.call(&mut ctx, json!({"query":"Moondawn"})).await?;
    for (output, id) in [(&hits, oath), (&hits, bell), (&nested, oath)] {
        let chunk = graph.get_text_chunks(id)?[0].id;
        let block = output
            .split("\n\n")
            .find(|block| block.contains(&format!("[id: {id}]")))
            .unwrap_or_else(|| panic!("no result for {id}: {output}"));
        assert!(block.contains(&format!("Chunk: {chunk}")), "{block}");
        assert_eq!(block.matches(&edge).count(), 1, "{block}");
        if id == oath {
            assert!(
                block.contains("/properties/conditions/0/when: Moondawn"),
                "{block}"
            );
        }
    }
    assert_eq!(hits.matches(&edge).count(), 2, "{hits}");
    assert_eq!(graph.get_all_edges()?.len(), 2);

    let run = super::stream::AgentTools::new(
        graph.begin_mutation_run(None, true)?,
        graph.ontology(),
        CancellationToken::new(),
    );
    let stale = tool.clone().during_generation(run);
    let many = graph.preview_imported_schemas(rules("many")?)?;
    assert!(
        many.changes()
            .iter()
            .any(|line| line.contains(&oath.to_string()) && line.contains(&bell.to_string()))
    );
    assert!(many.conflicts().is_empty(), "{:?}", many.conflicts());
    graph.activate_schemas(&many, &CancellationToken::new())?;

    // The second Bell is legal now, but only a fresh call can bind it.
    let link = json!({"source":oath,"target":second,"edge_type":"binds"});
    let error = stale.call(&mut ctx, link.clone()).await.unwrap_err();
    assert!(error.to_string().contains("ontology changed"), "{error}");
    assert!(graph.get_relationships(second)?.is_empty());
    assert_eq!(graph.get_relationships(oath)?[0].to, bell);
    tool.with_delivery(delivery(&graph))
        .call(&mut ctx, link)
        .await?;
    assert_eq!(graph.get_relationships(second)?[0].from, oath);
    Ok(())
}

use super::tools::validation::{self, validate_tool_args};
use super::tools::{
    append_evidence, format_search_response, preflight_edge_contract, preflight_node_properties,
    resolve_node,
};
use super::{AgentParams, GraphAgent};
use rig::tool::{Tool, ToolContext};
use serde_json::json;
use std::collections::HashSet;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tempfile::TempDir;
use u_forge_core::ai::embeddings::{EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType};
use u_forge_core::lemonade::{BuiltProvider, Capability, ProviderSlot};
use u_forge_core::queue::{CancellationToken, InferenceQueue, InferenceQueueBuilder};
use u_forge_core::schema::ValidationRule;
use u_forge_core::search::{SearchStageOutcome, SearchStageOutcomes, SearchStageStatus};
use u_forge_core::{
    Edge, EdgeType, KnowledgeGraph, ObjectId, ObjectMetadata, ObjectTypeSchema, PropertySchema,
    SchemaDefinition,
};

#[tokio::test]
async fn tool_catalog_matches_validation_budget_and_rig_registration() {
    let expected_names = [
        "search_hybrid",
        "search_fts",
        "search_semantic",
        "upsert_node",
        "upsert_edge",
        "viewpoint",
    ];
    let catalog = validation::catalog();
    let names = catalog.iter().map(|spec| spec.name).collect::<HashSet<_>>();
    assert_eq!(names, expected_names.into_iter().collect());
    assert_eq!(catalog.len(), names.len());
    assert!(
        validate_tool_args("missing_tool", &json!({}))
            .unwrap_err()
            .to_string()
            .contains("missing_tool")
    );

    let definitions = validation::tool_definitions();
    let serialized = validation::serialized_tool_definitions().unwrap();
    assert_eq!(serialized.len(), definitions.len());
    for (definition, serialized) in definitions.iter().zip(&serialized) {
        let wrapper: serde_json::Value = serde_json::from_str(serialized).unwrap();
        assert_eq!(wrapper["type"], "function");
        assert_eq!(
            wrapper["function"],
            serde_json::to_value(definition).unwrap()
        );
    }

    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let params = AgentParams::default();
    let graph_agent =
        GraphAgent::new("http://127.0.0.1:13305/api/v1", graph, queue, None, "test").unwrap();
    let budget = graph_agent.prepare_budget("test", &params);
    let run = u_forge_core::lemonade::ChatRunContext {
        profile: None,
        cancellation: CancellationToken::new(),
    }
    .start(move |mut sink| async move {
        let chat = sink
            .agent_chat(graph_agent.connection.clone(), "test-model")
            .await
            .unwrap();
        let rig_agent = graph_agent.build_agent_with_params(
            "test-model",
            u_forge_core::ReasoningPolicy::Default,
            &params,
            &super::stream::AgentTools::new(
                graph_agent.graph.begin_mutation_run(None, true).unwrap(),
                budget.ontology.clone(),
                CancellationToken::new(),
            ),
            budget,
            chat,
        );
        let registered = rig_agent.tool_definitions(None).await.unwrap();
        assert!(registered.iter().map(Arc::as_ref).eq(&definitions));
        Ok(None)
    });
    run.completion.await.unwrap();
}

enum EmbeddingBehavior {
    Success,
    Slow,
    Fail,
    Cancel(CancellationToken),
}

struct CountingEmbeddingProvider {
    calls: Arc<AtomicUsize>,
    behavior: EmbeddingBehavior,
}

#[async_trait::async_trait]
impl EmbeddingProvider for CountingEmbeddingProvider {
    async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match &self.behavior {
            EmbeddingBehavior::Success => {}
            EmbeddingBehavior::Slow => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await
            }
            EmbeddingBehavior::Fail => anyhow::bail!("simulated embedding failure"),
            EmbeddingBehavior::Cancel(token) => token.cancel(),
        }
        let seed = text.len() as f32;
        Ok((0..768)
            .map(|index| ((seed + index as f32) % 1000.0) / 1000.0)
            .collect())
    }

    async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
        let mut embeddings = Vec::with_capacity(texts.len());
        for text in texts {
            embeddings.push(self.embed(&text).await?);
        }
        Ok(embeddings)
    }

    fn dimensions(&self) -> anyhow::Result<usize> {
        Ok(768)
    }

    fn max_tokens(&self) -> anyhow::Result<usize> {
        Ok(512)
    }

    fn provider_type(&self) -> EmbeddingProviderType {
        EmbeddingProviderType::Lemonade
    }

    fn embedding_space(&self) -> Option<u_forge_core::EmbeddingSpace> {
        Some(u_forge_core::EmbeddingSpace {
            model: "agent-edge-test".into(),
            checkpoint_revision: "fixture:v1".into(),
            preprocessing: "text-length:v1".into(),
            output_transform: "fixture:f32".into(),
            implementation: "agent-edge-test:v1".into(),
            dimensions: 768,
        })
    }

    fn model_info(&self) -> Option<EmbeddingModelInfo> {
        Some(EmbeddingModelInfo {
            name: "agent-edge-test".to_string(),
            dimensions: 768,
            description: None,
        })
    }
}

pub(crate) fn counting_embedding_queue() -> (Arc<InferenceQueue>, Arc<AtomicUsize>) {
    embedding_queue(EmbeddingBehavior::Success)
}

fn embedding_queue(behavior: EmbeddingBehavior) -> (Arc<InferenceQueue>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = CountingEmbeddingProvider {
        calls: calls.clone(),
        behavior,
    };
    let queue = InferenceQueueBuilder::new()
        .with_provider(BuiltProvider {
            name: "agent-edge-test".to_string(),
            capability: Capability::Embedding,
            provider: ProviderSlot::Embedding(Arc::new(provider)),
            weight: 100,
        })
        .build();
    (Arc::new(queue), calls)
}

fn graph_with_edge_contract() -> (Arc<KnowledgeGraph>, TempDir, ObjectId, ObjectId, ObjectId) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let mut schema = SchemaDefinition::new(
        "imported_schemas".to_string(),
        "1.0.0".to_string(),
        "test".to_string(),
    );
    schema.add_object_type(
        "character".to_string(),
        ObjectTypeSchema::new("character".to_string(), "Character".to_string()),
    );
    schema.add_object_type(
        "location".to_string(),
        ObjectTypeSchema::new("location".to_string(), "Location".to_string())
            .with_property("description".into(), PropertySchema::string("Description")),
    );
    schema.add_edge_type(
        "protects".to_string(),
        u_forge_core::EdgeTypeSchema::new("protects".to_string(), "Guards a place".to_string())
            .with_source_types(vec!["character".to_string()])
            .with_target_types(vec!["location".to_string()]),
    );
    schema.add_edge_type(
        "knows".to_string(),
        u_forge_core::EdgeTypeSchema::new(
            "knows".to_string(),
            "Knows another character".to_string(),
        )
        .with_source_types(vec!["character".to_string()])
        .with_target_types(vec!["character".to_string()]),
    );
    graph.get_schema_manager().save_schema(&schema).unwrap();

    let guardian = graph
        .add_object(ObjectMetadata::new(
            "character".to_string(),
            "Guardian".to_string(),
        ))
        .unwrap();
    let sanctum = graph
        .add_object(ObjectMetadata::new(
            "location".to_string(),
            "Sanctum".to_string(),
        ))
        .unwrap();
    let intruder = graph
        .add_object(ObjectMetadata::new(
            "character".to_string(),
            "Intruder".to_string(),
        ))
        .unwrap();
    // Start each tool test with the existing world already searchable.
    graph.refresh_search(&CancellationToken::new()).unwrap();
    (graph, temp, guardian, sanctum, intruder)
}

fn stage(status: SearchStageStatus, diagnostic: Option<&str>) -> SearchStageOutcome {
    SearchStageOutcome {
        status,
        diagnostic: diagnostic.map(str::to_string),
    }
}

#[test]
fn semantic_search_failure_explains_unavailable_lanes_and_recovery() {
    let outcomes = SearchStageOutcomes {
        fts: stage(SearchStageStatus::IntentionallySkipped, None),
        standard_semantic: stage(
            SearchStageStatus::Failed,
            Some("embedding provider rejected the request"),
        ),
        high_quality_semantic: stage(
            SearchStageStatus::Unavailable,
            Some("HQ embedding queue is not configured"),
        ),
        reranking: stage(SearchStageStatus::IntentionallySkipped, None),
    };

    let message = format_search_response(
        "Semantic",
        "Z-Rho",
        Vec::new(),
        &outcomes,
        crate::tools::ReadFormat::Ordinary,
    )
    .expect("expected search unavailability is a normal tool response");
    assert!(message.contains("Semantic search is unavailable"));
    assert!(message.contains("embedding provider rejected the request"));
    assert!(message.contains("HQ embedding queue is not configured"));
    assert!(message.contains("keyword search"));
    assert!(message.contains("rebuild the semantic index from Settings"));
}

#[test]
fn search_content_is_not_discarded_at_128_tokens() {
    let content = "Z-Rho lore detail ".repeat(180);
    assert!(super::count_tokens(&content) > 128);
    let id = u_forge_core::ChunkId::new_v4();
    let mut output = String::new();
    append_evidence(&mut output, id, &content);
    assert_eq!(
        output,
        format!("  Chunk: {id}\n  Matched content: {content}\n")
    );
}

#[test]
fn agent_sampling_uses_current_lemonade_wire_names() {
    let params = AgentParams {
        top_p: Some(0.8),
        top_k: Some(40),
        min_p: Some(0.05),
        frequency_penalty: Some(0.1),
        presence_penalty: Some(0.2),
        repetition_penalty: Some(1.1),
        seed: Some(7),
        stop: Some(vec!["END".into()]),
        ..AgentParams::default()
    };
    let value = GraphAgent::build_additional_params(&params).unwrap();
    assert_eq!(value["repeat_penalty"], 1.1);
    assert!(value.get("repetition_penalty").is_none());
    assert_eq!(value["top_p"], 0.8);
    assert_eq!(value["top_k"], 40);
    assert_eq!(value["stop"], json!(["END"]));
}

#[test]
fn agent_reasoning_policy_omits_default_and_sends_explicit_states() {
    let params = AgentParams::default();
    let default = GraphAgent::build_request_additional_params(
        &params,
        u_forge_core::ReasoningPolicy::Default,
    );
    assert!(default.get("enable_thinking").is_none());
    let enabled = GraphAgent::build_request_additional_params(
        &params,
        u_forge_core::ReasoningPolicy::Enabled,
    );
    assert_eq!(enabled["enable_thinking"], true);
    let disabled = GraphAgent::build_request_additional_params(
        &params,
        u_forge_core::ReasoningPolicy::Disabled,
    );
    assert_eq!(disabled["enable_thinking"], false);
}

#[tokio::test]
async fn keyword_tool_returns_the_best_node_and_its_best_chunk_first() {
    use super::tools::FtsSearchTool;
    use u_forge_core::{ChunkType, ObjectBuilder};

    let dir = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let city = ObjectBuilder::location("City".into())
        .add_to_graph(&graph)
        .unwrap();
    let archive = ObjectBuilder::location("Archive".into())
        .add_to_graph(&graph)
        .unwrap();
    // Put the best chunk beyond the tool's four candidates for a one-node request.
    let [city_best, _, _, _, archive_best] = [
        (city, "The Vault stands by the river"),
        (city, "A long walk to the Vault from the old gate"),
        (
            archive,
            "The records mention a Vault among many other sites",
        ),
        (city, "There are many paths through the city to the Vault"),
        (archive, "Vault Vault Vault"),
    ]
    .map(|(node, text)| {
        let ids = graph
            .add_text_chunk(node, text.into(), ChunkType::UserNote)
            .unwrap();
        assert_eq!(ids.len(), 1);
        ids[0]
    });

    let tool = FtsSearchTool::new(graph);
    for limit in [1, 2] {
        let output = tool
            .call(
                &mut ToolContext::new(),
                json!({"query": "Vault?", "limit": limit}),
            )
            .await
            .unwrap();
        let best = format!(
            "[1] Archive (location) [id: {archive}] [cite: location:archive]\n  Chunk: {archive_best}\n  Matched content: Vault Vault Vault\n"
        );
        assert!(output.contains(&best), "{output}");
        assert_eq!(output.matches("Matched content:").count(), limit);
        if limit == 2 {
            let next = format!(
                "[2] City (location) [id: {city}] [cite: location:city]\n  Chunk: {city_best}\n  Matched content: The Vault stands by the river\n"
            );
            assert!(output.contains(&next), "{output}");
        }
    }
}

#[test]
fn tool_catalog_validates_closed_draft_2020_12_objects() {
    for spec in validation::catalog() {
        assert_eq!(
            spec.parameters()["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        let mut args = match spec.name {
            "search_fts" | "search_hybrid" | "search_semantic" => json!({"query":"gate"}),
            "upsert_node" => json!({"name":"Gate","object_type":"place"}),
            "upsert_edge" => json!({"source":"A","target":"B","edge_type":"near"}),
            "viewpoint" => json!({"viewpoint_id":"00000000-0000-4000-8000-000000000001"}),
            name => panic!("missing validation fixture for {name}"),
        };
        validate_tool_args(spec.name, &args).unwrap();
        args["$ref"] = json!("https://example.invalid/schema");
        let error = validate_tool_args(spec.name, &args).unwrap_err();
        assert!(error.to_string().contains("$ref"), "{error}");
    }
}

#[test]
fn search_requires_a_query_and_rejects_unknown_or_mistyped_options() {
    validate_tool_args("search_fts", &json!({"query":"test"})).unwrap();
    for (args, field) in [
        (json!({"limit":5}), "query"),
        (json!({"query":"test","limit":"ten"}), "limit"),
        (json!({"query":"test","qury":"typo"}), "qury"),
    ] {
        let error = validate_tool_args("search_fts", &args)
            .unwrap_err()
            .to_string();
        assert!(error.contains(field), "{error}");
    }
}

#[test]
fn upsert_rejects_incomplete_or_lossy_payloads_before_dispatch() {
    validate_tool_args(
        "upsert_node",
        &json!({"name":"Gandalf","object_type":"character"}),
    )
    .unwrap();
    for (args, field) in [
        (json!({"object_type":"character"}), "name"),
        (
            json!({"name":"Gandalf","object_type":"character","typo_field":"oops"}),
            "typo_field",
        ),
        (
            json!({"name":"Crowns","object_type":"currency","properties":["42"]}),
            "properties",
        ),
    ] {
        let error = validate_tool_args("upsert_node", &args)
            .unwrap_err()
            .to_string();
        assert!(error.contains(field), "{error}");
    }
}

#[test]
fn upsert_edge_rejects_non_string_metadata_values() {
    let error = validate_tool_args(
        "upsert_edge",
        &json!({"source":"A","target":"B","edge_type":"near","metadata":{"since":42}}),
    )
    .unwrap_err();
    assert!(error.to_string().contains("/metadata/since"), "{error}");
}

#[test]
fn currency_tool_preflight_agrees_with_custom_details_and_write_rules() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    #[path = "../../u-forge-core/tests/support/quantity.rs"]
    mod quantity;
    let schema = quantity::schema();
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let mut node = ObjectMetadata::new("currency".into(), "Crowns".into());
    node.properties = json!({"quantity":"42"});
    preflight_node_properties(&graph, &mut node).unwrap();
    graph.add_object(node.clone()).unwrap();
    node.properties = json!({"quantity":42});
    let error = preflight_node_properties(&graph, &mut node).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("property 'quantity': expected string, got number")
    );
    assert!(graph.update_object(node.clone()).is_err());
    assert_eq!(
        graph.get_object(node.id).unwrap().unwrap().properties,
        json!({"quantity":"42"})
    );
}

#[test]
fn upsert_node_preflight_reports_rules_and_applies_coercion() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let mut schema = SchemaDefinition::new(
        "imported_schemas".to_string(),
        "1.0.0".to_string(),
        "test".to_string(),
    );
    schema.add_object_type(
        "spell".to_string(),
        ObjectTypeSchema::new("spell".to_string(), "Spell".to_string())
            .with_property(
                "level".to_string(),
                PropertySchema::number("level")
                    .with_validation(ValidationRule::new().with_value_range(Some(1.0), Some(5.0))),
            )
            .with_required_property("level".to_string()),
    );
    graph.get_schema_manager().save_schema(&schema).unwrap();

    let mut invalid = ObjectMetadata::new("spell".to_string(), "Impossible".to_string())
        .with_property("level".to_string(), "9".to_string());
    let error = preflight_node_properties(&graph, &mut invalid)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("property 'level': maximum value is 5"),
        "{error}"
    );

    let mut valid = ObjectMetadata::new("spell".to_string(), "Shield".to_string())
        .with_property("level".to_string(), "3".to_string());
    preflight_node_properties(&graph, &mut valid).unwrap();
    assert_eq!(valid.get_json_property("level"), Some(&json!(3.0)));
}

#[test]
fn upsert_preflight_keeps_existing_binding_and_creates_unbound() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    for (namespace, field) in [("imported_schemas", "replicas"), ("archive", "timeout")] {
        let mut schema = SchemaDefinition::new(namespace.into(), "1".into(), String::new());
        schema.add_object_type(
            "Service".into(),
            ObjectTypeSchema::new("Service".into(), String::new())
                .with_property(field.into(), PropertySchema::number(field))
                .with_required_property(field.into()),
        );
        graph.get_schema_manager().save_schema(&schema).unwrap();
    }
    let original = ObjectMetadata::new("Service".into(), "Worker".into())
        .with_schema("archive".into())
        .with_json_property("timeout".into(), json!(2));
    let id = graph.add_object(original).unwrap();
    let mut existing = graph.get_object(id).unwrap().unwrap();
    existing.properties = json!({"replicas":"4"});
    assert!(preflight_node_properties(&graph, &mut existing).is_err());
    existing.properties = json!({"timeout":"4"});
    preflight_node_properties(&graph, &mut existing).unwrap();
    graph.update_object(existing).unwrap();
    assert_eq!(
        graph.get_object(id).unwrap().unwrap().properties,
        json!({"timeout":4.0})
    );
    let mut new = ObjectMetadata::new("Service".into(), "API".into())
        .with_property("replicas".into(), "3".into());
    preflight_node_properties(&graph, &mut new).unwrap();
    graph.add_object(new).unwrap();
}

#[test]
fn upsert_edge_preflight_reports_sorted_schema_choices() {
    let (graph, _temp, guardian, sanctum, _intruder) = graph_with_edge_contract();

    let edge = Edge::new(guardian, sanctum, EdgeType::new("invented"));
    let error = preflight_edge_contract(&graph, &edge)
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("Valid edge types: knows, protects"),
        "{error}"
    );
    assert!(graph.get_relationships(guardian).unwrap().is_empty());
}

#[test]
fn upsert_edge_preflight_reports_invalid_endpoint_pair() {
    let (graph, _temp, guardian, _sanctum, intruder) = graph_with_edge_contract();

    let edge = Edge::new(guardian, intruder, EdgeType::new("protects"));
    let error = preflight_edge_contract(&graph, &edge)
        .unwrap_err()
        .to_string();

    assert!(error.contains("character -> character"), "{error}");
    assert!(
        error.contains("does not allow target type 'character'"),
        "{error}"
    );
    assert!(graph.get_relationships(guardian).unwrap().is_empty());
}

#[tokio::test]
async fn stale_run_cannot_write_even_when_new_rules_still_allow_both_tools() {
    let (graph, _temp, _, _, _) = graph_with_edge_contract();
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let run = super::stream::AgentTools::new(
        graph.begin_mutation_run(None, true).unwrap(),
        graph.ontology(),
        CancellationToken::new(),
    );
    graph
        .get_schema_manager()
        .save_schema(&SchemaDefinition::new(
            "archive".into(),
            "1".into(),
            String::new(),
        ))
        .unwrap();
    let create = super::UpsertNodeTool::new(graph.clone(), queue.clone(), None)
        .during_generation(run.clone());
    let link =
        super::UpsertEdgeTool::new(graph.clone(), queue, None).during_generation(run.clone());
    let mut ctx = ToolContext::new();
    for result in [
        create
            .call(
                &mut ctx,
                json!({"object_type":"location","name":"Moonhaven"}),
            )
            .await,
        link.call(
            &mut ctx,
            json!({"source":"Guardian","target":"Sanctum","edge_type":"protects"}),
        )
        .await,
    ] {
        assert!(result.unwrap_err().to_string().contains("ontology changed"));
    }
    assert!(run.take_pending().is_none());
    assert_eq!(graph.get_all_objects().unwrap().len(), 3);
    assert!(graph.get_all_edges().unwrap().is_empty());
}

#[tokio::test]
async fn offline_assistant_cites_nested_evidence_without_bookkeeping() {
    let root = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(root.path()).unwrap());
    let node = ObjectMetadata::new("Oath".into(), "Promise".into()).with_json_property(
        "conditions".into(),
        json!([{"when": "Moondawn", "roll": [17, 42], "_private": "Secretmoon"}]),
    );
    let id = graph.add_object(node).unwrap();
    graph.refresh_search(&CancellationToken::new()).unwrap();
    let chunk = graph.get_text_chunks(id).unwrap()[0].id;
    let output = super::tools::FtsSearchTool::new(graph)
        .call(&mut ToolContext::new(), json!({"query":"Moondawn"}))
        .await
        .unwrap();
    assert!(output.contains(&id.to_string()));
    assert!(output.contains(&chunk.to_string()));
    assert!(output.contains("/properties/conditions/0/when: Moondawn"));
    assert!(output.contains("/properties/conditions/0/roll/1: 42"));
    assert!(!output.contains("Secretmoon"));
}

#[tokio::test]
async fn offline_create_and_link_are_searchable_in_the_same_run() {
    let (graph, _temp, guardian, _, _) = graph_with_edge_contract();
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let tools = super::stream::AgentTools::new(
        graph.begin_mutation_run(None, true).unwrap(),
        graph.ontology(),
        CancellationToken::new(),
    );
    let create = super::UpsertNodeTool::new(graph.clone(), queue.clone(), None)
        .during_generation(tools.clone());
    let link = super::UpsertEdgeTool::new(graph.clone(), queue, None).during_generation(tools);
    let search = super::tools::FtsSearchTool::new(graph.clone());
    let mut ctx = ToolContext::new();
    let start = std::time::Instant::now();
    let saved = create
        .call(
            &mut ctx,
            json!({"object_type":"location","name":"Moonhaven"}),
        )
        .await
        .unwrap();
    let returned = start.elapsed();
    let hits = search
        .call(&mut ctx, json!({"query":"Moonhaven"}))
        .await
        .unwrap();
    eprintln!(
        "offline create: return {returned:?}, FTS {:?}",
        start.elapsed()
    );
    assert!(
        saved.starts_with("Committed ") && saved.contains("Semantic indexing unavailable"),
        "{saved}"
    );
    let id = resolve_node(&graph, "Moonhaven").unwrap().to_string();
    assert!(
        saved.contains(&id) && hits.contains(&id),
        "{saved} / {hits}"
    );

    let start = std::time::Instant::now();
    let linked = link
        .call(
            &mut ctx,
            json!({"source":"Guardian","target":"Moonhaven","edge_type":"protects"}),
        )
        .await
        .unwrap();
    let returned = start.elapsed();
    let hits = search
        .call(&mut ctx, json!({"query":"protects"}))
        .await
        .unwrap();
    eprintln!(
        "offline link: return {returned:?}, FTS {:?}",
        start.elapsed()
    );
    assert!(
        linked.contains("Keyword search current")
            && linked.contains("Semantic indexing unavailable"),
        "{linked}"
    );
    assert!(
        linked.contains(&id) && linked.contains(&guardian.to_string()),
        "{linked}"
    );
    assert!(
        hits.contains(&id)
            && hits.contains(&guardian.to_string())
            && hits.contains(&format!(
                "/relationships/protects/{guardian}/{id}: Guardian protects Moonhaven"
            )),
        "{hits}"
    );
}

#[tokio::test]
async fn failed_embedding_retains_create_receipt_and_only_indexing_needs_retry() {
    let (graph, _temp, _, _, _) = graph_with_edge_contract();
    let (queue, calls) = embedding_queue(EmbeddingBehavior::Fail);
    let create =
        super::UpsertNodeTool::new(graph.clone(), queue, None).with_delivery(delivery(&graph));
    let mut ctx = ToolContext::new();
    let saved = create
        .call(
            &mut ctx,
            json!({"object_type":"character","name":"Silverwind"}),
        )
        .await
        .unwrap();
    let id = resolve_node(&graph, "Silverwind").unwrap();
    assert!(calls.load(Ordering::SeqCst) > 0);
    assert!(
        saved.starts_with("Committed ") && saved.contains(&id.to_string()),
        "{saved}"
    );
    assert!(
        saved.contains("Semantic indexing failed") && saved.contains("Do not repeat"),
        "{saved}"
    );
    let hits = super::tools::FtsSearchTool::new(graph.clone())
        .call(&mut ctx, json!({"query":"Silverwind"}))
        .await
        .unwrap();
    assert!(hits.contains(&id.to_string()), "{hits}");
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);

    let (healthy, _) = counting_embedding_queue();
    let retry = u_forge_core::EmbeddingPlan::rechunk(vec![id])
        .execute(&graph, &healthy, None, |_| {})
        .await;
    assert_eq!(retry.stored, 1);
    assert_eq!(resolve_node(&graph, "Silverwind").unwrap(), id);
}

#[tokio::test]
async fn cancelled_embedding_retains_link_receipt_and_both_search_hits() {
    let (graph, _temp, guardian, sanctum, _) = graph_with_edge_contract();
    let token = CancellationToken::new();
    let (queue, _) = embedding_queue(EmbeddingBehavior::Cancel(token.clone()));
    let link = super::UpsertEdgeTool::new(graph.clone(), queue, None)
        .with_delivery(delivery(&graph))
        .with_cancellation(token.clone());
    let mut ctx = ToolContext::new();
    let saved = link
        .call(
            &mut ctx,
            json!({"source":"Guardian","target":"Sanctum","edge_type":"protects"}),
        )
        .await
        .unwrap();
    assert!(token.is_cancelled());
    assert!(
        saved.starts_with("Committed ") && saved.contains("Semantic indexing pending (cancelled)"),
        "{saved}"
    );
    assert_eq!(graph.get_relationships(guardian).unwrap().len(), 1);
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    let hits = super::tools::FtsSearchTool::new(graph)
        .call(&mut ctx, json!({"query":"protects"}))
        .await
        .unwrap();
    for id in [guardian, sanctum] {
        assert!(
            saved.contains(&id.to_string()) && hits.contains(&id.to_string()),
            "{saved} / {hits}"
        );
    }
}

#[tokio::test]
async fn direct_create_waits_for_slow_embedding_before_same_run_search() {
    let (graph, _temp, _, _, _) = graph_with_edge_contract();
    let (queue, calls) = embedding_queue(EmbeddingBehavior::Slow);
    let create =
        super::UpsertNodeTool::new(graph.clone(), queue, None).with_delivery(delivery(&graph));
    let search = super::tools::FtsSearchTool::new(graph.clone());
    let mut ctx = ToolContext::new();
    let start = std::time::Instant::now();
    let saved = create
        .call(
            &mut ctx,
            json!({"object_type":"location","name":"Starfall"}),
        )
        .await
        .unwrap();
    let returned = start.elapsed();
    let hits = search
        .call(&mut ctx, json!({"query":"Starfall"}))
        .await
        .unwrap();
    eprintln!(
        "slow create: return {returned:?}, FTS {:?}",
        start.elapsed()
    );
    assert!(returned >= std::time::Duration::from_millis(50));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(graph.get_stats().unwrap().embedded_count, 1);
    let id = resolve_node(&graph, "Starfall").unwrap().to_string();
    assert!(
        saved.contains("Standard semantic indexing current")
            && saved.contains(&id)
            && hits.contains(&id),
        "{saved} / {hits}"
    );
}

#[tokio::test]
async fn rejected_create_has_no_write_or_deferred_work() {
    let (graph, _temp, _, _, _) = graph_with_edge_contract();
    let (queue, _) = counting_embedding_queue();
    let tools = super::stream::AgentTools::new(
        graph.begin_mutation_run(None, true).unwrap(),
        graph.ontology(),
        CancellationToken::new(),
    );
    let create =
        super::UpsertNodeTool::new(graph.clone(), queue, None).during_generation(tools.clone());
    let error = create
        .call(
            &mut ToolContext::new(),
            json!({"object_type":"invented","name":"Starfall"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("No write") && error.contains("Unknown object_type"),
        "{error}"
    );
    assert!(graph.find_by_name_only("Starfall").unwrap().is_empty());
    assert!(tools.take_pending().is_none());
}

#[tokio::test]
async fn large_offline_rename_reports_pending_then_refreshes_without_repeating_the_edit() {
    let (graph, _temp, guardian, _, _) = graph_with_edge_contract();
    for i in 0..9 {
        let location = graph
            .add_object(ObjectMetadata::new("location".into(), format!("Post {i}")))
            .unwrap();
        graph
            .connect_objects_str(guardian, location, "protects")
            .unwrap();
    }
    graph.refresh_search(&CancellationToken::new()).unwrap();
    let tools = super::stream::AgentTools::new(
        graph.begin_mutation_run(None, true).unwrap(),
        graph.ontology(),
        CancellationToken::new(),
    );
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let rename = super::UpsertNodeTool::new(graph.clone(), queue.clone(), None)
        .during_generation(tools.clone());
    let saved = rename
        .call(
            &mut ToolContext::new(),
            json!({"node_id": guardian.to_string(), "object_type":"character","name":"Silverwind"}),
        )
        .await
        .unwrap();
    assert!(
        saved.contains("Keyword indexing pending")
            && saved.contains("Semantic indexing unavailable"),
        "{saved}"
    );
    assert!(graph.search_pending().unwrap());
    let agent = GraphAgent::new(
        "http://127.0.0.1:13305/api/v1",
        graph.clone(),
        queue,
        None,
        "test",
    )
    .unwrap();
    agent.finish_indexing(&tools).await;
    assert!(!graph.search_pending().unwrap());
    assert_eq!(graph.search_chunks_fts("Silverwind", 20).unwrap().len(), 10);
}

#[tokio::test]
async fn offline_tool_rename_refreshes_destination_and_relationship_before_return() {
    let (graph, _temp, guardian, sanctum, _) = graph_with_edge_contract();
    graph
        .connect_objects_str(guardian, sanctum, "protects")
        .unwrap();
    graph.refresh_search(&CancellationToken::new()).unwrap();
    assert_eq!(graph.search_chunks_fts("Sanctum", 5).unwrap().len(), 2);
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let tool =
        super::UpsertNodeTool::new(graph.clone(), queue, None).with_delivery(delivery(&graph));
    let output = tool
        .call(
            &mut ToolContext::new(),
            json!({
                "node_id": sanctum.to_string(), "object_type":"location", "name":"Westhaven"
            }),
        )
        .await
        .unwrap();
    assert!(output.contains("Keyword search current"), "{output}");
    assert!(output.contains("Semantic indexing unavailable"), "{output}");
    assert!(
        output.contains(&guardian.to_string()) && output.contains(&sanctum.to_string()),
        "{output}"
    );
    assert!(graph.search_chunks_fts("Sanctum", 5).unwrap().is_empty());
    let hits = graph.search_chunks_fts("Westhaven", 5).unwrap();
    assert_eq!(hits.len(), 2);
    assert!(
        hits.iter()
            .any(|h| h.1 == guardian && h.2.contains("Guardian protects Westhaven"))
    );
}

#[tokio::test]
async fn upsert_edge_persists_and_reembeds_both_endpoints() {
    let (graph, _temp, guardian, sanctum, _intruder) = graph_with_edge_contract();
    let (queue, calls) = counting_embedding_queue();
    let tool =
        super::UpsertEdgeTool::new(graph.clone(), queue, None).with_delivery(delivery(&graph));
    let mut context = ToolContext::new();

    let output = tool
        .call(
            &mut context,
            json!({
                "source": guardian.to_string(),
                "target": sanctum.to_string(),
                "edge_type": "protects"
            }),
        )
        .await
        .unwrap();

    assert!(
        output.contains("Guardian -[protects]-> Sanctum"),
        "{output}"
    );
    assert_eq!(graph.get_relationships(guardian).unwrap().len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn upsert_self_edge_reembeds_endpoint_once() {
    let (graph, _temp, guardian, _sanctum, _intruder) = graph_with_edge_contract();
    let (queue, calls) = counting_embedding_queue();
    let tool =
        super::UpsertEdgeTool::new(graph.clone(), queue, None).with_delivery(delivery(&graph));
    let mut context = ToolContext::new();

    tool.call(
        &mut context,
        json!({
            "source": guardian.to_string(),
            "target": guardian.to_string(),
            "edge_type": "knows"
        }),
    )
    .await
    .unwrap();

    assert_eq!(graph.get_relationships(guardian).unwrap().len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn upsert_edge_cancellation_before_persistence_prevents_write() {
    let (graph, _temp, guardian, sanctum, _intruder) = graph_with_edge_contract();
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let tool = super::UpsertEdgeTool::new(graph.clone(), queue, None)
        .with_delivery(delivery(&graph))
        .with_cancellation(cancellation);
    let mut context = ToolContext::new();

    let error = tool
        .call(
            &mut context,
            json!({
                "source": guardian.to_string(),
                "target": sanctum.to_string(),
                "edge_type": "protects"
            }),
        )
        .await
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("No write") && error.to_lowercase().contains("cancel"),
        "{error}"
    );
    assert!(graph.get_relationships(guardian).unwrap().is_empty());
}

#[test]
fn ambiguous_node_diagnostic_groups_every_candidate_by_type() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let candidates = (0..7)
        .map(|index| {
            ObjectMetadata::new(
                if index % 2 == 0 { "npc" } else { "location" }.to_string(),
                "Echo".to_string(),
            )
        })
        .collect::<Vec<_>>();
    for candidate in &candidates {
        graph.add_object(candidate.clone()).unwrap();
    }

    let error = resolve_node(&graph, "Echo").expect_err("name should be ambiguous");
    let message = error.to_string();
    assert!(message.contains("location (3)"));
    assert!(message.contains("npc (4)"));
    assert!(message.contains("complete UUID"));
    for candidate in candidates {
        assert!(
            message.contains(&candidate.id.to_string()),
            "diagnostic omitted {}: {message}",
            candidate.id
        );
    }
}

fn delivery(graph: &KnowledgeGraph) -> crate::MutationDelivery {
    crate::MutationDelivery {
        run: graph.begin_mutation_run(None, true).unwrap(),
        slot: 0,
    }
}
