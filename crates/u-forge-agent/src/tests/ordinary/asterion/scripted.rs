//! Exercise the comparison itself without selecting or starting a runtime.
use super::super::{WARM, call, delta, health, profile, receive, reply};
use super::*;
use tokio::net::TcpListener;

const READ: &str = r#"
const a = await graph.resolve("Rhea Olos"), b = await graph.resolve("Bren Kada");
const link = (await graph.related(a)).items.find(e => e.other === b.id &&
  e.edge_type === "shared_with" && e.from_anchor?.key === "pocketed-bug");
"#;
const VIEW: &str = r#"
return {metadata:link.metadata, page:await graph.viewpoint({viewpoint_id:b.id,subject_id:a.id})};
"#;
const UPDATE: &str = r#"
const receipt = await graph.edit({op:"update", version:link.version, edge:{
  from:{id:a.id,anchor:link.from_anchor}, to:{id:b.id,anchor:null}, edge_type:link.edge_type
},metadata:{...link.metadata,message:"Switch to the spare channel."}});
"#;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edit {
    Single,
    NoView,
    Literal,
    WrongPage,
    Split,
    Leak,
    Batch,
}

impl Host {
    pub(crate) async fn scripted(self) -> Result<()> {
        for edit in [Edit::Single, Edit::Split, Edit::Batch] {
            self.rehearse(edit).await?;
        }
        for (edit, expected) in [
            (Edit::Leak, "private source in stream"),
            (Edit::NoView, "missing observed recipient speech"),
            (Edit::Literal, "missing observed keyed link"),
            (Edit::WrongPage, "incorrect scripted readback"),
        ] {
            let error = self.rehearse(edit).await.unwrap_err();
            eprintln!("negative control {edit:?}: {error}");
            ensure!(error.to_string().contains(expected), "{error}");
        }
        Ok(())
    }

    async fn rehearse(self, edit: Edit) -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let history = self.history;
        let session = Session {
            host: self,
            scripted: true,
            runtime: Arc::new(LemonadeRuntime::new(url)),
            profile: profile(),
        };
        tokio::time::timeout(Duration::from_secs(30), async {
            tokio::try_join!(session.compare(), serve(&listener, history, edit))?;
            Ok(())
        })
        .await?
    }
}

// Pi uses string content; Rig also uses single text parts.
fn content(message: &Value) -> &str {
    let value = &message["content"];
    value
        .as_str()
        .unwrap_or_else(|| value[0]["text"].as_str().unwrap())
}

async fn serve(listener: &TcpListener, history: bool, edit: Edit) -> Result<()> {
    let mut warm: Value = serde_json::from_str(WARM)?;
    warm["all_models_loaded"][0]["recipe_options"]["ctx_size"] = json!(WINDOW);
    let warm = warm.to_string();
    health(listener, &warm).await; // Loaded-window probe.
    let view = format!("{READ}{VIEW}");
    let update = format!("{READ}{UPDATE} return receipt;");
    let single = format!("{{{READ}{UPDATE}}}\n{view}");
    let no_view = format!("{READ} return {{metadata:link.metadata}};");
    let literal = format!("return {{message:'{AFTER}',when:'{WHEN}'}};");
    let wrong_page = format!(
        "{READ} await graph.viewpoint({{viewpoint_id:b.id,subject_id:a.id}}); return {{metadata:link.metadata,page:{{}}}};"
    );
    let answer = format!("{AFTER} {WHEN}");
    let batches = match edit {
        Edit::Single => vec![vec![&single]],
        Edit::NoView => vec![vec![&update], vec![&no_view]],
        Edit::Literal => vec![vec![&update], vec![&literal]],
        Edit::WrongPage => vec![vec![&update], vec![&wrong_page]],
        Edit::Split | Edit::Leak => vec![vec![&update], vec![&view]],
        Edit::Batch => vec![vec![&update, &view]],
    };
    let mut turns = vec![
        (LOOKUP, vec![vec![&view]], BEFORE),
        (EDIT, batches, answer.as_str()),
    ];
    if history && matches!(edit, Edit::Single | Edit::Split | Edit::Batch) {
        turns.push((FOLLOW_UP, vec![vec![&view]], AFTER));
    }
    turns.push((LOOKUP, vec![vec![&view]], "")); // Stop after the read, before the answer.
    for (prompt, scripts, text) in turns {
        let count = scripts.len() + usize::from(!text.is_empty());
        for index in 0..count {
            health(listener, &warm).await;
            let (mut socket, body) = receive(listener, "/v1/chat/completions").await;
            assert_eq!(body["model"], "model");
            assert_eq!(body["stream_options"]["include_usage"], true);
            assert_eq!(body["enable_thinking"], false);
            assert_eq!(body["temperature"], 0.);
            assert_eq!(body["seed"], 42);
            assert_eq!(body["max_tokens"], 4096);
            let messages = body["messages"].as_array().unwrap();
            let preceding = if prompt == FOLLOW_UP { 2 } else { 0 };
            let results: usize = scripts[..index].iter().map(Vec::len).sum();
            assert_eq!(messages.len(), 2 + preceding + index + results);
            assert_eq!(content(&messages[1 + preceding]), prompt);
            if preceding > 0 {
                assert_eq!(content(&messages[1]), EDIT);
                assert_eq!(content(&messages[2]), answer);
            }
            let mut seen = 0;
            for result in messages.iter().filter(|m| m["role"] == "tool") {
                assert_eq!(result["tool_call_id"], format!("script-{seen}"));
                seen += 1;
                let reply: Value = serde_json::from_str(result["content"].as_str().unwrap())?;
                ensure!(reply["value"].is_string(), "{reply}");
                assert_eq!(
                    reply["committed"].as_array().unwrap().len(),
                    usize::from(prompt == EDIT && seen == 1)
                );
            }
            assert_eq!(seen, results);
            let (message, finish) = if let Some(batch) = scripts.get(index) {
                let name = body["tools"][0]["function"]["name"].as_str().unwrap();
                let mut tools = Vec::new();
                for (i, code) in batch.iter().enumerate() {
                    let args = match name {
                        "codemode" => json!({"action":"execute","code":code}),
                        "run_js" => json!({"code":code}),
                        _ => anyhow::bail!("unexpected tool {name}"),
                    };
                    let mut tool = call(i, name, args);
                    tool["id"] = json!(format!("script-{}", results + i));
                    tools.push(tool);
                }
                let mut message = json!({"role":"assistant","tool_calls":tools});
                if index == 1 {
                    message["content"] = if edit == Edit::Leak {
                        json!("Checking the Meridian listening device")
                    } else {
                        json!("Checking the saved link")
                    };
                }
                (message, "tool_calls")
            } else {
                (json!({"role":"assistant","content":text}), "stop")
            };
            let usage = json!({"id":"chat","object":"chat.completion.chunk","created":0,"model":"model",
                "choices":[],"usage":{"prompt_tokens":11+index,"completion_tokens":5,"total_tokens":16+index}});
            let data = delta(message, Value::Null)
                + &delta(json!({}), json!(finish))
                + &format!("data: {usage}\n\ndata: [DONE]\n\n");
            reply(&mut socket, "text/event-stream", &data, 0).await;
        }
    }
    Ok(())
}
