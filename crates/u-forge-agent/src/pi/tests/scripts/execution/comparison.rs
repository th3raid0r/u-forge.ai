//! `RUST_TEST_NOCAPTURE=1 make test-pi-code-mode V=1` prints this offline comparison.
use super::*;
use std::time::Instant;

// A manifest of site-specific supply requirements gives the readable program
// real data to work with. No padding, unrolled reads or intermediate records.
fn readable(manifest: &[Value]) -> String {
    let sites = serde_json::to_string_pretty(manifest).unwrap();
    format!(
        r#"const sites = {sites};
let count = 0;
const examples = [];
for (const site of sites) {{
    const record = await graph.node(site.id);
    const stock = record.properties.stock;
    if (site.requires.every(item => stock[item.supply] >= item.minimum)) {{
        count++;
        if (examples.length < 2) examples.push(record.id);
    }}
}}
return {{count, examples}};"#
    )
}

fn summary(content: &str) -> Value {
    let reply: Value = serde_json::from_str(content).unwrap();
    assert_eq!(reply["refused"], json!([]), "{reply}");
    let part: Value =
        serde_json::from_str(reply["value"].as_str().expect("script result")).unwrap();
    assert_eq!(part.as_object().unwrap().len(), 2);
    assert_eq!(part["examples"].as_array().unwrap().len(), 2);
    part
}

async fn respond(socket: &mut TcpStream, message: &Value, finish: &str) {
    let stream =
        delta(message.clone(), Value::Null) + &delta(json!({}), json!(finish)) + "data: [DONE]\n\n";
    reply(socket, "text/event-stream", &stream, 0).await;
}

