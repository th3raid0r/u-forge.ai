use super::*;
use u_forge_core::{
    ChatConfig, ChatMessage, ChatRequest,
    lemonade::{LemonadeChatProvider, LemonadeServerCatalog, model_fixture},
};

async fn metadata(listener: &TcpListener, path: &str, body: Value) {
    let (mut socket, request) = receive(listener, path).await;
    assert!(request.is_null());
    reply(&mut socket, "application/json", &body.to_string(), 0).await;
}

#[tokio::test]
async fn remote_chat_dispatches_only_verified_leaves_including_tool_continuations() {
    for case in [
        "proxy",
        "chat_mode",
        "tools",
        "auth_removed",
        "wire",
        "provider",
        "alias",
        "router",
        "missing",
        "checkpoint",
    ] {
        timeout(WAIT, run_case(case))
            .await
            .unwrap_or_else(|_| panic!("timed out in {case}"));
    }
}

async fn run_case(case: &str) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let connection = Arc::new(LemonadeConnection::external(&url).unwrap());
    let tools = matches!(case, "tools" | "wire" | "auth_removed");
    let (id, name, checkpoint) = if tools {
        ("openai.gpt-4o", "openai", "gpt-4o")
    } else {
        ("lab.Qwen3-GGUF", "lab", "Qwen3-GGUF")
    };
    let mut row = json!({"id":id,"recipe":"cloud","cloud_provider":name,"downloaded":true,"checkpoint":checkpoint,"checkpoints":{"main":checkpoint},"labels":["cloud","chat"]});
    if tools {
        row["labels"] = json!(["cloud", "chat", "vision", "tool-calling"]);
    }
    let env_only = matches!(case, "proxy" | "auth_removed");
    let info = json!({"cloud":{"providers":[{"name":name,"wire_format":"openai","env_var_set":env_only,"runtime_key_set":!env_only}]}});
    let catalog = tokio::select! {
        c=LemonadeServerCatalog::discover_with_connection(connection.clone())=>c.unwrap(),
        _=model_fixture::accept(&listener,|path|Some(match path{
            "/v1/models?show_all=true"=>json!({"data":[row]}),"/v1/health"=>json!({"status":"ok"}),"/v1/system-info"=>info.clone(),_=>panic!("unexpected discovery request")
        }))=>panic!("discovery attempted a mutation")
    };
    let mut chat = ChatConfig {
        remote_chat: Some(catalog.remote_chats[0].pin().clone()),
        ..Default::default()
    };
    assert!(LemonadeChatProvider::remote(connection.clone(), &catalog, &chat).is_none());
    chat.local_models_only = false;
    let provider = LemonadeChatProvider::remote(connection.clone(), &catalog, &chat).unwrap();
    let context = ChatRunContext {
        profile: None,
        cancellation: Default::default(),
    };
    let (graph, _temp, ..) = graph_with_edge_contract();
    let (queue, _) = counting_embedding_queue();
    let mut run = if tools || case == "chat_mode" {
        let agent =
            GraphAgent::new_with_connection(connection, graph, queue, None, "system").unwrap();
        Arc::new(agent).start_with_provider(
            AgentRunRequest {
                model_id: id.into(),
                prompt: "fixture".into(),
                history: vec![],
                reasoning: ReasoningPolicy::Disabled,
                params: AgentParams {
                    assistant_mode: if case == "chat_mode" {
                        u_forge_core::AssistantMode::Chat
                    } else {
                        Default::default()
                    },
                    top_k: Some(12),
                    max_tokens: Some(100),
                    ..Default::default()
                },
                context,
            },
            Some(provider),
        )
    } else {
        provider.start_run(
            ChatRequest::new(vec![ChatMessage::user("fixture")]),
            context,
        )
    };
    for turn in 0..=usize::from(tools) {
        let mut detail = row.clone();
        let mut system = info.clone();
        match case {
            "provider" => detail["cloud_provider"] = json!("replacement"),
            "router" => detail["collection"] = json!({"router":{"default":"hidden"}}),
            "missing" => system = json!({}),
            "checkpoint" => {
                detail["checkpoint"] = json!("changed");
                detail["checkpoints"]["main"] = json!("changed");
            }
            _ => {}
        }
        if turn == 1 && case == "wire" {
            system["cloud"]["providers"][0]["wire_format"] = json!("anthropic");
        }
        if turn == 1 && case == "auth_removed" {
            system["cloud"]["providers"][0]["env_var_set"] = json!(false);
        }
        metadata(
            &listener,
            &format!("/v1/models/{id}").to_lowercase(),
            detail,
        )
        .await;
        metadata(&listener, "/v1/system-info", system).await;
        if matches!(case, "provider" | "router" | "missing" | "checkpoint")
            || (matches!(case, "wire" | "auth_removed") && turn == 1)
        {
            break;
        }
        metadata(
            &listener,
            "/internal/aliases",
            if case == "alias" {
                json!({"aliases":[{"alias":id,"target":"replaced"}]})
            } else {
                json!({"aliases":[]})
            },
        )
        .await;
        if case == "alias" {
            break;
        }
        let (mut socket, body) = receive(&listener, "/v1/chat/completions").await;
        assert_eq!(body["model"], id);
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"].is_array(), tools);
        assert!(body["max_tokens"].is_number(), "{body}");
        for key in [
            "top_k",
            "enable_thinking",
            "max_completion_tokens",
            "load_options",
        ] {
            assert!(body.get(key).is_none());
        }
        if turn == 1 {
            assert!(
                body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["role"] == "tool")
            );
        }
        let answer = if tools && turn == 0 {
            delta(
                json!({"role":"assistant","tool_calls":[call(0,"search_fts",json!({"query":"fixture"}))]}),
                Value::Null,
            ) + &delta(json!({}), json!("tool_calls"))
                + "data: [DONE]\n\n"
        } else {
            delta(json!({"role":"assistant","content":"ready"}), Value::Null)
                + &delta(json!({}), json!("stop"))
                + "data: [DONE]\n\n"
        };
        reply(&mut socket, "text/event-stream", &answer, 0).await;
    }
    tokio::select! {
        _=listener.accept()=>panic!("unexpected request after {case}"),
        outcome=run.completion=>{
            if matches!(case,"tools"|"proxy"|"chat_mode") {
                outcome.unwrap();
                let mut ready=false;
                while let Some(event)=run.events.recv().await {ready|=event==ChatEvent::TextDelta("ready".into());}
                assert!(ready);
            }else{assert!(outcome.is_err(),"{case}");}
        }
    }
}
