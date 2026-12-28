use super::*;
use u_forge_documents::{Library, Retrieval};

fn results(request: &Value) -> impl Iterator<Item = &str> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
}

#[tokio::test]
async fn list_documents_is_on_demand_and_distinguishes_replacements() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let salt = library.stage("Salt", b"private source bytes")?;
    let pending = library.stage_replacement(salt.document_id, "Salt", b"new source bytes")?;
    let library = Retrieval::from(library);
    let calls = [
        call(0, "list_documents", json!({})),
        call(1, "list_documents", json!({"extra":true})),
    ];
    let responses = [
        delta(json!({"tool_calls":calls}), json!("tool_calls")),
        delta(json!({"content":"Done."}), json!("stop")),
    ];
    let exchange = configured_exchange(AssistantMode::Tool, &responses, |agent| {
        agent.with_documents(library)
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
