use super::*;
use u_forge_documents::{
    Bounds, CancelToken, Header, Import, Library, Passage, Region, Retrieval, Source, TableRow,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod scripts;

fn book(library: &mut Library, title: &str, action: &str, pages: usize) -> Result<Source> {
    let source = library.stage(title, title.as_bytes())?;
    let table = TableRow {
        row: 23,
        cells: vec!["73".into(), action.into()],
        header: Header::RepeatedFirstRow(vec!["Roll d100".into(), "Harbor consequence".into()]),
    };
    library.publish(
        &Import {
            conversion: None,
            format: u_forge_documents::Format::PDF,
            source: source.clone(),
            pages_done: pages,
            pages_selected: pages,
            issues: vec![],
            passages: vec![Passage {
                source: source.clone(),
                item_ref: "#/tables/1".into(),
                location: None,
                regions: vec![Region {
                    page_no: 2,
                    bbox: Bounds {
                        l: 1.,
                        t: 2.,
                        r: 3.,
                        b: 4.,
                        coord_origin: "TOPLEFT".into(),
                    },
                    charspan: [0, 0],
                }],
                headings: vec!["Harbor".into()],
                text: table.cells.join(" | "),
                table: Some(table),
            }],
        },
        &CancelToken::new(),
    )?;
    Ok(source)
}

fn corpus() -> Result<(tempfile::TempDir, Retrieval, Source, Source)> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let salt = book(&mut library, "Salt", "Open the floodgate", 2)?;
    let iron = book(&mut library, "Iron", "Seal the vault", 2)?;
    Ok((profile, library.into(), salt, iron))
}

fn step(id: &str, name: &str, args: Value) -> String {
    let mut tool = call(0, name, args);
    tool["id"] = json!(id);
    delta(json!({"tool_calls":[tool]}), json!("tool_calls"))
}

#[tokio::test]
async fn direct_document_tools_use_the_graphs_subscriptions() -> Result<()> {
    let (profile, _, salt, iron) = corpus()?;
    let library = Library::open_in(profile.path())?;
    let coast = library.create_group("Salt Coast")?;
    library.move_document(salt.document_id, coast)?;
    let responses = [
        step("list", "list_documents", json!({})),
        step(
            "all",
            "search_documents",
            json!({"query":"73","mode":"semantic"}),
        ),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
        agent.with_documents(profile.path())
    })
    .await?;
    let list: Value = serde_json::from_str(results(&exchange.requests[1]).last().unwrap())?;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["source"], json!(iron));
    let page: Value = serde_json::from_str(results(&exchange.requests[2]).last().unwrap())?;
    assert_eq!(page["hits"].as_array().unwrap().len(), 1);
    assert_eq!(page["hits"][0]["passage"]["source"], json!(iron));
    Ok(())
}

#[tokio::test]
async fn scoped_misses_discover_each_returned_edition_before_answering() -> Result<()> {
    let (profile, _, salt, iron) = corpus()?;
    let miss = |id, source: &Source| {
        step(
            id,
            "search_documents",
            json!({"document_id":source.document_id,"query":"nope"}),
        )
    };
    let responses = [
        miss("salt", &salt),
        miss("iron", &iron),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
        agent.with_documents(profile.path())
    })
    .await?;
    assert_eq!(exchange.outcome.unwrap().as_deref(), Some("Done."));
    for (request, source) in exchange.requests[1..].iter().zip([salt, iron]) {
        let page: Value = serde_json::from_str(results(request).last().unwrap())?;
        assert_eq!(page["hits"], json!([]));
        assert_eq!(page["editions"].as_array().unwrap().len(), 1);
        assert_eq!(page["editions"][0]["source"], json!(source));
    }
    Ok(())
}

#[tokio::test]
async fn known_editions_and_query_variations_do_not_renew_progress() -> Result<()> {
    let (profile, _, salt, _) = corpus()?;
    let list = step("list", "list_documents", json!({}));
    let miss = step("all", "search_documents", json!({"query":"nope"}));
    let scoped = step(
        "scoped",
        "search_documents",
        json!({"query":"absent","document_id":salt.document_id,"limit":1}),
    );
    for responses in [
        vec![list.clone(), scoped.clone()],
        vec![miss.clone(), list.clone()],
        vec![miss, scoped],
        // The first passage is new despite the list. Rewording the
        // search for that same passage must stop on the third call.
        vec![
            list,
            step("hit", "search_documents", json!({"query":"floodgate"})),
            step("again", "search_documents", json!({"query":"open"})),
        ],
    ] {
        let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
            agent.with_documents(profile.path())
        })
        .await?;
        let Err(ChatRunError::RepeatStop { diagnostics, .. }) = exchange.outcome else {
            panic!("expected a repeat stop for {responses:?}");
        };
        assert_eq!(diagnostics.model_calls, responses.len());
    }
    Ok(())
}

