//! Identical saved bodies, receipt checks and retries on the RC and Pi hosts.
use crate::{GraphAgent, ScriptMacro, WriteAttempt, WriteOperation, WriteStatus};
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::Arc;
use u_forge_core::lemonade::{ChatEvent, ChatRunContext};

pub(crate) async fn reported(
    agent: &Arc<GraphAgent>,
    script: &ScriptMacro,
    binding: u_forge_core::MutationRun,
) -> Result<(Value, Vec<WriteAttempt>)> {
    let (mut run, report) = agent.clone().start_macro_reported(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        binding,
        script.clone(),
    );
    let Some(ChatEvent::ToolCallStart {
        internal_id,
        name,
        args_display,
    }) = run.events.recv().await
    else {
        anyhow::bail!("missing macro start");
    };
    assert_eq!(name, "run_js");
    assert_eq!(internal_id, script.name);
    assert_eq!(
        serde_json::from_str::<Value>(&args_display)?,
        json!({"code":script.code,"params":script.params})
    );
    let Some(ChatEvent::ToolResult {
        internal_id,
        content,
    }) = run.events.recv().await
    else {
        anyhow::bail!("missing macro result: {:?}", run.completion.await);
    };
    assert_eq!(internal_id, script.name);
    assert_eq!(run.completion.await.unwrap(), None);
    assert!(run.events.recv().await.is_none());
    Ok((serde_json::from_str(&content)?, report.resolve()))
}

pub(crate) fn saved_receipt(
    attempt: &WriteAttempt,
    call: u64,
    operation: WriteOperation,
    replay: bool,
) -> Value {
    assert_eq!(attempt.script_call, Some(call));
    assert_eq!(attempt.operation, operation);
    let WriteStatus::Saved {
        operation_id,
        node,
        edges,
        replayed,
    } = &attempt.status
    else {
        panic!("not committed: {attempt:?}")
    };
    assert_eq!(*replayed, Some(replay));
    json!({"operation_id":operation_id,"node_id":node,"edges":edges,"replayed":replay})
}

pub(crate) async fn fail_fast(
    caught: bool,
    fresh: impl Fn() -> Result<(tempfile::TempDir, Arc<GraphAgent>)>,
) -> Result<()> {
    let direct = r#"
        await Promise.all([
            graph.upsert_node({name:"Missing type"}),
            graph.upsert_node({name:"Mara", object_type:"actor"}),
            graph.upsert_node({name:"Siv", object_type:"actor"})
        ]);
    "#;
    {
        let (_dir, agent) = fresh()?;
        check_batch(agent, caught, direct, 2).await?;
    }
    for siblings in [
        "stats().then(create), stats()",
        "stats(), stats().then(create)",
        r#"stats(), graph.resolve("Harbor").then(create)"#,
    ] {
        let (_dir, agent) = fresh()?;
        check_continuation(agent, caught, siblings, 4).await?;
    }
    let (_dir, agent) = fresh()?;
    let id = u_forge_core::ObjectBuilder::custom("actor".into(), "Guardian".into())
        .add_to_graph(&agent.graph)?;
    let siblings = format!("stats(), graph.related('{id}').then(create)");
    check_continuation(agent, caught, &siblings, 4).await
}

pub(crate) async fn check_continuation(
    agent: Arc<GraphAgent>,
    caught: bool,
    siblings: &str,
    first_create: u64,
) -> Result<()> {
    let batch = format!(
        r#"
        const stats = () => graph.read({{op:"stats"}});
        const create = () => Promise.all(["Mara","Siv"].map(name =>
            graph.upsert_node({{name,object_type:"actor"}})));
        await Promise.all([graph.upsert_node({{name:"Bad"}}), {siblings}]);
        "#
    );
    check_batch(agent, caught, &batch, first_create).await
}

async fn check_batch(
    agent: Arc<GraphAgent>,
    caught: bool,
    batch: &str,
    first_create: u64,
) -> Result<()> {
    let code = if caught {
        format!("try {{ {batch} }} catch {{ return 'caught'; }}")
    } else {
        batch.into()
    };
    let script = ScriptMacro {
        name: "batch".into(),
        description: String::new(),
        params: Default::default(),
        code,
    };
    let graph = &agent.graph;
    let binding = graph.begin_mutation_run(None, true)?;
    let mut expected_replay = Vec::new();
    for replay in [false, true] {
        let revision = graph.canvas_revision();
        let (reply, attempts) = reported(&agent, &script, binding.clone()).await?;
        if caught {
            assert_eq!(reply["value"], "caught");
            assert!(reply.get("error").is_none());
        } else {
            assert!(
                reply["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("invalid node")),
                "{reply}"
            );
            assert_eq!(reply["retry"], false);
            assert!(reply.get("value").is_none());
        }
        assert_eq!(reply["refused"], json!([1]), "{batch}: {reply}");
        assert_eq!(attempts.len(), 3, "{batch}: {attempts:?}: {reply}");
        assert_eq!(attempts[0].script_call, Some(1));
        let WriteStatus::Refused(reason) = attempts[0].status else {
            panic!("{attempts:?}")
        };
        assert_eq!(
            reply["write_refusals"]["1"],
            json!({"operation":"upsert_node","reason":reason})
        );
        let mut receipts = vec![];
        for (i, name) in ["Mara", "Siv"].into_iter().enumerate() {
            let receipt = saved_receipt(
                &attempts[i + 1],
                first_create + i as u64,
                WriteOperation::UpsertNode,
                replay,
            );
            let records = graph.find_by_name_only(name)?;
            assert_eq!(records.len(), 1);
            assert_eq!(receipt["node_id"], json!(records[0].id));
            receipts.push(receipt);
        }
        assert_eq!(reply["committed"], json!(receipts));
        if replay {
            assert_eq!(graph.canvas_revision(), revision);
            assert_eq!(receipts, expected_replay);
        } else {
            expected_replay = receipts;
            for receipt in &mut expected_replay {
                receipt["replayed"] = json!(true);
            }
        }
    }
    Ok(())
}