async fn assistant(
    graph: &Arc<KnowledgeGraph>,
    prompt: &str,
    label: &str,
    scripts: &[String],
    saved: Option<ScriptMacro>,
) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut agent = script_agent(&url, graph.clone());
    if let Some(saved) = saved {
        Arc::make_mut(&mut agent).set_macros([saved].into());
    }
    let runtime = Arc::new(LemonadeRuntime::from_connection(
        agent.connection.clone().unwrap(),
    ));
    let request = AgentRunRequest {
        model_id: "model".into(),
        prompt: prompt.into(),
        history: vec![],
        reasoning: ReasoningPolicy::Default,
        params: AgentParams {
            assistant_mode: AssistantMode::Code,
            ..Default::default()
        },
        context: ChatRunContext {
            profile: Some((runtime, profile())),
            cancellation: Default::default(),
        },
    };
    let binding = graph.begin_mutation_run(None, false).unwrap();
    let (mut inputs, mut outputs) = (Vec::new(), Vec::new());
    let start = Instant::now();
    let mut run = agent.start_bound(request, None, binding);
    let mut parts = Vec::new();
    for (round, code) in scripts.iter().enumerate() {
        health(&listener, WARM).await;
        let (mut socket, body) = receive(&listener, "/v1/chat/completions").await;
        inputs.push(body);
        let mut tool = call(0, "codemode", json!({"action":"execute","code":code}));
        tool["id"] = json!(format!("script-{round}"));
        let message = json!({"role":"assistant","tool_calls":[tool]});
        respond(&mut socket, &message, "tool_calls").await;
        outputs.push(message);
        assert!(matches!(
            run.events.recv().await,
            Some(ChatEvent::ToolCallStart { .. })
        ));
        let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
            panic!("missing script result")
        };
        parts.push(summary(&content));
    }
    health(&listener, WARM).await;
    let (mut socket, body) = receive(&listener, "/v1/chat/completions").await;
    // Synthesize the answer from the actual evidence sent back through Pi.
    let evidence = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| summary(m["content"].as_str().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(evidence, parts);
    let count: u64 = evidence.iter().map(|p| p["count"].as_u64().unwrap()).sum();
    let answer = json!({"count":count,"examples":evidence[0]["examples"]});
    inputs.push(body);
    let message = json!({"role":"assistant","content":answer.to_string()});
    respond(&mut socket, &message, "stop").await;
    outputs.push(message);
    assert_eq!(run.completion.await.unwrap(), Some(answer.to_string()));
    let elapsed = start.elapsed();

    // These are estimates of serialized content, not provider usage. Include
    // repeated context on every call; omit HTTP, SSE and generation options.
    let tokens = |value: &Value| crate::budget::count_tokens(&value.to_string());
    let input: usize = inputs
        .iter()
        .flat_map(|body| {
            ["messages", "tools", "tool_choice"]
                .into_iter()
                .filter_map(|key| body.get(key))
        })
        .map(tokens)
        .sum();
    let output: usize = outputs.iter().map(tokens).sum();
    let bytes: Vec<_> = scripts.iter().map(String::len).collect();
    println!(
        "{label}: calls={} source_bytes={bytes:?} estimated_input={input} estimated_output={output} elapsed={elapsed:?} answer={answer}",
        inputs.len()
    );
    assert_eq!(inputs.len(), scripts.len() + 1);
    answer
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn forty_distinct_records_same_count_and_examples() {
    let dir = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mut manifest = Vec::new();
    for n in 1..=40 {
        let mut depot = ObjectMetadata::new("depot".into(), format!("Depot {n}"));
        depot.id = ObjectId::parse_str(&format!("00000000-0000-4000-8000-{n:012}")).unwrap();
        let mut stock = serde_json::Map::new();
        let mut requires = Vec::new();
        for (i, supply) in ["water", "grain", "oil", "rope", "canvas", "timber"]
            .iter()
            .enumerate()
        {
            let minimum = n + i;
            let short = i == n % 6 && n % 4 != 0;
            stock.insert(supply.to_string(), json!(minimum - usize::from(short)));
            requires.push(json!({"supply":supply,"minimum":minimum}));
        }
        let id = graph
            .add_object(depot.with_json_property("stock".into(), Value::Object(stock)))
            .unwrap();
        manifest.push(json!({"id":id,"requires":requires}));
    }
    let expected = json!({"count":10,"examples":[manifest[3]["id"],manifest[7]["id"]]});
    let sites = json!(manifest);
    let prompt = format!(
        "How many depots meet all their supply requirements? Return the count and the first two matching IDs in order. {sites}"
    );
    let split: Vec<_> = manifest.chunks(20).map(readable).collect();
    let body = readable(&manifest);
    let minified = format!(
        "let n=0,e=[];for(const s of {sites}){{const r=await graph.node(s.id);if(s.requires.every(x=>r.properties.stock[x.supply]>=x.minimum)){{n++;if(e.length<2)e.push(r.id)}}}}return{{count:n,examples:e}}"
    );
    assert!(split.iter().all(|s| s.len() <= 16 * 1024));
    assert!(body.len() > 16 * 1024 && minified.len() < 16 * 1024);
    let saved = script("depotReport", &body);
    assert!(!crate::budget::estimate_tokens(&prompt).used_fallback);
    for (label, scripts, library) in [
        ("split", split, None),
        ("readable", vec![body], None),
        ("minified", vec![minified], None),
        (
            "macro",
            vec!["return await macro('depotReport');".into()],
            Some(saved.clone()),
        ),
    ] {
        let answer = timeout(WAIT, assistant(&graph, &prompt, label, &scripts, library))
            .await
            .unwrap();
        assert_eq!(answer, expected, "{label}");
    }

    let agent = script_agent("http://127.0.0.1:1/v1", graph.clone());
    let binding = graph.begin_mutation_run(None, false).unwrap();
    let start = Instant::now();
    let mut direct = agent.start_macro(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        binding,
        saved,
    );
    assert!(matches!(
        direct.events.recv().await,
        Some(ChatEvent::ToolCallStart { .. })
    ));
    let Some(ChatEvent::ToolResult { content, .. }) = direct.events.recv().await else {
        panic!("missing direct macro result")
    };
    assert_eq!(direct.completion.await.unwrap(), None);
    assert_eq!(summary(&content), expected);
    println!("direct macro: no model; elapsed={:?}", start.elapsed());
}
