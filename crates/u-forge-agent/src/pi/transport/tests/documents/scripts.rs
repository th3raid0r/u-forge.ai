use super::*;
use crate::{ScriptMacro, pi::saved::ScriptCost, tests::saved_writes::reported};
use std::sync::atomic::Ordering::SeqCst;
use u_forge_core::{ChatConfig, KnowledgeGraph, SchemaIngestion, queue::CancellationToken};

async fn saved(agent: &Arc<GraphAgent>, code: &str) -> Result<Value> {
    let script = ScriptMacro {
        name: "lookup".into(),
        description: String::new(),
        params: Default::default(),
        code: code.into(),
    };
    let (reply, attempts) =
        reported(agent, &script, agent.graph.begin_mutation_run(None, false)?).await?;
    assert!(attempts.is_empty());
    Ok(value(&reply))
}

fn value(reply: &Value) -> Value {
    let text = reply["value"].as_str().unwrap_or_else(|| panic!("{reply}"));
    serde_json::from_str(text).unwrap_or_else(|_| panic!("{text}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_program_uses_standard_before_admission_and_identifies_interrupted_book() -> Result<()>
{
    let (profile, library, salt, iron) = corpus()?;
    let (_dir, graph) = crate::pi::world()?;
    let (queue, calls) = crate::tests::counting_embedding_queue();
    for source in [&salt, &iron] {
        library
            .index(source, &queue, &CancellationToken::new())
            .await?;
    }
    let code = r#"
        const results = [];
        for (const book of await documents.list()) {
          const document_id = book.source.document_id;
          const words = await documents.fts({document_id,query:'Roll d100 73'});
          const meaning = await documents.semantic({document_id,query:'release water?'});
          results.push({words,meaning});
        }
        return results;"#;
    let offline = Arc::new(GraphAgent::graph_only(graph.clone())?.with_documents(profile.path()));
    let manager = Library::open_in(profile.path())?;
    let coast = manager.create_group("Salt Coast")?;
    manager.move_document(salt.document_id, coast)?;
    let list = saved(&offline, "return await documents.list();").await?;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["source"], json!(iron));
    manager.set_subscription(graph.world_id()?, coast, true)?;
    let before = calls.load(SeqCst);
    let subscribed = saved(&offline, code).await?;
    assert_eq!(subscribed.as_array().unwrap().len(), 2);
    for row in subscribed.as_array().unwrap() {
        assert_eq!(
            row["meaning"]["outcomes"]["standard_semantic"]["status"],
            "unavailable"
        );
        assert_eq!(row["meaning"]["outcomes"]["fts"]["status"], "applied");
    }
    assert_eq!(calls.load(SeqCst), before);
    let agent = Arc::new(
        GraphAgent::new("http://127.0.0.1:1/v1", graph, queue, None, "")?
            .with_documents(profile.path()),
    );
    let result = saved(&agent, code).await?;
    assert_eq!(calls.load(SeqCst), before + 2);
    assert_eq!(result.as_array().unwrap().len(), 2);
    for row in result.as_array().unwrap() {
        let meaning = &row["meaning"];
        let hit = &meaning["hits"][0];
        assert_eq!(meaning["scope"], "documents");
        assert_eq!(meaning["generation_slot_fallback"], false);
        assert_eq!(
            meaning["outcomes"]["standard_semantic"]["status"],
            "applied"
        );
        assert!(meaning["fts"].is_null());
        assert_eq!(meaning["semantic_coverage"][0]["indexed"], 1);
        assert_eq!(hit["query_id"], meaning["query_id"]);
        assert!(hit["semantic_distance"].is_number());
        assert_eq!(hit["passage"], row["words"]["hits"][0]["passage"]);
        assert_eq!(hit["passage"]["regions"][0]["page_no"], 2);
        assert!(hit.get("id").is_none());
    }
    // The GM selects the passage, not the entire macro transcript. Submit
    // a new worldbuilding question only after retrieval has finished.
    let chosen = result
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["meaning"]["document_id"] == json!(salt.document_id))
        .unwrap();
    let passage = &chosen["meaning"]["hits"][0]["passage"];
    let question = format!("Using Salt p.2, how might the harbor change? Evidence: {passage}");
    let answer = delta(json!({"content":"Done."}), json!("stop"));
    let exchange = exchange_on(
        agent.graph.clone(),
        AgentParams {
            assistant_mode: AssistantMode::Tool,
            ..Default::default()
        },
        &question,
        &[answer],
        |agent| agent.with_documents(profile.path()),
    )
    .await?;
    let messages = exchange.requests[0]["messages"].as_array().unwrap();
    assert_eq!(messages.last().unwrap()["content"], question);
    assert!(question.contains("Open the floodgate") && question.contains(&salt.revision));
    assert!(!exchange.requests[0].to_string().contains("Seal the vault"));
    assert_eq!(calls.load(SeqCst), before + 2);
    let docs = saved(&agent, "return help('example.pdf');").await?;
    let example = docs["example"].as_str().unwrap();
    // A Pi execution-limit stop discards the return value. In a composition
    // with 125 preceding reads, reserve the one remaining search explicitly.
    let partial = saved(
        &agent,
        &format!(
            "for(let i=0;i<125;i++) await graph.read({{op:'stats'}}); {}",
            example.replace("remaining = 126", "remaining = 1")
        ),
    )
    .await?;
    assert_eq!(partial["hits"].as_array().unwrap().len(), 1);
    assert_eq!(partial["incomplete"].as_array().unwrap().len(), 1);
    assert_eq!(
        partial["hits"][0]["source"],
        result[0]["words"]["editions"][0]["source"]
    );
    assert_eq!(
        partial["incomplete"][0]["source"],
        result[1]["words"]["editions"][0]["source"]
    );
    assert_eq!(partial["incomplete"][0]["error"], "not searched");
    // A refused second per-book call is catchable. Exercise the same example
    // against a real unknown document rather than replacing host results.
    let failed = saved(&agent, &format!(r#"
        const fts = documents.fts;
        let n = 0;
        documents.fts = args => fts(++n === 2 ? {{...args, document_id:'00000000-0000-0000-0000-000000000000'}} : args);
        {example}
    "#)).await?;
    assert_eq!(failed["hits"], partial["hits"]);
    assert_eq!(
        failed["incomplete"][0]["source"],
        partial["incomplete"][0]["source"]
    );
    assert!(failed["incomplete"][0]["error"].is_string());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn native_document_continuations_discover_editions_then_passages() -> Result<()> {
    let (profile, _, salt, iron) = corpus()?;
    let search = |id, source: &Source, query: &str| {
        let code = format!(
            "return await documents.fts({{document_id:'{}',query:'{query}'}});",
            source.document_id
        );
        step(id, "codemode", json!({"action":"execute","code":code}))
    };
    let responses = [
        step("graph", "search_fts", json!({"query":"Coral"})),
        search("salt", &salt, "nope"),
        search("iron", &iron, "nope"),
        search("passage", &iron, "vault"),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    let exchange = configured_exchange(AssistantMode::Hybrid, &responses, |agent| {
        agent.with_documents(profile.path())
    })
    .await?;
    assert_eq!(exchange.outcome.unwrap().as_deref(), Some("Done."));
    assert!(
        results(&exchange.requests[1])
            .next()
            .unwrap()
            .contains("Guardian")
    );
    let reply = results(&exchange.requests[4]).last().unwrap();
    let page = value(&serde_json::from_str(reply)?);
    assert_eq!(page["hits"][0]["passage"]["source"], json!(iron));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn assistant_program_requires_scope_and_uses_the_library_queue() -> Result<()> {
    let (profile, library, salt, _) = corpus()?;
    let (queue, calls) = crate::tests::counting_embedding_queue();
    let (hq, high_calls) = crate::tests::counting_embedding_queue();
    library
        .index_for_meaning(&salt, &queue, Some(&hq), &CancellationToken::new())
        .await?;
    let before = calls.load(SeqCst);
    let high_before = high_calls.load(SeqCst);
    let code = format!(
        r#"
        let error;
        try {{ await documents.fts({{query:'73'}}); }} catch (e) {{ error = String(e); }}
        const result = await documents.hybrid({{document_id:'{}',query:'release water?',alpha:1,rerank:false}});
        return {{error, result}};"#,
        salt.document_id
    );
    let responses = [
        delta(
            json!({"tool_calls":[call(0, "codemode", json!({"action":"execute","code":code}))]}),
            json!("tool_calls"),
        ),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    for (index, mode) in [AssistantMode::Hybrid, AssistantMode::Code]
        .into_iter()
        .enumerate()
    {
        let exchange = configured_exchange(mode, &responses, |agent| {
            let mut agent = agent.with_documents(profile.path());
            agent.set_document_queues(Some(queue.clone()), Some(hq.clone()));
            agent
        })
        .await?;
        let reply: Value = serde_json::from_str(results(&exchange.requests[1]).next().unwrap())?;
        assert_eq!(reply["refused"], json!([1]), "{reply}");
        let data = value(&reply);
        assert!(data["error"].is_string());
        let result = &data["result"];
        assert_eq!(result["generation_slot_fallback"], false);
        assert_eq!(result["outcomes"]["standard_semantic"]["status"], "applied");
        assert_eq!(result["outcomes"]["fts"]["status"], "intentionally_skipped");
        assert!(result["hits"][0]["semantic_distance"].is_number());
        assert_eq!(result["hits"][0]["passage"]["source"], json!(salt));
        assert_eq!(calls.load(SeqCst), before + index + 1);
        assert_eq!(high_calls.load(SeqCst), high_before + index + 1);
        assert_eq!(
            result["outcomes"]["high_quality_semantic"]["status"],
            "applied"
        );
        assert_eq!(
            result["outcomes"]["reranking"]["status"],
            "intentionally_skipped"
        );
    }
    Ok(())
}

fn customs_book(library: &mut Library, csv: &[u8]) -> Result<Source> {
    let token = CancelToken::new();
    let format = u_forge_documents::Format::from_path(std::path::Path::new("Customs.csv")).unwrap();
    let customs = library.stage_with_cancellation(
        None,
        u_forge_documents::UNGROUPED,
        "Customs",
        format,
        csv,
        &token,
    )?;
    let edition = library
        .editions()?
        .into_iter()
        .find(|e| e.source == customs)
        .unwrap();
    let import = edition.convert(csv.to_vec(), &mut None, &token, None)?;
    assert!(library.publish(&import, &token)?.is_complete());
    Ok(customs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn pdf_example_reports_truncated_selection_even_when_words_are_exhausted() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let customs = customs_book(
        &mut library,
        b"Roll d100,Tide,Customs delay\n73,Ebb,Inspect the bilge\n73,Flood,Wait for the pilot\n",
    )?;
    let (_dir, graph) = crate::pi::world()?;
    let mut agent = GraphAgent::graph_only(graph)?.with_documents(profile.path());
    agent.set_search_config(u_forge_core::search::HybridSearchConfig {
        limit: 1,
        ..Default::default()
    });
    let agent = Arc::new(agent);
    let words = saved(
        &agent,
        &format!(
            "return await documents.fts({{document_id:'{}',query:'Roll d100 73'}});",
            customs.document_id
        ),
    )
    .await?;
    assert_eq!(words["fts"]["count"], 2);
    assert_eq!(words["fts"]["end"], "exhausted");
    assert_eq!(words["selected"]["end"], "truncated");

    let docs = saved(&agent, "return help('example.pdf');").await?;
    let report = saved(&agent, docs["example"].as_str().unwrap()).await?;
    assert_eq!(report["hits"].as_array().unwrap().len(), 1);
    assert_eq!(
        report["hits"][0]["text"],
        words["hits"][0]["passage"]["text"]
    );
    assert_eq!(
        report["incomplete"],
        json!([{"title":"Customs","source":customs}])
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn pdf_example_retains_zero_page_hit_but_reports_incomplete_coverage() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let source = book(&mut library, "Salt", "Open the floodgate", 0)?;
    let editions = library.editions()?;
    let coverage = editions[0].coverage.as_ref().unwrap();
    assert!(!coverage.is_complete());
    assert_eq!(coverage.passage_count, 1);
    assert!(coverage.issues.is_empty());
    let csv = b"Roll d100,Customs delay\n73,Inspect the bilge\n74,Wave through\n";
    let customs = customs_book(&mut library, csv)?;
    let (_dir, graph) = crate::pi::world()?;
    let agent = Arc::new(GraphAgent::graph_only(graph)?.with_documents(profile.path()));
    let docs = saved(&agent, "return help('example.pdf');").await?;
    let report = saved(&agent, docs["example"].as_str().unwrap()).await?;
    let hits = report["hits"].as_array().unwrap();
    assert!(hits.iter().any(|h| h["source"] == json!(source)));
    let hit = hits.iter().find(|h| h["source"] == json!(customs)).unwrap();
    assert_eq!(hit["location"]["record"], 2);
    assert_eq!(hit["pages"], json!([]));
    assert_eq!(
        report["incomplete"],
        json!([{"title":"Salt","source":source}])
    );
    Ok(())
}

fn stock() -> Result<(tempfile::TempDir, Arc<KnowledgeGraph>)> {
    let dir = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let schema = SchemaIngestion::load_import_directory(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../defaults/example_data/asterion/ontology"),
    )?;
    let preview = graph.preview_imported_schemas(schema)?;
    graph.activate_schemas(&preview, &CancellationToken::new())?;
    Ok((dir, graph))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stock_wire_exposure_and_lookup_costs() -> Result<()> {
    use AssistantMode::{Code, Hybrid, Tool};
    use u_forge_core::lemonade::ASSISTANT_MIN_CONTEXT;
    let plugin = crate::pi::code_plugin().is_ok();
    let (profile, ..) = corpus()?;
    let (_dir, graph) = stock()?;
    let offline = Arc::new(GraphAgent::graph_only(graph.clone())?.with_documents(profile.path()));
    let example = if plugin {
        saved(&offline, "return help('example.pdf');").await?["example"]
            .as_str()
            .unwrap()
            .to_string()
    } else {
        String::new()
    };
    for mode in [Tool, Hybrid, Code] {
        if mode == Code && !plugin {
            continue;
        }
        let native = plugin && mode != Tool;
        let limit = crate::budget::stock_first_turn_limit(if native { mode } else { Tool });
        for bound in [false, true] {
            let cost = ScriptCost::default();
            let tool = if native {
                let code = if bound {
                    example.as_str()
                } else {
                    "return await graph.read({op:'stats'});"
                };
                call(0, "codemode", json!({"action":"execute","code":code}))
            } else if bound {
                call(0, "search_documents", json!({"query":"Roll d100 73"}))
            } else {
                call(0, "search_fts", json!({"query":"Roll d100 73"}))
            };
            let responses = [
                delta(json!({"tool_calls":[tool]}), json!("tool_calls")),
                delta(json!({"content":"Done."}), json!("stop")),
            ];
            let mut params = AgentParams {
                assistant_mode: mode,
                system_prompt: Some(ChatConfig::default().system_prompt),
                max_tokens: Some(ASSISTANT_MIN_CONTEXT as u64),
                ..Default::default()
            };
            params.budget.context_tokens = ASSISTANT_MIN_CONTEXT;
            let exchange = exchange_on(
                graph.clone(),
                params,
                "Compare roll 73 in both PDFs.",
                &responses,
                |mut agent| {
                    agent.script_cost = Some(cost.clone());
                    if bound {
                        agent.with_documents(profile.path())
                    } else {
                        agent
                    }
                },
            )
            .await?;
            assert_eq!(exchange.outcome.unwrap().as_deref(), Some("Done."));
            let initial = &exchange.requests[0];
            let system = initial["messages"][0]["content"].as_str().unwrap();
            assert_eq!(system.contains("help('pdf')"), native && bound);
            assert!(!system.contains("Open the floodgate"));
            let tools = initial["tools"].as_array().unwrap();
            let names = tools
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(names.contains(&"list_documents"), bound && !native);
            assert_eq!(names.contains(&"search_documents"), bound && !native);
            assert_eq!(names.contains(&"codemode"), native);
            assert_eq!(names.contains(&"search_fts"), mode != Code);
            let tokens = crate::budget::count_tokens(system)
                + estimate_tool_definitions(
                    &tools.iter().map(Value::to_string).collect::<Vec<_>>(),
                )
                .tokens;
            let text = results(&exchange.requests[1]).next().unwrap();
            let (starts, payload) = if native {
                (cost.starts.load(SeqCst), cost.payload_bytes.load(SeqCst))
            } else {
                (1, text.len())
            };
            println!(
                "{mode:?} plugin={plugin} bound={bound}: stock={tokens}, limit={limit}, starts={starts}, payload_bytes={payload}, visible_bytes={}, visible_tokens={}, args_bytes={}",
                text.len(),
                crate::budget::count_tokens(text),
                tool["function"]["arguments"].as_str().unwrap().len()
            );
            assert!(
                tokens <= limit,
                "{mode:?} plugin={plugin} bound={bound}: stock={tokens} exceeds limit={limit}"
            );
            if bound {
                // Exercise the actual request fitter at a narrow loaded window as well
                // as accounting against the full (uncompacted) stock preamble above.
                let mut narrow = AgentParams {
                    assistant_mode: mode,
                    system_prompt: Some(ChatConfig::default().system_prompt),
                    max_tokens: Some(4096),
                    ..Default::default()
                };
                narrow.budget.context_tokens = 4096;
                let list = if native {
                    call(
                        0,
                        "codemode",
                        json!({"action":"execute","code":"return await documents.list();"}),
                    )
                } else {
                    call(0, "list_documents", json!({}))
                };
                let responses = [
                    delta(json!({"tool_calls":[list]}), json!("tool_calls")),
                    responses[1].clone(),
                ];
                let small = exchange_on(graph.clone(), narrow, "List PDFs.", &responses, |a| {
                    a.with_documents(profile.path())
                })
                .await?;
                assert_eq!(small.outcome.unwrap().as_deref(), Some("Done."));
                let titles = results(&small.requests[1]).next().unwrap();
                assert!(
                    titles.contains("Salt") && titles.contains("Iron"),
                    "{titles}"
                );
                assert!(
                    text.contains("Open the floodgate") && text.contains("Seal the vault"),
                    "{text}"
                );
                if native {
                    assert_eq!(starts, 4);
                    let summary = value(&serde_json::from_str(text)?);
                    assert_eq!(summary["incomplete"], json!([]));
                    assert_eq!(summary["hits"].as_array().unwrap().len(), 2);
                }
            }
        }
    }
    Ok(())
}
