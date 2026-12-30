use super::*;
use u_forge_core::{HybridSearchConfig, KnowledgeGraph, ObjectBuilder, search::SearchCaller};

const QUESTION: &str = "Why is the Grey Gull still tied up?";
const REGISTER: &str = "The Grey Gull is still tied up at Berth Six. Ask the harbor master why before selling tickets.";
const NOTE: &str = "The baron owes the ferrymen three months’ pay. They refuse to sail.";

fn params() -> AgentParams {
    AgentParams {
        assistant_mode: AssistantMode::Chat,
        max_tokens: Some(96),
        temperature: Some(0.25),
        seed: Some(77),
        ..Default::default()
    }
}

#[tokio::test]
async fn best_match_and_first_pi_request_share_order_chunks_and_coverage() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let register =
        ObjectBuilder::location("Harbor register [Berth Six]".into()).add_to_graph(&graph)?;
    let crew = ObjectBuilder::location("Crew quarters".into()).add_to_graph(&graph)?;
    graph.add_text_chunk(register, REGISTER.into(), ChunkType::UserNote)?;
    let note = graph.add_text_chunk(crew, NOTE.into(), ChunkType::UserNote)?[0];
    let (queue, calls) = crate::tests::counting_embedding_queue();
    graph.upsert_chunk_embedding(queue.embedding_space().unwrap(), note, &[1.; 768])?;
    let config = HybridSearchConfig {
        alpha: 0.6,
        fts_limit: 9,
        semantic_limit: 5,
        hq_semantic_boost: 1.75,
        rerank: true,
        limit: 2,
    };
    let expected = config
        .best_match(None, None, None)
        .run(
            &graph,
            &queue,
            None,
            QUESTION,
            Default::default(),
            SearchCaller::User,
        )
        .await?
        .into_chat_context(graph.world_id()?)?;
    assert_eq!(
        expected
            .excerpts
            .iter()
            .map(|e| (e.id, e.signal.as_str()))
            .collect::<Vec<_>>(),
        [(crew, "Meaning"), (register, "Words")]
    );
    let response = delta(json!({"content":"A pay dispute."}), json!("stop"));
    let exchange = exchange_on(graph, params(), QUESTION, &[response], |mut agent| {
        agent.set_graph_queues(Some(queue), None);
        agent.set_search_config(config);
        agent
    })
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(exchange.outcome.unwrap().as_deref(), Some("A pay dispute."));
    assert_eq!(exchange.events[0], ChatEvent::ContextUsed(expected.clone()));
    let wire = &exchange.requests[0];
    assert_eq!(wire["temperature"], 0.25);
    assert_eq!(wire["seed"], 77);
    assert_eq!(wire["max_tokens"], 96);
    assert!(wire.get("tools").is_none() && wire.get("tool_choice").is_none());
    let messages = wire["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1], json!({"role":"user", "content":QUESTION}));
    let system = messages[0]["content"].as_str().unwrap();
    assert!(!system.contains("Tool-use") && !system.contains("codemode"));
    assert!(system.contains(&expected.coverage));
    assert!(system.find(NOTE).unwrap() < system.find(REGISTER).unwrap());
    let labels = ["Crew quarters", r"Harbor register \[Berth Six\]"];
    for (item, label) in expected.excerpts.iter().zip(labels) {
        let excerpt = format!(
            "[{label}](cite:{}) ({}) [id: {}] · chunk {} · {}\n{}",
            item.handle, item.object_type, item.id, item.chunk, item.signal, item.text
        );
        assert!(system.contains(&excerpt), "{system}");
    }
    Ok(())
}