#[tokio::test]
async fn ordinary_best_match_uses_saved_pools_and_only_accepts_hybrid_overrides() -> Result<()> {
    let (profile, library, salt, iron) = corpus()?;
    let (standard, _) = crate::tests::counting_embedding_queue();
    let (hq, _) = crate::tests::counting_embedding_queue();
    for book in [&salt, &iron] {
        library
            .index_for_meaning(
                book,
                &standard,
                Some(&hq),
                &u_forge_core::queue::CancellationToken::new(),
            )
            .await?;
    }
    let calls = [
        call(0, "search_documents", json!({"query":"73","mode":"hybrid"})),
        call(
            1,
            "search_documents",
            json!({"query":"73","mode":"hybrid","alpha":1,"rerank":false,"limit":2}),
        ),
        call(
            2,
            "search_documents",
            json!({"query":"73","mode":"semantic","alpha":1}),
        ),
        call(3, "search_documents", json!({"query":"73","rerank":true})),
    ];
    let responses = [
        delta(json!({"tool_calls":calls}), json!("tool_calls")),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
        let mut agent = agent.with_documents(profile.path());
        agent.set_document_queues(Some(standard), Some(hq));
        agent.set_search_config(u_forge_core::search::HybridSearchConfig {
            limit: 1,
            fts_limit: 4,
            semantic_limit: 5,
            alpha: 0.5,
            rerank: true,
            ..Default::default()
        });
        agent
    })
    .await?;
    let mut replies = results(&exchange.requests[1]);
    for (count, status) in [(1, "unavailable"), (2, "intentionally_skipped")] {
        let result: Value = serde_json::from_str(replies.next().unwrap())?;
        assert_eq!(result["requested"], "hybrid");
        assert_eq!(result["hits"].as_array().unwrap().len(), count);
        assert_eq!(result["standard_semantic"]["limit"], 5);
        assert_eq!(result["high_quality_semantic"]["count"], 2);
        assert_eq!(result["outcomes"]["reranking"]["status"], status);
        assert_eq!(result["fts"].is_null(), count == 2);
        assert!(result["hits"][0]["hq_semantic_distance"].is_number());
        assert!(result["hits"][0].get("query_id").is_none() && result.get("query_id").is_none());
    }
    for _ in 0..2 {
        assert!(replies.next().unwrap().contains("require hybrid mode"));
    }
    Ok(())
}