#[tokio::test]
async fn tight_wire_keeps_the_question_and_tracks_only_supplied_excerpts() -> Result<()> {
    let (graph, _dir, guardian, ..) = crate::tests::graph_with_edge_contract();
    graph.add_text_chunk(guardian, REGISTER.into(), ChunkType::UserNote)?;
    graph.add_text_chunk(
        guardian,
        format!(
            "{} {}",
            REGISTER,
            "Cargo tally: salt, oak, linen. ".repeat(100)
        ),
        ChunkType::UserNote,
    )?;
    let mut settings = params();
    settings.budget.context_tokens = 512;
    let response = delta(json!({"content":"At Berth Six."}), json!("stop"));
    let exchange = exchange_on(
        graph.clone(),
        settings.clone(),
        QUESTION,
        &[response],
        |agent| agent,
    )
    .await?;
    exchange.outcome.unwrap();
    let ChatEvent::ContextUsed(context) = &exchange.events[0] else {
        panic!("missing fitted context")
    };
    assert_eq!(context.excerpts.len(), 1);
    assert_eq!(context.omitted, 1);
    let wire = &exchange.requests[0];
    assert_eq!(wire["messages"][1]["content"], QUESTION);
    assert_eq!(wire["max_tokens"], 96);
    let system = wire["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains(REGISTER) && !system.contains("Cargo tally"));
    assert!(system.contains("omitted for context"));
    settings.budget.context_tokens = 100;
    let exchange = exchange_on(graph, settings, QUESTION, &[], |agent| agent).await?;
    assert!(
        matches!(exchange.outcome, Err(ChatRunError::ContextOverflow {reason, diagnostics}) if reason.contains("Best Match found") && diagnostics.model_calls == 0)
    );
    assert!(exchange.events.is_empty());
    Ok(())
}

#[tokio::test]
async fn unsolicited_edits_never_reach_pi_or_the_graph() -> Result<()> {
    let (graph, _dir, guardian, ..) = crate::tests::graph_with_edge_contract();
    graph.add_text_chunk(guardian, NOTE.into(), ChunkType::UserNote)?;
    let edit = call(
        0,
        "upsert_node",
        json!({"node_id":guardian, "name":"Paid crew", "object_type":"character"}),
    );
    let response = delta(json!({"tool_calls":[edit]}), json!("tool_calls"));
    let exchange = exchange_on(
        graph.clone(),
        params(),
        "Mark them paid",
        &[response],
        |agent| agent,
    )
    .await?;
    assert!(exchange.outcome.is_err());
    assert!(exchange.attempts.is_empty());
    assert!(!exchange.events.iter().any(|e| matches!(
        e,
        ChatEvent::ToolCallStart { .. } | ChatEvent::ToolResult { .. }
    )));
    assert_eq!(graph.get_object(guardian)?.unwrap().name, "Guardian");
    assert!(
        graph
            .get_text_chunks(guardian)?
            .iter()
            .any(|c| c.content == NOTE)
    );
    Ok(())
}

#[tokio::test]
async fn capped_words_match_is_not_reported_as_absent_to_gm_or_model() -> Result<()> {
    let (graph, _dir, guardian, ..) = crate::tests::graph_with_edge_contract();
    graph.add_text_chunk(guardian, REGISTER.into(), ChunkType::UserNote)?;
    let response = delta(json!({"content":"I need the register."}), json!("stop"));
    let exchange = exchange_on(graph, params(), QUESTION, &[response], |mut agent| {
        agent.set_search_config(HybridSearchConfig {
            alpha: 0.,
            fts_limit: 0,
            ..Default::default()
        });
        agent
    })
    .await?;
    exchange.outcome.unwrap();
    let ChatEvent::ContextUsed(context) = &exchange.events[0] else {
        panic!("missing search coverage")
    };
    assert!(context.excerpts.is_empty());
    let system = exchange.requests[0]["messages"][0]["content"]
        .as_str()
        .unwrap();
    assert!(system.contains(&context.coverage));
    assert!(context.coverage.contains("Words: 0 (truncated)"));
    assert!(!system.contains("No matches"), "{system}");
    assert!(context.coverage.contains("No records returned"));
    Ok(())
}

#[tokio::test]
async fn saved_all_meaning_falls_back_and_successful_empty_search_still_answers() -> Result<()> {
    let (graph, _dir, guardian, ..) = crate::tests::graph_with_edge_contract();
    graph.add_text_chunk(guardian, REGISTER.into(), ChunkType::UserNote)?;
    for (prompt, expected) in [(QUESTION, REGISTER), ("Mistletoe", "No matches")] {
        let response = delta(json!({"content":"Done."}), json!("stop"));
        let exchange = exchange_on(graph.clone(), params(), prompt, &[response], |mut agent| {
            agent.set_search_config(HybridSearchConfig {
                alpha: 1.,
                ..Default::default()
            });
            agent
        })
        .await?;
        exchange.outcome.unwrap();
        let system = exchange.requests[0]["messages"][0]["content"]
            .as_str()
            .unwrap();
        assert!(
            system.contains("Meaning unavailable") && system.contains(expected),
            "{system}"
        );
    }
    Ok(())
}