#[tokio::test]
async fn search_one_or_all_preserves_evidence_and_actual_outcomes() -> Result<()> {
    let (profile, _, salt, iron) = corpus()?;
    let search = |i, args| call(i, "search_documents", args);
    let query = "Roll d100 73";
    let calls = [
        search(0, json!({"query":query})),
        search(
            1,
            json!({"query":query,"document_id":salt.document_id,"mode":"semantic"}),
        ),
        search(2, json!({"query":"nope"})),
        search(3, json!({"query":"!!!"})),
        search(4, json!({"query":query,"document_id":"Salt"})),
        search(5, json!({"query":query,"document_id":null})),
    ];
    let responses = [
        delta(json!({"tool_calls":calls}), json!("tool_calls")),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
        agent.with_documents(profile.path())
    })
    .await?;
    assert!(exchange.outcome.is_ok());
    assert!(exchange.attempts.is_empty());
    let mut replies = results(&exchange.requests[1]);
    let all: Value = serde_json::from_str(replies.next().unwrap())?;
    assert_eq!(all["scope"], "documents");
    assert_eq!(all["outcomes"]["fts"]["status"], "applied");
    assert_eq!(all["fts"]["count"], 2);
    for (source, action) in [(&salt, "Open the floodgate"), (&iron, "Seal the vault")] {
        let hit = all["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hit| hit["passage"]["source"] == json!(source))
            .unwrap();
        assert!(hit.get("id").is_none());
        let passage = &hit["passage"];
        assert_eq!(passage["item_ref"], "#/tables/1");
        assert_eq!(passage["regions"][0]["page_no"], 2);
        assert_eq!(passage["table"]["row"], 23);
        assert_eq!(passage["table"]["cells"], json!(["73", action]));
        assert_eq!(
            passage["table"]["header"]["repeated_first_row"][1],
            "Harbor consequence"
        );
    }
    let scoped: Value = serde_json::from_str(replies.next().unwrap())?;
    assert_eq!(scoped["requested"], "semantic");
    assert_eq!(scoped["generation_slot_fallback"], false);
    assert_eq!(
        scoped["outcomes"]["standard_semantic"]["status"],
        "unavailable"
    );
    assert_eq!(scoped["outcomes"]["fts"]["status"], "applied");
    assert_eq!(scoped["fts"]["count"], 1);
    assert_eq!(scoped["hits"][0]["passage"]["source"], json!(salt));
    let empty: Value = serde_json::from_str(replies.next().unwrap())?;
    assert_eq!(empty["fts"]["count"], 0);
    assert_eq!(empty["outcomes"]["fts"]["status"], "applied");
    assert!(replies.next().unwrap().contains("no searchable words"));
    assert!(replies.next().unwrap().contains("UUID"));
    assert!(replies.next().unwrap().contains("document_id"));
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn failed_words_query_is_not_an_empty_window() -> Result<()> {
    let (profile, ..) = corpus()?;
    rusqlite::Connection::open(profile.path().join("documents/library.db"))?
        .execute_batch("DROP TABLE words")?;
    let responses = [
        delta(
            json!({"tool_calls":[call(0,"search_documents",json!({"query":"73"}))]}),
            json!("tool_calls"),
        ),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
        agent.with_documents(profile.path())
    })
    .await?;
    let failed: Value = serde_json::from_str(results(&exchange.requests[1]).next().unwrap())?;
    assert_eq!(failed["outcomes"]["fts"]["status"], "failed");
    assert!(failed["fts"].is_null());
    Ok(())
}

fn results(request: &Value) -> impl Iterator<Item = &str> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
}

#[tokio::test]
async fn graph_turn_does_not_open_storage_and_empty_library_can_be_listed() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let answer = delta(json!({"content":"Done."}), json!("stop"));
    for (name, args) in [
        ("search_fts", json!({"query":"Coral"})),
        ("list_documents", json!({})),
    ] {
        let responses = [
            delta(
                json!({"tool_calls":[call(0, name, args)]}),
                json!("tool_calls"),
            ),
            answer.clone(),
        ];
        let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
            agent.with_documents(profile.path())
        })
        .await?;
        let text = results(&exchange.requests[1]).next().unwrap();
        if name == "search_fts" {
            assert!(text.contains("Guardian"));
            assert!(!profile.path().join("documents").exists());
        } else {
            assert_eq!(text, "[]");
        }
    }
    Ok(())
}

#[tokio::test]
async fn list_documents_is_on_demand_and_distinguishes_replacements() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let salt = library.stage("Salt", b"private source bytes")?;
    let pending = library.stage_replacement(salt.document_id, "Salt", b"new source bytes")?;
    drop(library);
    let calls = [
        call(0, "list_documents", json!({})),
        call(1, "list_documents", json!({"extra":true})),
    ];
    let responses = [
        delta(json!({"tool_calls":calls}), json!("tool_calls")),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
        agent.with_documents(profile.path())
    })
    .await?;
    assert_eq!(exchange.outcome.unwrap().as_deref(), Some("Done."));
    assert!(exchange.attempts.is_empty());
    let initial = exchange.requests[0].to_string();
    assert!(initial.contains("list_documents"));
    assert!(!initial.contains("Salt") && !initial.contains(&salt.revision));
    let mut replies = results(&exchange.requests[1]);
    let editions: Value = serde_json::from_str(replies.next().unwrap())?;
    assert_eq!(editions[0]["source"], json!(salt));
    assert_eq!(editions[0]["current"], true);
    assert_eq!(editions[1]["source"], json!(pending));
    assert_eq!(editions[1]["current"], false);
    assert!(replies.next().unwrap().contains("extra"));
    assert!(!exchange.requests[1].to_string().contains("source bytes"));
    Ok(())
}
